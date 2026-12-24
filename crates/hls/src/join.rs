//! Joining downloaded pieces into the final file: raw concatenation for plain TS
//! and single-map fMP4, ffmpeg when the map changes mid-playlist or there is a
//! separate audio rendition. Also the optional MP4 remux.

use std::{
    path::{Path, PathBuf},
    process::Stdio,
};

use sluice_core::{Error, ErrorKind, Result};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, SeekFrom};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::{
    audio_format::concatenation_extension,
    fetch::{cancelled_error, disk_full, io_error},
    inspect,
};

/// Windows: do not show a console window for child processes.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// One piece of a stream as stored on disk.
#[derive(Debug, Clone)]
pub struct PieceFile {
    pub file: PathBuf,
    pub map: Option<usize>,
    pub duration: f64,
    pub discontinuity: bool,
}

/// All local pieces of one stream, in order.
#[derive(Debug, Clone)]
pub struct StreamFiles {
    pub pieces: Vec<PieceFile>,
    /// Map files (one per distinct `EXT-X-MAP`), already downloaded.
    pub maps: Vec<PathBuf>,
    pub is_fmp4: bool,
}

impl StreamFiles {
    fn changes_map(&self) -> bool {
        self.pieces.windows(2).any(|two| two[0].map != two[1].map)
    }

    /// The pieces, cut where the time or the format starts anew.
    pub(crate) fn runs(&self) -> Vec<&[PieceFile]> {
        self.pieces
            .chunk_by(|a, b| !b.discontinuity && a.map == b.map)
            .collect()
    }
}

/// True when ffmpeg produced a non-empty output file.
async fn output_ready(path: &Path) -> bool {
    tokio::fs::metadata(path)
        .await
        .is_ok_and(|meta| meta.is_file() && meta.len() > 0)
}

/// The joined result inside the part directory.
#[derive(Debug, Clone)]
pub struct Produced {
    pub file: PathBuf,
    pub ext: &'static str,
}

/// Joins the video stream (and optional separate audio stream). With
/// `remux_mp4` and ffmpeg the result is an MP4 with `-c copy -movflags
/// +faststart`; a failed remux keeps the plain concatenation.
pub async fn join(
    part_dir: &Path,
    video: StreamFiles,
    audio: Option<StreamFiles>,
    ffmpeg: Option<&Path>,
    remux_mp4: bool,
    cancel: &CancellationToken,
) -> Result<Produced> {
    // Pieces of fMP4 whose time starts anew would lie on top of each other.
    let must = audio.is_some() || video.changes_map() || video.is_fmp4 && video.runs().len() > 1;
    if must && ffmpeg.is_none() {
        return Err(Error::needs_ffmpeg());
    }
    if let Some(ffmpeg) = ffmpeg.filter(|_| must || remux_mp4) {
        let joined = join_runs(part_dir, &video, audio.as_ref(), ffmpeg, remux_mp4, cancel).await;
        match joined {
            Err(e) if is_final(&e) => return Err(e),
            Err(_) => {}
            joined => return joined,
        }
        if must {
            let audio = audio.as_ref();
            return join_with_ffmpeg(part_dir, &video, audio, ffmpeg, remux_mp4, cancel).await;
        }
    }

    // Joining the pieces of MPEG-TS, or those of fMP4 behind their map, gives a valid file.
    let joined = part_dir.join("joined.part");
    let mut files = Vec::with_capacity(1 + video.pieces.len());
    if video.is_fmp4 {
        let init = video.maps.first();
        files.push(init.ok_or_else(missing_map)?.clone());
    }
    files.extend(video.pieces.iter().map(|p| p.file.clone()));
    concat_files(&files, &joined, cancel).await?;
    if remux_mp4 && let Some(ffmpeg) = ffmpeg {
        let out = part_dir.join("remux.out");
        let args = remux_args(&joined, &out, "mp4", tag_args(&video).await?);
        match run_ffmpeg(ffmpeg, &args, part_dir, cancel).await {
            Ok(()) if output_ready(&out).await => {
                let _ = tokio::fs::remove_file(&joined).await;
                return Ok(Produced {
                    file: out,
                    ext: "mp4",
                });
            }
            Err(e) if is_final(&e) => return Err(e),
            _ => {
                let _ = tokio::fs::remove_file(&out).await;
            }
        }
    }
    Ok(Produced {
        file: joined,
        ext: if video.is_fmp4 { "mp4" } else { "ts" },
    })
}

/// Another way of joining would not help.
fn is_final(e: &Error) -> bool {
    matches!(e.kind, ErrorKind::Cancelled | ErrorKind::DiskFull)
}

fn missing_map() -> Error {
    Error::new(ErrorKind::Internal, "无法合并：缺少初始化段")
}

/// Lets ffmpeg read the pieces where they are, one run after the other. Each run starts
/// where the one before it ended, whatever the times in it say, and no joined copy is
/// needed on the disk.
async fn join_runs(
    part_dir: &Path,
    video: &StreamFiles,
    audio: Option<&StreamFiles>,
    ffmpeg: &Path,
    remux_mp4: bool,
    cancel: &CancellationToken,
) -> Result<Produced> {
    let mut args = quiet_args();
    // Otherwise ffmpeg calls it a success when it had to stop in the middle.
    args.push("-xerror".into());
    let pictures = video.runs();
    // Picture and sound are read apart, so that they need the same places to begin at.
    let mut lengths = audio.and_then(|_| run_lengths(&pictures));
    let list = write_runs(
        part_dir,
        "runs_video.txt",
        video,
        lengths.as_deref(),
        cancel,
    )
    .await?;
    runs_input(&mut args, &list);
    if let Some(audio) = audio {
        let sounds = audio.runs();
        if sounds.len() != pictures.len() {
            lengths = run_lengths(&sounds);
        }
        let files: Vec<_> = audio.pieces.iter().map(|p| p.file.clone()).collect();
        let packed = match audio.is_fmp4 {
            true => None,
            false => concatenation_extension(&files, cancel).await?,
        };
        // Bare sound has no times but those in its tags, which only a playlist uses.
        let is_bare = !audio.is_fmp4 && !inspect::starts_like_ts(audio).await?;
        if sounds.len() == 1 && is_bare {
            let list = write_local_playlist(part_dir, "local_audio.m3u8", audio, packed).await?;
            input(&mut args, PIECE_FORMATS, &list);
        } else {
            let lengths = lengths.as_deref();
            let list = write_runs(part_dir, "runs_audio.txt", audio, lengths, cancel).await?;
            runs_input(&mut args, &list);
        }
        args.extend(["-map", "0:v:0", "-map", "1:a:0"].map(String::from));
    }
    finish_join(part_dir, video, args, ffmpeg, remux_mp4, cancel).await
}

/// How long the playlist says that each run is.
fn run_lengths(runs: &[&[PieceFile]]) -> Option<Vec<f64>> {
    let length = |run: &&[PieceFile]| {
        let known = run.iter().all(|piece| piece.duration > 0.0);
        known.then(|| run.iter().map(|piece| piece.duration).sum())
    };
    runs.iter().map(length).collect()
}

/// ffmpeg opens all files of a run at once, and Windows allows a program about 8000.
const MAX_OPEN: usize = 3500;

/// Writes a list for ffmpeg's concat format with one entry for each run.
async fn write_runs(
    part_dir: &Path,
    name: &str,
    stream: &StreamFiles,
    lengths: Option<&[f64]>,
    cancel: &CancellationToken,
) -> Result<PathBuf> {
    let mut text = String::from("ffconcat version 1.0\n");
    for (index, run) in stream.runs().into_iter().enumerate() {
        let mut files = Vec::with_capacity(1 + run.len());
        if let Some(map) = run[0].map {
            files.push(stream.maps.get(map).ok_or_else(missing_map)?.clone());
        }
        files.extend(run.iter().map(|piece| piece.file.clone()));
        if files.len() > MAX_OPEN {
            let whole = part_dir.join(format!("{name}.{index}.part"));
            concat_files(&files, &whole, cancel).await?;
            files = vec![whole];
        }
        let names: Option<Vec<&str>> = files
            .iter()
            .map(|file| file.file_name().and_then(|name| name.to_str()))
            .collect();
        let names = names.ok_or_else(|| Error::new(ErrorKind::Internal, "片段文件名无效"))?;
        // The formats are named for each file, because the list itself is in one that
        // must not be found inside a piece: it could name other files of this computer.
        text.push_str(&format!(
            "file 'concat:{}'\noption format_whitelist {MEDIA_FORMATS}\n",
            names.join("|")
        ));
        if let Some(length) = lengths.and_then(|lengths| lengths.get(index)) {
            text.push_str(&format!("duration {length:.6}\n"));
        }
    }
    let path = part_dir.join(name);
    let written = tokio::fs::write(&path, text).await;
    written.map_err(|e| io_error("无法写入合并列表", e))?;
    Ok(path)
}

fn runs_input(args: &mut Vec<String>, list: &Path) {
    args.extend(["-f", "concat", "-safe", "0"].map(String::from));
    limited_input(
        args,
        "file,concat",
        &format!("concat,{MEDIA_FORMATS}"),
        list,
    );
}

pub(crate) async fn join_audio_only(
    part_dir: &Path,
    audio: StreamFiles,
    ffmpeg: Option<&Path>,
    cancel: &CancellationToken,
) -> Result<Produced> {
    let files: Vec<_> = audio
        .pieces
        .iter()
        .map(|piece| piece.file.clone())
        .collect();
    if !audio.is_fmp4
        && let Some(ext) = concatenation_extension(&files, cancel).await?
    {
        let file = part_dir.join("joined-audio.part");
        concat(&files, ext == "aac", &file, cancel).await?;
        return Ok(Produced { file, ext });
    }

    let ffmpeg = ffmpeg.ok_or_else(Error::needs_ffmpeg)?;
    let file = part_dir.join("extract-audio.out");
    match tokio::fs::remove_file(&file).await {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(Error::new(ErrorKind::Io, "无法清理上次的仅音频临时文件")),
    }
    let mut args = quiet_args();
    if audio.runs().len() > 1 {
        args.push("-xerror".into());
        let list = write_runs(part_dir, "runs_sound.txt", &audio, None, cancel).await?;
        runs_input(&mut args, &list);
    } else {
        let list = write_local_playlist(part_dir, "extract_audio.m3u8", &audio, None).await?;
        input(&mut args, PIECE_FORMATS, &list);
    }
    args.extend(["-map", "0:a:0", "-vn", "-c:a", "copy", "-f", "matroska"].map(String::from));
    args.push(file.to_string_lossy().into_owned());
    run_ffmpeg(ffmpeg, &args, part_dir, cancel).await?;
    if !output_ready(&file).await {
        return Err(Error::new(
            ErrorKind::Io,
            "无法保存仅音频：ffmpeg 没有生成音频文件",
        ));
    }
    Ok(Produced { file, ext: "mka" })
}

async fn concat_files(files: &[PathBuf], out: &Path, cancel: &CancellationToken) -> Result<()> {
    concat(files, false, out, cancel).await
}

/// Joins files, on wish without the ID3 tags they begin with.
async fn concat(
    files: &[PathBuf],
    drop_tags: bool,
    out: &Path,
    cancel: &CancellationToken,
) -> Result<()> {
    let tmp = out.with_extension("tmp");
    let result = concat_inner(files, drop_tags, &tmp, cancel).await;
    match result {
        Ok(()) => {
            tokio::fs::rename(&tmp, out)
                .await
                .map_err(|e| io_error("无法保存合并结果", e))?;
            Ok(())
        }
        Err(e) => {
            let _ = tokio::fs::remove_file(&tmp).await;
            Err(e)
        }
    }
}

async fn concat_inner(
    files: &[PathBuf],
    drop_tags: bool,
    tmp: &Path,
    cancel: &CancellationToken,
) -> Result<()> {
    let mut dst = tokio::fs::File::create(tmp)
        .await
        .map_err(|e| io_error("无法创建合并文件", e))?;
    let mut buf = vec![0u8; 256 * 1024];
    for path in files {
        let mut src = tokio::fs::File::open(path)
            .await
            .map_err(|e| io_error(&format!("无法读取片段（{}）", path.display()), e))?;
        if drop_tags {
            let skipped = skip_tags(&mut src).await;
            skipped.map_err(|e| io_error("无法读取片段", e))?;
        }
        loop {
            let read = tokio::select! {
                _ = cancel.cancelled() => return Err(cancelled_error()),
                r = src.read(&mut buf) => r,
            }
            .map_err(|e| io_error("无法读取片段", e))?;
            if read == 0 {
                break;
            }
            tokio::select! {
                _ = cancel.cancelled() => return Err(cancelled_error()),
                r = dst.write_all(&buf[..read]) => r,
            }
            .map_err(|e| io_error("无法写入合并文件", e))?;
        }
    }
    dst.flush()
        .await
        .map_err(|e| io_error("无法写入合并文件", e))?;
    dst.sync_all()
        .await
        .map_err(|e| io_error("无法写入合并文件", e))?;
    Ok(())
}

/// Formats a downloaded file may turn out to be. Never a playlist: that could name
/// other files of this computer.
const FILE_FORMATS: &str =
    "mov,matroska,webm,mpegts,mpeg,avi,flv,asf,mp3,aac,ac3,eac3,ogg,flac,wav";

/// What pieces may be.
const MEDIA_FORMATS: &str = "mpegts,mov,aac,mp3,ac3,eac3";

/// What a playlist of our own may lead to.
const PIECE_FORMATS: &str = "hls,mpegts,mov,aac,mp3,ac3,eac3";

fn file_input(args: &mut Vec<String>, file: &Path) {
    input(args, FILE_FORMATS, file);
}

/// Every input goes through here: ffmpeg opens local files only, in known formats.
fn input(args: &mut Vec<String>, formats: &str, file: &Path) {
    limited_input(args, "file", formats, file);
}

fn limited_input(args: &mut Vec<String>, protocols: &str, formats: &str, file: &Path) {
    let limits = [
        "-protocol_whitelist",
        protocols,
        "-format_whitelist",
        formats,
        "-i",
    ];
    args.extend(limits.map(String::from));
    args.push(file.to_string_lossy().into_owned());
}

/// Copies the first streams chosen by `maps` into the first container of `outputs`
/// (ffmpeg name, extension) that can hold them.
async fn copy_streams(
    ffmpeg: &Path,
    inputs: &[&Path],
    maps: &[&str],
    outputs: &[(&str, &'static str)],
    part_dir: &Path,
    cancel: &CancellationToken,
) -> Result<Produced> {
    let file = part_dir.join("sound.out");
    let mut problem = String::new();
    for (format, ext) in outputs {
        let mut args = quiet_args();
        for input in inputs {
            file_input(&mut args, input);
        }
        for map in maps {
            args.extend(["-map".to_string(), map.to_string()]);
        }
        args.extend(["-c", "copy"].map(String::from));
        if matches!(*format, "mp4" | "ipod") {
            args.extend(["-movflags", "+faststart"].map(String::from));
        }
        args.extend(["-f".to_string(), format.to_string()]);
        args.push(file.to_string_lossy().into_owned());
        match run_ffmpeg(ffmpeg, &args, part_dir, cancel).await {
            Ok(()) if output_ready(&file).await => return Ok(Produced { file, ext }),
            Ok(()) => problem = "没有生成文件".into(),
            Err(e) if is_final(&e) => return Err(e),
            Err(e) => problem = e.message,
        }
    }
    Err(Error::new(ErrorKind::Internal, problem))
}

/// Puts the picture of one file and the sound of another into one.
pub async fn merge_sound(
    ffmpeg: &Path,
    video: &Path,
    audio: &Path,
    wanted: &str,
    part_dir: &Path,
    cancel: &CancellationToken,
) -> Result<Produced> {
    let first = match wanted {
        "webm" => ("webm", "webm"),
        "mkv" => ("matroska", "mkv"),
        _ => ("mp4", "mp4"),
    };
    let outputs = [first, ("matroska", "mkv")];
    let maps = ["0:v:0", "1:a:0"];
    let made = copy_streams(ffmpeg, &[video, audio], &maps, &outputs, part_dir, cancel).await;
    made.map_err(|e| match e.kind {
        ErrorKind::Cancelled | ErrorKind::DiskFull => e,
        _ => Error::new(
            ErrorKind::Internal,
            format!("无法合并视频和音频：ffmpeg 处理失败（{}）", e.message),
        ),
    })
}

/// Copies the sound out of a file, as it is.
pub async fn take_sound(
    ffmpeg: &Path,
    file: &Path,
    part_dir: &Path,
    cancel: &CancellationToken,
) -> Result<Produced> {
    let outputs = [
        ("ipod", "m4a"),
        ("mp3", "mp3"),
        ("ogg", "ogg"),
        ("matroska", "mka"),
    ];
    let made = copy_streams(ffmpeg, &[file], &["0:a:0"], &outputs, part_dir, cancel).await;
    made.map_err(|e| match e.kind {
        ErrorKind::Cancelled | ErrorKind::DiskFull => e,
        _ => Error::new(
            ErrorKind::Internal,
            format!("无法取出声音，这个文件里可能没有声音（{}）", e.message),
        ),
    })
}

fn quiet_args() -> Vec<String> {
    ["-nostdin", "-hide_banner", "-loglevel", "error", "-y"]
        .map(String::from)
        .into()
}

/// H.265 in MP4 needs this mark for players of Apple, and for some others.
async fn tag_args(video: &StreamFiles) -> Result<&'static [&'static str]> {
    Ok(match inspect::is_hevc(video).await? {
        true => &["-tag:v", "hvc1"],
        false => &[],
    })
}

fn remux_args(joined: &Path, output: &Path, format: &str, tag: &[&str]) -> Vec<String> {
    let mut args = quiet_args();
    file_input(&mut args, joined);
    args.extend(["-c", "copy"].iter().chain(tag).map(|arg| arg.to_string()));
    args.extend(["-movflags", "+faststart", "-f", format].map(String::from));
    args.push(output.to_string_lossy().into_owned());
    args
}

async fn join_with_ffmpeg(
    part_dir: &Path,
    video: &StreamFiles,
    audio: Option<&StreamFiles>,
    ffmpeg: &Path,
    remux_mp4: bool,
    cancel: &CancellationToken,
) -> Result<Produced> {
    let video_list = write_local_playlist(part_dir, "local_video.m3u8", video, None).await?;
    let mut args = quiet_args();
    input(&mut args, PIECE_FORMATS, &video_list);
    if let Some(audio) = audio {
        let extension = if audio.is_fmp4 {
            None
        } else {
            let files: Vec<_> = audio
                .pieces
                .iter()
                .map(|piece| piece.file.clone())
                .collect();
            concatenation_extension(&files, cancel).await?
        };
        let audio_list =
            write_local_playlist(part_dir, "local_audio.m3u8", audio, extension).await?;
        input(&mut args, PIECE_FORMATS, &audio_list);
        args.push("-map".into());
        args.push("0:v:0".into());
        args.push("-map".into());
        args.push("1:a:0".into());
    }
    finish_join(part_dir, video, args, ffmpeg, remux_mp4, cancel).await
}

/// Runs ffmpeg on the inputs in `args`.
async fn finish_join(
    part_dir: &Path,
    video: &StreamFiles,
    mut args: Vec<String>,
    ffmpeg: &Path,
    remux_mp4: bool,
    cancel: &CancellationToken,
) -> Result<Produced> {
    args.push("-c".into());
    args.push("copy".into());
    let container = if remux_mp4 || video.is_fmp4 {
        "mp4"
    } else {
        "mpegts"
    };
    if container == "mp4" {
        let tag = tag_args(video).await?;
        args.extend(tag.iter().map(|arg| arg.to_string()));
    }
    if container == "mp4" && remux_mp4 {
        args.push("-movflags".into());
        args.push("+faststart".into());
    }
    let out = part_dir.join("ffmpeg.out");
    args.push("-f".into());
    args.push(container.into());
    args.push(out.to_string_lossy().into_owned());
    match run_ffmpeg(ffmpeg, &args, part_dir, cancel).await {
        Ok(()) if !output_ready(&out).await => Err(Error::new(
            ErrorKind::Internal,
            "无法合并：ffmpeg 没有生成文件",
        )),
        Ok(()) => Ok(Produced {
            file: out,
            ext: if container == "mp4" { "mp4" } else { "ts" },
        }),
        Err(e) if is_final(&e) => Err(e),
        Err(e) => Err(Error::new(
            ErrorKind::Internal,
            format!("无法合并：ffmpeg 处理失败（{}）", e.message),
        )),
    }
}

/// Writes a local m3u8 that ffmpeg can read from disk; only our own file
/// names appear in it, no remote URL ever reaches ffmpeg. ffmpeg's HLS
/// demuxer only accepts known segment extensions, so the stored `.seg` files
/// are referenced through `.ts`/`.m4s` names created by hard links.
async fn write_local_playlist(
    part_dir: &Path,
    name: &str,
    stream: &StreamFiles,
    extension: Option<&str>,
) -> Result<PathBuf> {
    let ext = match extension {
        Some(extension) => extension,
        None if stream.is_fmp4 => "m4s",
        None => inspect::sound_name(stream).await?.unwrap_or("ts"),
    };
    let mut text = String::new();
    let max_dur = stream
        .pieces
        .iter()
        .map(|p| p.duration)
        .fold(0.0f64, f64::max)
        .ceil()
        .max(1.0);
    text.push_str("#EXTM3U\n");
    text.push_str(&format!(
        "#EXT-X-VERSION:{}\n",
        if stream.is_fmp4 { 7 } else { 3 }
    ));
    text.push_str(&format!("#EXT-X-TARGETDURATION:{}\n", max_dur as u64));
    text.push_str("#EXT-X-MEDIA-SEQUENCE:0\n");
    let mut current_map: Option<usize> = None;
    let stem = name.trim_end_matches(".m3u8");
    for (index, piece) in stream.pieces.iter().enumerate() {
        if piece.map != current_map {
            if let Some(map_index) = piece.map {
                let map_file = stream
                    .maps
                    .get(map_index)
                    .ok_or_else(|| Error::new(ErrorKind::Internal, "无法合并：缺少初始化段"))?;
                let link = link_local(part_dir, map_file, &format!("{stem}_map_{map_index}.{ext}"))
                    .await?;
                let file_name = link.file_name().and_then(|n| n.to_str()).ok_or_else(|| {
                    Error::new(ErrorKind::Internal, "无法合并：初始化段文件名无效")
                })?;
                text.push_str(&format!("#EXT-X-MAP:URI=\"{file_name}\"\n"));
            }
            current_map = piece.map;
        }
        if piece.discontinuity {
            text.push_str("#EXT-X-DISCONTINUITY\n");
        }
        let duration = if piece.duration > 0.0 {
            piece.duration
        } else {
            1.0
        };
        let link = link_local(part_dir, &piece.file, &format!("{stem}_{index:06}.{ext}")).await?;
        let file_name = link
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| Error::new(ErrorKind::Internal, "无法合并：片段文件名无效"))?;
        text.push_str(&format!("#EXTINF:{duration:.6},\n{file_name}\n"));
    }
    text.push_str("#EXT-X-ENDLIST\n");
    let path = part_dir.join(name);
    tokio::fs::write(&path, text)
        .await
        .map_err(|e| io_error("无法写入合并列表", e))?;
    Ok(path)
}

/// A piece that is itself a playlist could name other files of this computer. The list
/// of formats has to allow our own playlist, and older versions of ffmpeg open one
/// inside another, so these are found here.
async fn is_playlist(piece: &Path) -> Result<bool> {
    let read_error = |e| io_error("无法读取片段", e);
    let mut file = tokio::fs::File::open(piece).await.map_err(read_error)?;
    // ffmpeg looks behind any number of ID3 tags.
    skip_tags(&mut file).await.map_err(read_error)?;
    let mut head = Vec::new();
    file.take(7)
        .read_to_end(&mut head)
        .await
        .map_err(read_error)?;
    Ok(head == b"#EXTM3U")
}

/// Moves behind the ID3 tags that a file begins with.
pub(crate) async fn skip_tags(file: &mut tokio::fs::File) -> std::io::Result<()> {
    let mut start = 0;
    loop {
        file.seek(SeekFrom::Start(start)).await?;
        let mut head = Vec::new();
        file.take(10).read_to_end(&mut head).await?;
        match id3_length(&head) {
            Some(length) => start += length as u64,
            None => break,
        }
    }
    file.seek(SeekFrom::Start(start)).await?;
    Ok(())
}

/// The length of the ID3 tag that starts here.
fn id3_length(head: &[u8]) -> Option<usize> {
    let [b'I', b'D', b'3', version, revision, flags, size @ ..] = head else {
        return None;
    };
    let size: &[u8; 4] = size.get(..4)?.try_into().ok()?;
    if *version == 0xff || *revision == 0xff || size.iter().any(|b| b & 0x80 != 0) {
        return None;
    }
    let size = size.iter().fold(0, |sum, b| sum << 7 | usize::from(*b));
    let footer = if flags & 0x10 == 0 { 0 } else { 10 };
    Some(10 + size + footer)
}

/// Creates (or replaces) a hard link with a known extension next to `src`.
async fn link_local(part_dir: &Path, src: &Path, link_name: &str) -> Result<PathBuf> {
    if is_playlist(src).await? {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "无法合并：下载到的片段不是视频或音频",
        ));
    }
    let link = part_dir.join(link_name);
    let _ = tokio::fs::remove_file(&link).await;
    match tokio::fs::hard_link(src, &link).await {
        Ok(()) => Ok(link),
        Err(_) => {
            tokio::fs::copy(src, &link)
                .await
                .map_err(|e| io_error("无法准备合并文件", e))?;
            Ok(link)
        }
    }
}

/// Terminates `child` and anything it spawned. `taskkill` is the only way to
/// reach grandchildren on Windows (an ffmpeg launched by a `.cmd` wrapper);
/// CreateProcess is used directly through std, no shell involved.
fn kill_process_tree(child: &tokio::process::Child) {
    #[cfg(windows)]
    {
        if let Some(pid) = child.id() {
            let mut command = std::process::Command::new("taskkill");
            command
                .args(["/T", "/F", "/PID", &pid.to_string()])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            // SAFETY: passing a constant flag; CreateProcess ignores nothing
            // else here. No window is shown for the helper process.
            use std::os::windows::process::CommandExt;
            command.creation_flags(CREATE_NO_WINDOW);
            let _ = command.status();
        }
    }
    #[cfg(not(windows))]
    {
        let _ = child;
    }
}

/// Runs ffmpeg with an argument array (never through a shell), no console
/// window, and kills it when the task is cancelled.
async fn run_ffmpeg(
    ffmpeg: &Path,
    args: &[String],
    part_dir: &Path,
    cancel: &CancellationToken,
) -> Result<()> {
    let mut command = Command::new(ffmpeg);
    command
        .args(args)
        .current_dir(part_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);
    let mut child = command
        .spawn()
        .map_err(|e| Error::new(ErrorKind::Internal, format!("无法启动 ffmpeg：{e}")))?;
    let mut stderr = child.stderr.take();
    let reader = tokio::spawn(async move {
        let mut collected = Vec::new();
        if let Some(pipe) = stderr.as_mut() {
            let mut buf = [0u8; 1024];
            loop {
                match pipe.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if collected.len() < 2048 {
                            collected.extend_from_slice(&buf[..n]);
                        }
                    }
                }
            }
        }
        collected
    });
    let status = tokio::select! {
        _ = cancel.cancelled() => {
            // On Windows a `.cmd` wrapper runs under cmd.exe, so killing the
            // direct child would leave the actual ffmpeg running. `taskkill /T`
            // terminates the whole tree. If that fails, fall back to killing
            // the direct child.
            kill_process_tree(&child);
            let _ = child.start_kill();
            let _ = child.wait().await;
            // Do not wait for the stderr reader: a wrapper script's children
            // may still hold the pipe open, and cancellation must return fast.
            reader.abort();
            return Err(cancelled_error());
        }
        status = child.wait() => status,
    };
    let stderr_bytes = reader.await.unwrap_or_default();
    match status {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => {
            let detail = String::from_utf8_lossy(&stderr_bytes);
            if detail.contains("No space left on device") {
                // What it could write is in the way of everything else on the disk.
                if let Some(out) = args.last() {
                    let _ = tokio::fs::remove_file(out).await;
                }
                return Err(disk_full("无法合并"));
            }
            let detail = detail.trim().lines().last().unwrap_or("").to_string();
            Err(Error::new(
                ErrorKind::Internal,
                if detail.is_empty() {
                    format!("退出码 {status}")
                } else {
                    detail
                },
            ))
        }
        Err(e) => Err(Error::new(ErrorKind::Internal, e.to_string())),
    }
}

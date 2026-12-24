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

use crate::{audio_format::concatenation_extension, fetch::cancelled_error};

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
        let mut first: Option<Option<usize>> = None;
        for piece in &self.pieces {
            match first {
                None => first = Some(piece.map),
                Some(prev) if prev != piece.map => return true,
                _ => {}
            }
        }
        false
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
/// +faststart`; a failed remux of a plain .ts keeps the .ts.
pub async fn join(
    part_dir: &Path,
    video: StreamFiles,
    audio: Option<StreamFiles>,
    ffmpeg: Option<&Path>,
    remux_mp4: bool,
    cancel: &CancellationToken,
) -> Result<Produced> {
    let needs_ffmpeg = audio.is_some()
        || video.changes_map()
        || audio.as_ref().is_some_and(StreamFiles::changes_map);
    if needs_ffmpeg {
        let Some(ffmpeg) = ffmpeg else {
            let reason = if audio.is_some() {
                "有独立音轨"
            } else {
                "初始化段在播放中途发生变化"
            };
            return Err(Error::new(
                ErrorKind::InvalidInput,
                format!(
                    "无法合并：{reason}，需要 ffmpeg 才能合并（直接拼接会丢失声音或损坏文件）。请安装 ffmpeg 并放到 PATH 后重试。"
                ),
            ));
        };
        return join_with_ffmpeg(part_dir, &video, audio.as_ref(), ffmpeg, remux_mp4, cancel).await;
    }

    let joined = part_dir.join("joined.part");
    if video.is_fmp4 {
        let Some(init) = video.maps.first() else {
            return Err(Error::new(ErrorKind::Internal, "无法合并：缺少初始化段"));
        };
        let mut files = Vec::with_capacity(1 + video.pieces.len());
        files.push(init.clone());
        files.extend(video.pieces.iter().map(|p| p.file.clone()));
        concat_files(&files, &joined, cancel).await?;
        if remux_mp4 && let Some(ffmpeg) = ffmpeg {
            let out = part_dir.join("remux.out");
            let args = remux_args(&joined, &out, "mp4");
            match run_ffmpeg(ffmpeg, &args, part_dir, cancel).await {
                Ok(()) if output_ready(&out).await => {
                    let _ = tokio::fs::remove_file(&joined).await;
                    return Ok(Produced {
                        file: out,
                        ext: "mp4",
                    });
                }
                Err(e) if e.kind == ErrorKind::Cancelled => return Err(e),
                _ => {
                    // Keep the plain concatenation: it is already a valid MP4.
                    let _ = tokio::fs::remove_file(&out).await;
                }
            }
        }
        return Ok(Produced {
            file: joined,
            ext: "mp4",
        });
    }

    // Plain MPEG-TS: concatenating the pieces in order is the standard join.
    let files: Vec<PathBuf> = video.pieces.iter().map(|p| p.file.clone()).collect();
    concat_files(&files, &joined, cancel).await?;
    if remux_mp4 && let Some(ffmpeg) = ffmpeg {
        let out = part_dir.join("remux.out");
        let args = remux_args(&joined, &out, "mp4");
        match run_ffmpeg(ffmpeg, &args, part_dir, cancel).await {
            Ok(()) if output_ready(&out).await => {
                let _ = tokio::fs::remove_file(&joined).await;
                return Ok(Produced {
                    file: out,
                    ext: "mp4",
                });
            }
            Err(e) if e.kind == ErrorKind::Cancelled => return Err(e),
            _ => {
                // Remux failed: keep the .ts and finish normally.
                let _ = tokio::fs::remove_file(&out).await;
            }
        }
    }
    Ok(Produced {
        file: joined,
        ext: "ts",
    })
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
        concat_files(&files, &file, cancel).await?;
        return Ok(Produced { file, ext });
    }

    let ffmpeg = ffmpeg.ok_or_else(|| {
        Error::new(
            ErrorKind::InvalidInput,
            "无法保存仅音频：此音轨格式需要 ffmpeg 抽取或封装",
        )
    })?;
    let list = write_local_playlist(part_dir, "extract_audio.m3u8", &audio, None).await?;
    let file = part_dir.join("extract-audio.out");
    match tokio::fs::remove_file(&file).await {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(Error::new(ErrorKind::Io, "无法清理上次的仅音频临时文件")),
    }
    let mut args = quiet_args();
    input(&mut args, PIECE_FORMATS, &list);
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
    let tmp = out.with_extension("tmp");
    let result = concat_inner(files, &tmp, cancel).await;
    match result {
        Ok(()) => {
            tokio::fs::rename(&tmp, out)
                .await
                .map_err(|e| Error::new(ErrorKind::Io, format!("无法保存合并结果：{e}")))?;
            Ok(())
        }
        Err(e) => {
            let _ = tokio::fs::remove_file(&tmp).await;
            Err(e)
        }
    }
}

async fn concat_inner(files: &[PathBuf], tmp: &Path, cancel: &CancellationToken) -> Result<()> {
    let mut dst = tokio::fs::File::create(tmp)
        .await
        .map_err(|e| Error::new(ErrorKind::Io, format!("无法创建合并文件：{e}")))?;
    let mut buf = vec![0u8; 256 * 1024];
    for path in files {
        let mut src = tokio::fs::File::open(path).await.map_err(|e| {
            Error::new(
                ErrorKind::Io,
                format!("无法读取片段（{}）：{e}", path.display()),
            )
        })?;
        loop {
            let read = tokio::select! {
                _ = cancel.cancelled() => return Err(cancelled_error()),
                r = src.read(&mut buf) => r,
            }
            .map_err(|e| Error::new(ErrorKind::Io, format!("无法读取片段：{e}")))?;
            if read == 0 {
                break;
            }
            tokio::select! {
                _ = cancel.cancelled() => return Err(cancelled_error()),
                r = dst.write_all(&buf[..read]) => r,
            }
            .map_err(|e| Error::new(ErrorKind::Io, format!("无法写入合并文件：{e}")))?;
        }
    }
    dst.flush()
        .await
        .map_err(|e| Error::new(ErrorKind::Io, format!("无法写入合并文件：{e}")))?;
    dst.sync_all()
        .await
        .map_err(|e| Error::new(ErrorKind::Io, format!("无法写入合并文件：{e}")))?;
    Ok(())
}

/// Formats a downloaded file may turn out to be. Never a playlist: that could name
/// other files of this computer.
const FILE_FORMATS: &str =
    "mov,matroska,webm,mpegts,mpeg,avi,flv,asf,mp3,aac,ac3,eac3,ogg,flac,wav";

/// What a playlist of our own may lead to.
const PIECE_FORMATS: &str = "hls,mpegts,mov,aac,mp3,ac3,eac3";

fn file_input(args: &mut Vec<String>, file: &Path) {
    input(args, FILE_FORMATS, file);
}

/// Every input goes through here: ffmpeg opens local files only, in known formats.
fn input(args: &mut Vec<String>, formats: &str, file: &Path) {
    let limits = [
        "-protocol_whitelist",
        "file",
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
            Err(e) if e.kind == ErrorKind::Cancelled => return Err(e),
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
        ErrorKind::Cancelled => e,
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
        ErrorKind::Cancelled => e,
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

fn remux_args(joined: &Path, output: &Path, format: &str) -> Vec<String> {
    let mut args = quiet_args();
    file_input(&mut args, joined);
    args.extend(["-c", "copy", "-movflags", "+faststart", "-f", format].map(String::from));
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
    args.push("-c".into());
    args.push("copy".into());
    let container = if remux_mp4 || video.is_fmp4 {
        "mp4"
    } else {
        "mpegts"
    };
    if container == "mp4" && remux_mp4 {
        args.push("-movflags".into());
        args.push("+faststart".into());
    }
    let out = part_dir.join("ffmpeg.out");
    args.push("-f".into());
    args.push(container.into());
    args.push(out.to_string_lossy().into_owned());
    match run_ffmpeg(ffmpeg, &args, part_dir, cancel).await {
        Ok(()) => Ok(Produced {
            file: out,
            ext: if container == "mp4" { "mp4" } else { "ts" },
        }),
        Err(e) if e.kind == ErrorKind::Cancelled => Err(e),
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
    let ext = extension.unwrap_or(if stream.is_fmp4 { "m4s" } else { "ts" });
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
        .map_err(|e| Error::new(ErrorKind::Io, format!("无法写入合并列表：{e}")))?;
    Ok(path)
}

/// A piece that is itself a playlist could name other files of this computer. The list
/// of formats has to allow our own playlist, and older versions of ffmpeg open one
/// inside another, so these are found here.
async fn is_playlist(piece: &Path) -> Result<bool> {
    let read_error = |e| Error::new(ErrorKind::Io, format!("无法读取片段：{e}"));
    let mut file = tokio::fs::File::open(piece).await.map_err(read_error)?;
    let mut head = [0; 10];
    // ffmpeg looks behind any number of ID3 tags.
    loop {
        let mut got = 0;
        while got < head.len() {
            match file.read(&mut head[got..]).await.map_err(read_error)? {
                0 => break,
                n => got += n,
            }
        }
        let Some(tag) = id3_length(&head[..got]) else {
            return Ok(head[..got].starts_with(b"#EXTM3U"));
        };
        file.seek(SeekFrom::Current(tag as i64 - head.len() as i64))
            .await
            .map_err(read_error)?;
    }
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
                .map_err(|e| Error::new(ErrorKind::Io, format!("无法准备合并文件：{e}")))?;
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

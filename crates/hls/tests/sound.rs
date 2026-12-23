//! Videos whose sound comes from a second link, or of which only the sound is wanted.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use common::*;
use sluice_core::{Engine, ErrorKind, Job, Outcome, RequestSpec, Result, Sound, TaskKind};
use sluice_hls::{HlsEngine, SoundEngine};
use sluice_http::HttpEngine;
use sluice_testserver::{Route, TestServer};

fn engine(ffmpeg: Option<PathBuf>) -> SoundEngine {
    SoundEngine::new(Arc::new(HttpEngine::new(client())), ffmpeg)
}

fn route(body: Vec<u8>, kind: &str) -> Route {
    Route {
        body: body.into(),
        headers: vec![
            ("Content-Type".into(), kind.into()),
            ("ETag".into(), "\"one\"".into()),
        ],
        ..Route::default()
    }
}

/// Runs ffmpeg in `dir` and reads what it made.
fn make(ffmpeg: &Path, dir: &Path, args: &str, name: &str) -> Vec<u8> {
    let made = Command::new(ffmpeg)
        .current_dir(dir)
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(args.split(' '))
        .arg(name)
        .output()
        .expect("ffmpeg");
    let problem = String::from_utf8_lossy(&made.stderr);
    assert!(made.status.success(), "{problem}");
    std::fs::read(dir.join(name)).expect("made")
}

const PICTURE: &str =
    "-f lavfi -i testsrc=duration=3:size=320x240:rate=10 -c:v libx264 -preset ultrafast";
const TONE: &str = "-f lavfi -i sine=frequency=440:duration=3";

struct Tools {
    ffmpeg: PathBuf,
    ffprobe: PathBuf,
}

fn tools() -> Option<Tools> {
    Some(Tools {
        ffmpeg: find_program("ffmpeg")?,
        ffprobe: find_program("ffprobe")?,
    })
}

fn request(server: &TestServer, video: &str, sound: Sound) -> RequestSpec {
    let mut request = RequestSpec::new(server.url(video));
    request.sound = Some(sound);
    request
}

fn from(server: &TestServer, audio: &str) -> Sound {
    let mut link = RequestSpec::new(server.url(audio));
    link.headers = vec![("Referer".into(), "http://127.0.0.1/audio-page".into())];
    Sound::From(Box::new(link))
}

async fn job(engine: &dyn Engine, request: RequestSpec, dir: &Path) -> Result<Job> {
    let probe = engine.probe(&request).await?;
    let mut job = make_job(&request.url, vec![], dir, "x", 2, false, None, None);
    job.target = dir.join(&probe.file_name);
    job.request = request;
    job.probe = probe;
    Ok(job)
}

async fn run(engine: &dyn Engine, request: RequestSpec, dir: &Path) -> Result<Outcome> {
    let job = job(engine, request, dir).await?;
    let parts = job_context(None);
    parts.connections.send_replace(2);
    engine.run(job, parts.ctx).await
}

fn names(dir: &Path) -> Vec<String> {
    let entries = std::fs::read_dir(dir).expect("dir").flatten();
    entries
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect()
}

#[tokio::test]
async fn picture_and_sound_become_one_file() {
    let Some(tools) = tools() else { return };
    let media = tempfile::tempdir().unwrap();
    let video = make(&tools.ffmpeg, media.path(), PICTURE, "v.mp4");
    let audio = make(&tools.ffmpeg, media.path(), TONE, "a.m4a");
    let whole = (video.len() + audio.len()) as u64;
    let server = TestServer::start().await;
    server.set("/v.mp4", route(video, "video/mp4"));
    server.set("/a.m4a", route(audio, "audio/mp4"));
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(Some(tools.ffmpeg));

    let wanted = request(&server, "/v.mp4", from(&server, "/a.m4a"));
    let probe = engine.probe(&wanted).await.unwrap();
    assert_eq!((probe.kind, probe.total), (TaskKind::Http, Some(whole)));
    assert!(probe.resumable);
    let done = run(&engine, wanted, dir.path()).await.expect("merged");

    assert_eq!(names(dir.path()), ["v.mp4"], "nothing else stays");
    let (duration, streams) = ffprobe(&tools.ffprobe, &done.path);
    assert!((2.5..=3.5).contains(&duration), "{duration}");
    assert_eq!(streams, ["video", "audio"]);
    let of_audio = |s: &sluice_testserver::Seen| {
        let own = ("referer".into(), "http://127.0.0.1/audio-page".into());
        s.path != "/a.m4a" || s.headers.contains(&own)
    };
    assert!(server.seen().iter().all(of_audio), "each link its headers");
}

#[tokio::test]
async fn formats_that_do_not_fit_together_end_as_mkv() {
    let Some(tools) = tools() else { return };
    let media = tempfile::tempdir().unwrap();
    let vp8 = "-f lavfi -i testsrc=duration=1:size=160x120:rate=5 -c:v libvpx";
    let video = make(&tools.ffmpeg, media.path(), vp8, "v.webm");
    let audio = make(&tools.ffmpeg, media.path(), TONE, "a.m4a");
    let server = TestServer::start().await;
    server.set("/v", route(video, "video/webm"));
    server.set("/a", route(audio, "audio/mp4"));
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(Some(tools.ffmpeg));
    let wanted = request(&server, "/v", from(&server, "/a"));
    let done = run(&engine, wanted, dir.path()).await.expect("merged");
    assert_eq!(done.path.extension().unwrap(), "mkv");
    assert_eq!(ffprobe(&tools.ffprobe, &done.path).1, ["video", "audio"]);
}

#[tokio::test]
async fn a_pause_keeps_what_both_files_have() {
    let Some(tools) = tools() else { return };
    let media = tempfile::tempdir().unwrap();
    let video = make(&tools.ffmpeg, media.path(), PICTURE, "v.mp4");
    let wav = make(&tools.ffmpeg, media.path(), TONE, "a.wav");
    let server = TestServer::start().await;
    server.set("/v.mp4", route(video.clone(), "video/mp4"));
    let slow = Route {
        bytes_per_sec: Some(60_000),
        ..route(wav.clone(), "audio/wav")
    };
    server.set("/a.wav", slow);
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(Some(tools.ffmpeg));
    let wanted = request(&server, "/v.mp4", from(&server, "/a.wav"));
    let mut first = job(&engine, wanted, dir.path()).await.unwrap();
    first.connections = 1;

    let parts = job_context(None);
    parts.connections.send_replace(1);
    let (cancel, mut progress) = (parts.cancel.clone(), parts.progress.clone());
    let reached = video.len() as u64 + 60_000;
    let stop = async {
        let seen = progress.wait_for(|p| p.done >= reached);
        let seen = tokio::time::timeout(Duration::from_secs(20), seen).await;
        assert!(seen.expect("sound under way").is_ok());
        cancel.cancel();
    };
    let (ended, ()) = tokio::join!(engine.run(first.clone(), parts.ctx), stop);
    assert_eq!(ended.unwrap_err().kind, ErrorKind::Cancelled);
    assert!(!dir.path().join("v.mp4").exists());

    server.set("/a.wav", route(wav, "audio/wav"));
    let before = server.seen().len();
    first.checkpoint = parts.sink.last();
    assert!(first.checkpoint.is_some());
    let again = job_context(first.checkpoint.clone());
    again.connections.send_replace(1);
    let done = engine.run(first, again.ctx).await.expect("goes on");
    let asked = server.seen().split_off(before);
    assert!(asked.iter().all(|s| s.path != "/v.mp4"), "video was done");
    let from_middle = |s: &sluice_testserver::Seen| {
        let mut ranges = s.headers.iter().filter(|(name, _)| name == "range");
        ranges.any(|(_, v)| !v.starts_with("bytes=0-"))
    };
    assert!(asked.iter().any(from_middle), "sound starts over");
    assert_eq!(ffprobe(&tools.ffprobe, &done.path).1, ["video", "audio"]);
}

#[tokio::test]
async fn only_the_sound_of_a_video() {
    let Some(tools) = tools() else { return };
    let media = tempfile::tempdir().unwrap();
    let both = format!("{TONE} {PICTURE}");
    let silent = make(&tools.ffmpeg, media.path(), PICTURE, "silent.mp4");
    let both = make(&tools.ffmpeg, media.path(), &both, "both.mp4");
    let vorbis = format!("{TONE} -c:a libvorbis");
    let vorbis = make(&tools.ffmpeg, media.path(), &vorbis, "v.webm");
    let server = TestServer::start().await;
    server.set("/both.mp4", route(both, "video/mp4"));
    server.set("/silent.mp4", route(silent, "video/mp4"));
    server.set("/v.webm", route(vorbis, "video/webm"));
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(Some(tools.ffmpeg));

    for (link, name) in [("/both.mp4", "both.m4a"), ("/v.webm", "v.ogg")] {
        let wanted = request(&server, link, Sound::Only);
        let done = run(&engine, wanted, dir.path()).await.expect("sound");
        assert_eq!(done.path.file_name().unwrap(), name);
        assert_eq!(ffprobe(&tools.ffprobe, &done.path).1, ["audio"]);
    }
    let wanted = request(&server, "/silent.mp4", Sound::Only);
    let e = run(&engine, wanted, dir.path()).await.unwrap_err();
    assert!(e.message.contains("没有声音"), "{}", e.message);
}

#[tokio::test]
async fn only_the_sound_of_a_playlist() {
    let Some(tools) = tools() else { return };
    let server = TestServer::start().await;
    let media = tempfile::tempdir().unwrap();
    let (separate, _) = generate_separate_media(&tools.ffmpeg, media.path()).expect("media");
    for (name, bytes) in separate {
        server.set(&format!("/two/{name}"), route(bytes, ""));
    }
    let media = tempfile::tempdir().unwrap();
    let one = format!("{TONE} {PICTURE} -f hls -hls_list_size 0");
    make(&tools.ffmpeg, media.path(), &one, "one.m3u8");
    for name in names(media.path()) {
        let bytes = std::fs::read(media.path().join(&name)).unwrap();
        server.set(&format!("/one/{name}"), route(bytes, ""));
    }
    let hls = HlsEngine::new(client(), Some(tools.ffmpeg));
    for link in ["/two/master.m3u8", "/one/one.m3u8"] {
        let dir = tempfile::tempdir().unwrap();
        let before = server.seen().len();
        let wanted = request(&server, link, Sound::Only);
        let done = run(&hls, wanted, dir.path()).await.expect("sound");
        assert_eq!(ffprobe(&tools.ffprobe, &done.path).1, ["audio"], "{link}");
        assert_eq!(names(dir.path()).len(), 1, "{link}");
        let video = |s: &sluice_testserver::Seen| s.path.starts_with("/two/video_seg");
        assert!(!server.seen()[before..].iter().any(video), "not needed");
    }
}

#[tokio::test]
async fn what_cannot_work_is_said_before_anything_is_downloaded() {
    let server = TestServer::start().await;
    server.set("/v.mp4", route(vec![1; 5000], "video/mp4"));
    server.set(
        "/page",
        route(b"<html>sign in</html>".to_vec(), "text/html"),
    );
    let list = b"#EXTM3U\n#EXTINF:1,\na.ts\n#EXT-X-ENDLIST\n".to_vec();
    let mime = "application/vnd.apple.mpegurl";
    server.set("/list.m3u8", route(list, mime));
    let fake = Some(PathBuf::from("no-such-ffmpeg.exe"));

    let two = || from(&server, "/v.mp4");
    let e = engine(None).probe(&request(&server, "/v.mp4", two())).await;
    assert!(e.unwrap_err().message.contains("ffmpeg"));
    let only = request(&server, "/v.mp4", Sound::Only);
    let e = engine(None).probe(&only).await;
    assert!(e.unwrap_err().message.contains("ffmpeg"));
    let page = request(&server, "/v.mp4", from(&server, "/page"));
    let e = engine(fake.clone()).probe(&page).await;
    assert!(e.unwrap_err().message.contains("网页"));
    let list = request(&server, "/list.m3u8", two());
    let e = engine(fake.clone()).probe(&list).await;
    assert!(e.unwrap_err().message.contains("m3u8"));
    let hls = HlsEngine::new(client(), fake);
    let e = hls.probe(&list).await;
    assert!(e.unwrap_err().message.contains("m3u8"));
}

#[tokio::test]
async fn a_playlist_in_disguise_opens_no_other_file() {
    let Some(tools) = tools() else { return };
    let media = tempfile::tempdir().unwrap();
    make(&tools.ffmpeg, media.path(), TONE, "private.ts");
    let private = media.path().join("private.ts");
    let private = private.to_string_lossy().replace('\\', "/");
    let list = format!("#EXTM3U\n#EXTINF:3,\nfile:{private}\n#EXT-X-ENDLIST\n");
    let server = TestServer::start().await;
    server.set("/v.mp4", route(list.into_bytes(), "video/mp4"));
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(Some(tools.ffmpeg));
    let wanted = request(&server, "/v.mp4", Sound::Only);
    assert!(run(&engine, wanted, dir.path()).await.is_err());
}

#[tokio::test]
async fn files_without_a_choice_go_straight_through() {
    let server = TestServer::start().await;
    server.set("/v.mp4", route(vec![7; 5000], "video/mp4"));
    let dir = tempfile::tempdir().unwrap();
    let plain = RequestSpec::new(server.url("/v.mp4"));
    let done = run(&engine(None), plain, dir.path()).await.expect("plain");
    assert_eq!(std::fs::read(done.path).unwrap(), vec![7; 5000]);
}

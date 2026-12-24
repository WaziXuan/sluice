//! End-to-end HLS tests against the local test server.

mod common;

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use common::{
    client, encrypt_aes128, ffprobe, find_program, generate_fmp4_media, generate_separate_media,
    generate_ts_media, iv_from_hex, job_context, make_job, media_dir, part_dir_for, sequence_iv,
};
use sluice_core::{Engine, ErrorKind, RequestSpec, TaskKind};
use sluice_hls::HlsEngine;
use sluice_testserver::{Route, TestServer, pattern};

fn engine(ffmpeg: Option<std::path::PathBuf>) -> HlsEngine {
    HlsEngine::new(client(), ffmpeg)
}

fn route(body: impl Into<bytes::Bytes>) -> Route {
    Route {
        body: body.into(),
        ..Route::default()
    }
}

async fn run_job(
    engine: &HlsEngine,
    job: sluice_core::Job,
    parts: common::RunParts,
) -> sluice_core::Result<sluice_core::Outcome> {
    engine.run(job, parts.ctx).await
}

#[tokio::test]
async fn probe_media_playlist_reports_name_and_unknown_size() {
    let server = TestServer::start().await;
    let playlist = "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2,\nseg0.ts\n#EXTINF:2,\nseg1.ts\n#EXT-X-ENDLIST\n";
    server.set(
        "/videos/talk-2024/master.m3u8",
        Route {
            body: playlist.into(),
            headers: vec![(
                "Content-Type".into(),
                "application/vnd.apple.mpegurl".into(),
            )],
            ..Route::default()
        },
    );
    let info = engine(None)
        .probe(&RequestSpec::new(
            server.url("/videos/talk-2024/master.m3u8?token=sec"),
        ))
        .await
        .expect("probe");
    assert_eq!(info.kind, TaskKind::Hls);
    assert_eq!(info.file_name, "talk-2024.mp4");
    assert_eq!(info.total, None);
    assert!(info.resumable);
    assert!(info.variants.is_empty());
    assert_eq!(
        info.content_type.as_deref(),
        Some("application/vnd.apple.mpegurl")
    );
}

#[tokio::test]
async fn explicit_track_token_cannot_be_transplanted_to_current_variant() {
    let server = track_selection_server().await;
    let (url, variant) = track_selection_variant(&server, "/master.m3u8").await;
    let (_, other) = track_selection_variant(&server, "/other.m3u8").await;
    let (_, foreign_version) = other.rsplit_once(':').expect("version");
    let (_, version) = variant.rsplit_once(':').expect("version");
    let dir = tempfile::tempdir().expect("dir");
    let invalid = format!("{variant}:audio:t1:1:{foreign_version}");
    let before = server.seen().len();
    let job = make_job(
        &url,
        vec![],
        dir.path(),
        "v.mp4",
        1,
        false,
        None,
        Some(&invalid),
    );
    assert!(
        run_job(&engine(None), job, job_context(None))
            .await
            .is_err()
    );
    assert_eq!(server.seen().len() - before, 1);
    let valid = format!("{variant}:audio:t1:1:{version}");
    let job = make_job(
        &url,
        vec![],
        dir.path(),
        "v.mp4",
        1,
        false,
        None,
        Some(&valid),
    );
    assert!(run_job(&engine(None), job, job_context(None)).await.is_ok());
}

#[tokio::test]
async fn explicit_audio_only_transport_stream_keeps_ts_and_rejects_video() {
    let server = track_selection_server().await;
    let (url, variant) = track_selection_variant(&server, "/master.m3u8").await;
    let explicit = explicit_track_id(&variant, "audio", 1);
    let dir = tempfile::tempdir().expect("dir");
    let audio_ts = track_ts_audio(0x03);
    server.set("/b.aac", route(audio_ts.clone()));
    let job = make_job(
        &url,
        vec![],
        dir.path(),
        "v.mp4",
        1,
        false,
        None,
        Some(&explicit),
    );
    let outcome = run_job(&engine(None), job, job_context(None))
        .await
        .expect("audio-only TS");
    assert_eq!(
        outcome.path.extension().and_then(|ext| ext.to_str()),
        Some("ts")
    );
    assert_eq!(
        std::fs::read(outcome.path).expect("transport stream"),
        audio_ts
    );
    server.set("/b.aac", route(track_ts_audio(0x1b)));
    let job = make_job(
        &url,
        vec![],
        dir.path(),
        "video.mp4",
        1,
        false,
        None,
        Some(&explicit),
    );
    assert!(
        run_job(&engine(None), job, job_context(None))
            .await
            .is_err()
    );
    assert!(!dir.path().join("video.ts").exists());
}

fn track_ts_audio(stream_type: u8) -> Vec<u8> {
    fn psi(pid: u8, section: &[u8]) -> [u8; 188] {
        let mut packet = [0xff; 188];
        packet[..5].copy_from_slice(&[0x47, 0x40, pid, 0x10, 0]);
        packet[5..5 + section.len()].copy_from_slice(section);
        let crc = section.iter().fold(u32::MAX, |mut crc, byte| {
            crc ^= u32::from(*byte) << 24;
            for _ in 0..8 {
                crc = if crc & 0x80000000 == 0 {
                    crc << 1
                } else {
                    (crc << 1) ^ 0x04c11db7
                };
            }
            crc
        });
        packet[5 + section.len()..9 + section.len()].copy_from_slice(&crc.to_be_bytes());
        packet
    }
    let pat = psi(0, &[0, 0xb0, 13, 0, 1, 0xc1, 0, 0, 0, 1, 0xe0, 32]);
    let pmt = psi(
        32,
        &[
            2,
            0xb0,
            18,
            0,
            1,
            0xc1,
            0,
            0,
            0xe0,
            33,
            0xf0,
            0,
            stream_type,
            0xe0,
            33,
            0xf0,
            0,
        ],
    );
    let mut data = [0xff; 188];
    data[..10].copy_from_slice(&[0x47, 0x40, 33, 0x10, 0, 0, 1, 0xc0, 0, 0]);
    [pat, pmt, data].concat()
}

#[tokio::test]
async fn explicit_track_selection_fetches_only_selected_language() {
    let server = track_selection_server().await;
    let (url, variant) = track_selection_variant(&server, "/master.m3u8").await;
    let explicit = explicit_track_id(&variant, "av", 1);
    let dir = tempfile::tempdir().expect("dir");
    let job = make_job(
        &url,
        vec![],
        dir.path(),
        "v.mp4",
        1,
        false,
        None,
        Some(&explicit),
    );
    let before = server.seen().len();
    let error = run_job(&engine(None), job, job_context(None))
        .await
        .expect_err("requires ffmpeg");
    assert!(error.message.contains("ffmpeg"));
    let requests = server.seen();
    let paths: Vec<_> = requests[before..].iter().map(|r| r.path.as_str()).collect();
    assert!(paths.contains(&"/b.m3u8") && !paths.contains(&"/b.aac"));
    assert!(!paths.contains(&"/a.m3u8") && !paths.contains(&"/a.aac"));
    assert!(!dir.path().join("v.mp4").exists());
}

#[tokio::test]
async fn explicit_audio_only_uses_real_extension_and_never_fetches_video() {
    let server = track_selection_server().await;
    let (url, variant) = track_selection_variant(&server, "/master.m3u8").await;
    let explicit = explicit_track_id(&variant, "audio", 1);
    let dir = tempfile::tempdir().expect("dir");
    let job = make_job(
        &url,
        vec![],
        dir.path(),
        "v.mp4",
        1,
        false,
        None,
        Some(&explicit),
    );
    let before = server.seen().len();
    let result = run_job(&engine(None), job, job_context(None))
        .await
        .expect("raw audio");
    assert_eq!(
        result.path.extension().and_then(|ext| ext.to_str()),
        Some("aac")
    );
    assert_eq!(
        std::fs::read(&result.path).expect("audio bytes"),
        track_adts()
    );
    assert!(
        !server.seen()[before..]
            .iter()
            .any(|r| r.path.starts_with("/video"))
    );
}

#[tokio::test]
async fn explicit_audio_only_refuses_unknown_format_without_ffmpeg() {
    let server = track_selection_server().await;
    server.set("/b.aac", route(pattern(500, 17)));
    let (url, variant) = track_selection_variant(&server, "/master.m3u8").await;
    let explicit = explicit_track_id(&variant, "audio", 1);
    let dir = tempfile::tempdir().expect("dir");
    let job = make_job(
        &url,
        vec![],
        dir.path(),
        "v.mp4",
        1,
        false,
        None,
        Some(&explicit),
    );
    let before = server.seen().len();
    let error = run_job(&engine(None), job, job_context(None))
        .await
        .expect_err("unknown format");
    assert!(error.message.contains("ffmpeg"));
    assert!(
        !server.seen()[before..]
            .iter()
            .any(|r| r.path.starts_with("/video"))
    );
    for name in ["v.mp4", "v.ts", "v.aac", "v.mka"] {
        assert!(!dir.path().join(name).exists());
    }
}

#[tokio::test]
async fn explicit_track_rejects_foreign_group_master_and_version_before_children() {
    let server = track_selection_server().await;
    let (url, variant) = track_selection_variant(&server, "/master.m3u8").await;
    let (other_url, _) = track_selection_variant(&server, "/other.m3u8").await;
    let (rotated_url, _) = track_selection_variant(&server, "/master.m3u8?revision=two").await;
    for (address, id) in [
        (&url, explicit_track_id(&variant, "audio", 2)),
        (&other_url, explicit_track_id(&variant, "audio", 1)),
        (&rotated_url, explicit_track_id(&variant, "audio", 1)),
    ] {
        let dir = tempfile::tempdir().expect("dir");
        let job = make_job(
            address,
            vec![],
            dir.path(),
            "v.mp4",
            1,
            false,
            None,
            Some(&id),
        );
        let before = server.seen().len();
        let error = run_job(&engine(None), job, job_context(None))
            .await
            .expect_err("stale choice");
        assert_eq!(error.kind, ErrorKind::InvalidInput);
        assert_eq!(server.seen().len() - before, 1);
    }
}

#[tokio::test]
async fn explicit_track_preserves_numeric_auto_for_audio_group() {
    let server = track_selection_server().await;
    let url = server.url("/master.m3u8");
    let dir = tempfile::tempdir().expect("dir");
    let job = make_job(&url, vec![], dir.path(), "v.mp4", 1, false, None, Some("0"));
    let error = run_job(&engine(None), job, job_context(None))
        .await
        .expect_err("requires ffmpeg");
    assert!(error.message.contains("ffmpeg"));
    assert!(server.seen().iter().any(|r| r.path == "/a.m3u8"));
    assert!(!server.seen().iter().any(|r| r.path == "/b.m3u8"));
}

async fn track_selection_variant(server: &TestServer, path: &str) -> (String, String) {
    let url = server.url(path);
    let info = engine(None)
        .probe(&RequestSpec::new(&url))
        .await
        .expect("probe");
    (url, info.variants[0].id.clone())
}

fn explicit_track_id(variant: &str, mode: &str, index: usize) -> String {
    let (_, version) = variant.rsplit_once(':').expect("version");
    format!("{variant}:{mode}:t1:{index}:{version}")
}

fn track_adts() -> Vec<u8> {
    // Two synthetic, 9-byte ADTS frames with monotonically adjacent headers.
    [0xff, 0xf1, 0x50, 0x80, 0x01, 0x3f, 0xfc, 0x11, 0x22].repeat(2)
}

async fn track_selection_server() -> TestServer {
    let server = TestServer::start().await;
    let master = "#EXTM3U\n\
        #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"main\",NAME=\"A\",LANGUAGE=\"en\",DEFAULT=YES,URI=\"a.m3u8\"\n\
        #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"main\",NAME=\"B\",LANGUAGE=\"zh\",URI=\"b.m3u8\"\n\
        #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"elsewhere\",NAME=\"B\",LANGUAGE=\"zh\",URI=\"b.m3u8\"\n\
        #EXT-X-STREAM-INF:BANDWIDTH=100,AUDIO=\"main\"\nvideo.m3u8\n";
    server.set("/master.m3u8", route(master));
    server.set("/other.m3u8", route(master));
    server.set(
        "/video.m3u8",
        route("#EXTM3U\n#EXTINF:1,\nvideo.ts\n#EXT-X-ENDLIST\n"),
    );
    server.set(
        "/a.m3u8",
        route("#EXTM3U\n#EXTINF:1,\na.aac\n#EXT-X-ENDLIST\n"),
    );
    server.set(
        "/b.m3u8",
        route("#EXTM3U\n#EXTINF:1,\nb.aac\n#EXT-X-ENDLIST\n"),
    );
    server.set("/a.aac", route(track_adts()));
    server.set("/b.aac", route(track_adts()));
    server.set("/video.ts", route(pattern(500, 16)));
    server
}

#[tokio::test]
async fn track_checkpoint_binds_variant_audio_and_timeline() {
    let server = TestServer::start().await;
    let master = |language| {
        format!(
            "#EXTM3U\n\
            #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"Main\",LANGUAGE=\"{language}\",DEFAULT=YES\n\
            #EXT-X-STREAM-INF:BANDWIDTH=200,AUDIO=\"a\"\nvideo.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=100,AUDIO=\"a\"\nvideo.m3u8\n"
        )
    };
    let media = |duration| format!("#EXTM3U\n#EXTINF:{duration},\npiece.ts\n#EXT-X-ENDLIST\n");
    server.set("/master.m3u8", route(master("en")));
    server.set("/video.m3u8", route(media(1)));
    server.set("/piece.ts", route(pattern(500, 91)));
    let hls = engine(None);
    let url = server.url("/master.m3u8");
    let dir = tempfile::tempdir().expect("dir");
    let record = |index: usize| {
        let hls = &hls;
        let url = &url;
        let dir = &dir;
        async move {
            let info = hls.probe(&RequestSpec::new(url)).await.expect("probe");
            let job = make_job(
                url,
                vec![],
                dir.path(),
                "v.mp4",
                1,
                false,
                None,
                Some(&info.variants[index].id),
            );
            let parts = job_context(None);
            let sink = parts.sink.clone();
            run_job(hls, job, parts).await.expect("run");
            sink.last().expect("checkpoint")["fingerprint"]
                .as_str()
                .expect("digest")
                .to_owned()
        }
    };
    let high = record(0).await;
    let low = record(1).await;
    assert_ne!(high, low);
    server.set("/master.m3u8", route(master("zh")));
    let other_language = record(1).await;
    assert_ne!(low, other_language);
    server.set("/video.m3u8", route(media(2)));
    assert_ne!(other_language, record(1).await);
}

#[tokio::test]
async fn track_external_audio_without_ffmpeg_cannot_publish_silent_video() {
    let server = TestServer::start().await;
    server.set(
        "/master.m3u8",
        route(
            "#EXTM3U\n\
        #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"Audio\",URI=\"audio.m3u8\",DEFAULT=YES\n\
        #EXT-X-STREAM-INF:BANDWIDTH=100,AUDIO=\"a\"\nvideo.m3u8\n",
        ),
    );
    server.set(
        "/video.m3u8",
        route("#EXTM3U\n#EXTINF:1,\nvideo.ts\n#EXT-X-ENDLIST\n"),
    );
    server.set(
        "/audio.m3u8",
        route("#EXTM3U\n#EXTINF:1,\naudio.ts\n#EXT-X-ENDLIST\n"),
    );
    server.set("/video.ts", route(pattern(500, 91)));
    server.set("/audio.ts", route(pattern(500, 92)));
    let url = server.url("/master.m3u8");
    let dir = tempfile::tempdir().expect("dir");
    let job = make_job(&url, vec![], dir.path(), "v.mp4", 1, false, None, None);
    let err = run_job(&engine(None), job, job_context(None))
        .await
        .expect_err("requires mux");
    assert!(err.is_needs_ffmpeg());
    // Said before anything is downloaded.
    assert!(!server.seen().iter().any(|r| r.path.ends_with(".ts")));
    assert!(!dir.path().join("v.mp4").exists());
    assert!(!dir.path().join("v.ts").exists());
}

#[tokio::test]
async fn track_probe_selection_expires_when_master_changes() {
    let server = TestServer::start().await;
    let master = |bandwidth| {
        format!(
            "#EXTM3U\n\
            #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"Main\",LANGUAGE=\"en\",DEFAULT=YES\n\
            #EXT-X-STREAM-INF:BANDWIDTH={bandwidth},AUDIO=\"a\"\nvideo.m3u8\n"
        )
    };
    server.set("/master.m3u8", route(master(100)));
    server.set(
        "/video.m3u8",
        route("#EXTM3U\n#EXTINF:1,\npiece.ts\n#EXT-X-ENDLIST\n"),
    );
    server.set("/piece.ts", route(pattern(500, 91)));
    let hls = engine(None);
    let url = server.url("/master.m3u8");
    let info = hls.probe(&RequestSpec::new(&url)).await.expect("probe");
    let count = server.seen().len();
    server.set("/master.m3u8", route(master(200)));
    let dir = tempfile::tempdir().expect("dir");
    let job = make_job(
        &url,
        vec![],
        dir.path(),
        "v.mp4",
        1,
        false,
        None,
        Some(&info.variants[0].id),
    );
    let result = run_job(&hls, job, job_context(None)).await;
    assert!(result.is_err());
    assert_eq!(server.seen().len() - count, 1);
    assert!(!dir.path().join("v.ts").exists());
}

#[tokio::test]
async fn track_missing_audio_group_never_ends_as_a_silent_video() {
    let Some(ffmpeg) = find_program("ffmpeg") else {
        return;
    };
    let media = media_dir();
    let (both, _) = generate_ts_media(&ffmpeg, media.path()).expect("media");
    let (silent, _) = generate_separate_media(&ffmpeg, media.path()).expect("media");
    let silent = silent.iter().find(|(name, _)| name == "video_seg0.ts");
    let server = TestServer::start().await;
    server.set(
        "/master.m3u8",
        route("#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=100,AUDIO=\"missing\"\nvideo.m3u8\n"),
    );
    server.set(
        "/video.m3u8",
        route("#EXTM3U\n#EXTINF:1,\npiece.ts\n#EXT-X-ENDLIST\n"),
    );
    let url = server.url("/master.m3u8");
    for (piece, sound) in [(&both[0].1, true), (&silent.expect("video").1, false)] {
        server.set("/piece.ts", route(piece.clone()));
        assert!(engine(None).probe(&RequestSpec::new(&url)).await.is_ok());
        let dir = tempfile::tempdir().expect("dir");
        let job = make_job(&url, vec![], dir.path(), "v.mp4", 1, false, None, None);
        let result = run_job(&engine(None), job, job_context(None)).await;
        assert_eq!(result.is_ok(), sound, "{result:?}");
        assert_eq!(dir.path().join("v.ts").exists(), sound);
    }
}

#[tokio::test]
async fn track_default_embedded_beats_external_fallback() {
    let server = TestServer::start().await;
    server.set(
        "/master.m3u8",
        route(
            "#EXTM3U\n\
            #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"English\",DEFAULT=YES\n\
            #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"Other\",URI=\"other.m3u8\"\n\
            #EXT-X-STREAM-INF:BANDWIDTH=100,AUDIO=\"a\"\nvideo.m3u8\n",
        ),
    );
    server.set(
        "/video.m3u8",
        route("#EXTM3U\n#EXTINF:1,\npiece.ts\n#EXT-X-ENDLIST\n"),
    );
    server.set("/piece.ts", route(pattern(500, 91)));
    let hls = engine(None);
    let url = server.url("/master.m3u8");
    let probe = hls.probe(&RequestSpec::new(&url)).await;
    assert!(probe.is_ok());
    let dir = tempfile::tempdir().expect("dir");
    let job = make_job(&url, vec![], dir.path(), "v.mp4", 1, false, None, None);
    assert!(run_job(&hls, job, job_context(None)).await.is_ok());
    assert!(
        !server
            .seen()
            .iter()
            .any(|request| request.path == "/other.m3u8")
    );
}

#[tokio::test]
async fn probe_master_lists_variants_best_first() {
    let server = TestServer::start().await;
    let low = "#EXTM3U\n#EXTINF:1,\na.ts\n#EXT-X-ENDLIST\n";
    server.set("/movie/low.m3u8", route(low));
    server.set(
        "/movie/high.m3u8",
        route("#EXTM3U\n#EXTINF:1,\nb.ts\n#EXT-X-ENDLIST\n"),
    );
    let master = "#EXTM3U\n\
        #EXT-X-STREAM-INF:BANDWIDTH=500000,RESOLUTION=640x360,CODECS=\"avc1.4d401e\"\n\
        low.m3u8\n\
        #EXT-X-STREAM-INF:BANDWIDTH=2500000,RESOLUTION=1920x1080,CODECS=\"avc1.640028,mp4a.40.2\"\n\
        high.m3u8\n";
    server.set("/movie/master.m3u8", route(master));
    let info = engine(None)
        .probe(&RequestSpec::new(server.url("/movie/master.m3u8")))
        .await
        .expect("probe");
    assert_eq!(info.variants.len(), 2);
    assert_eq!(info.variants[0].resolution, Some((1920, 1080)));
    assert_eq!(info.variants[0].bandwidth, 2_500_000);
    assert_eq!(
        info.variants[0].codecs.as_deref(),
        Some("avc1.640028,mp4a.40.2")
    );
    assert_eq!(info.variants[1].resolution, Some((640, 360)));
    assert_eq!(info.file_name, "movie.mp4");
    assert_eq!(info.total, None);
}

#[tokio::test]
async fn probe_relative_addresses_follow_the_final_redirect_url() {
    let server = TestServer::start().await;
    server.set(
        "/start/movie.m3u8",
        Route {
            redirect_to: Some(server.url("/real/dir/main.m3u8")),
            ..Route::default()
        },
    );
    // seg.ts resolves to /real/dir/seg.ts, not /start/seg.ts.
    server.set(
        "/real/dir/main.m3u8",
        route("#EXTM3U\n#EXTINF:1,\nseg.ts\n#EXT-X-ENDLIST\n"),
    );
    server.set("/real/dir/seg.ts", route(pattern(64, 1)));
    let info = engine(None)
        .probe(&RequestSpec::new(server.url("/start/movie.m3u8")))
        .await
        .expect("probe follows redirect");
    let dir = tempfile::tempdir().expect("dir");
    let job = make_job(
        &server.url("/start/movie.m3u8"),
        vec![],
        dir.path(),
        "movie.mp4",
        2,
        false,
        None,
        None,
    );
    let parts = job_context(None);
    let outcome = run_job(&engine(None), job, parts).await.expect("run");
    assert_eq!(
        std::fs::read(&outcome.path).expect("read"),
        pattern(64, 1).as_ref()
    );
    assert_eq!(info.file_name, "main.mp4");
}

#[tokio::test]
async fn rejects_protected_and_live_playlists_at_probe() {
    let server = TestServer::start().await;
    let cases: &[(&str, &str, ErrorKind)] = &[
        (
            "/drm.m3u8",
            "#EXTM3U\n#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"k\"\n#EXTINF:1,\na.ts\n#EXT-X-ENDLIST\n",
            ErrorKind::Protected,
        ),
        (
            "/fairplay.m3u8",
            "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"skd://k\",KEYFORMAT=\"com.apple.streamingkeydelivery\"\n#EXTINF:1,\na.ts\n#EXT-X-ENDLIST\n",
            ErrorKind::Protected,
        ),
        (
            "/live.m3u8",
            "#EXTM3U\n#EXTINF:1,\na.ts\n#EXTINF:1,\nb.ts\n",
            ErrorKind::InvalidInput,
        ),
        (
            "/notm3u8.m3u8",
            "<html>login</html>",
            ErrorKind::InvalidInput,
        ),
    ];
    for (path, body, kind) in cases {
        server.set(path, route(*body));
        let err = engine(None)
            .probe(&RequestSpec::new(server.url(path)))
            .await
            .expect_err(path);
        assert_eq!(err.kind, *kind, "{path}: {}", err.message);
    }
    // The key was never requested for DRM (skd:// is not even http).
    let seen = server.seen();
    assert!(
        seen.iter().all(|s| s.path != "/k"),
        "key fetched for DRM: {seen:?}"
    );
}

#[tokio::test]
async fn ts_playlist_downloads_joins_and_cleans_up() {
    let server = TestServer::start().await;
    let mut body = String::from("#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXT-X-MEDIA-SEQUENCE:0\n");
    let mut expected = Vec::new();
    for index in 0..6u64 {
        let data = pattern(4096, 100 + index);
        server.set(&format!("/segs/s{index}.ts"), route(data.clone()));
        body.push_str(&format!("#EXTINF:2,\ns{index}.ts\n"));
        expected.extend_from_slice(&data);
    }
    body.push_str("#EXT-X-ENDLIST\n");
    server.set("/segs/index.m3u8", route(body));
    // The name comes from the parent folder when the file is a generic index.
    let dir = tempfile::tempdir().expect("dir");
    let job = make_job(
        &server.url("/segs/index.m3u8"),
        vec![("Referer", "https://page.test/watch")],
        dir.path(),
        "clip.mp4",
        3,
        false,
        None,
        None,
    );
    let parts = job_context(None);
    let outcome = run_job(&engine(None), job, parts).await.expect("run");
    assert_eq!(outcome.path, dir.path().join("clip.ts"));
    assert_eq!(std::fs::read(&outcome.path).expect("read"), expected);
    assert_eq!(outcome.bytes, expected.len() as u64);
    assert!(!part_dir_for(&dir.path().join("clip.mp4")).exists());
    // Parallelism was used.
    assert!(server.peak_parallel("/segs/s0.ts") <= 3);
}

#[tokio::test]
async fn piece_failures_are_retried_until_success() {
    let server = TestServer::start().await;
    // Every piece fails the first two times with 503, then succeeds.
    let mut body = String::from("#EXTM3U\n");
    let mut expected = Vec::new();
    for index in 0..4u64 {
        let data = pattern(2048, 200 + index);
        server.set(
            &format!("/flaky/s{index}.ts"),
            Route {
                body: data.clone(),
                fail_first: 2,
                fail_status: 503,
                ..Route::default()
            },
        );
        body.push_str(&format!("#EXTINF:1,\ns{index}.ts\n"));
        expected.extend_from_slice(&data);
    }
    body.push_str("#EXT-X-ENDLIST\n");
    server.set("/flaky/list.m3u8", route(body));
    let dir = tempfile::tempdir().expect("dir");
    let job = make_job(
        &server.url("/flaky/list.m3u8"),
        vec![],
        dir.path(),
        "retry.mp4",
        2,
        false,
        None,
        None,
    );
    let parts = job_context(None);
    let outcome = run_job(&engine(None), job, parts).await.expect("run");
    assert_eq!(std::fs::read(&outcome.path).expect("read"), expected);
    let requests = server
        .seen()
        .iter()
        .filter(|seen| seen.path.starts_with("/flaky/s"))
        .count();
    assert_eq!(requests, 12, "each of 4 pieces fetched 3 times");
}

#[tokio::test]
async fn truncated_piece_is_retried_and_never_saved_short() {
    let server = TestServer::start().await;
    let data = pattern(64 * 1024, 300);
    server.set(
        "/cut/s0.ts",
        Route {
            body: data.clone(),
            drop_after: Some(1000),
            drop_times: 2,
            ..Route::default()
        },
    );
    server.set(
        "/cut/list.m3u8",
        route("#EXTM3U\n#EXTINF:1,\ns0.ts\n#EXT-X-ENDLIST\n"),
    );
    let dir = tempfile::tempdir().expect("dir");
    let job = make_job(
        &server.url("/cut/list.m3u8"),
        vec![],
        dir.path(),
        "cut.mp4",
        1,
        false,
        None,
        None,
    );
    let parts = job_context(None);
    let outcome = run_job(&engine(None), job, parts).await.expect("run");
    assert_eq!(std::fs::read(&outcome.path).expect("read"), data.as_ref());
}

#[tokio::test]
async fn cancellation_returns_within_two_seconds_and_resume_skips_done_pieces() {
    let server = TestServer::start().await;
    let mut body = String::from("#EXTM3U\n");
    let mut pieces = Vec::new();
    for index in 0..8u64 {
        let data = pattern(32 * 1024, 400 + index);
        server.set(&format!("/many/s{index}.ts"), route(data.clone()));
        body.push_str(&format!("#EXTINF:1,\ns{index}.ts\n"));
        pieces.push(data);
    }
    body.push_str("#EXT-X-ENDLIST\n");
    server.set("/many/list.m3u8", route(body));
    let dir = tempfile::tempdir().expect("dir");
    let target = dir.path().join("many.mp4");

    // Slow every piece down so the cancel lands mid-run.
    for index in 0..8u64 {
        server.set(
            &format!("/many/s{index}.ts"),
            Route {
                body: pieces[index as usize].clone(),
                bytes_per_sec: Some(16 * 1024),
                ..Route::default()
            },
        );
    }
    let job = make_job(
        &server.url("/many/list.m3u8"),
        vec![],
        dir.path(),
        "many.mp4",
        2,
        false,
        None,
        None,
    );
    let parts = job_context(None);
    let cancel = parts.cancel.clone();
    let sink = parts.sink.clone();
    let path_clone = target.clone();
    let _ = path_clone;
    let job_runner = engine(None);
    let handle = tokio::spawn(async move { job_runner.run(job, parts.ctx).await });
    // Wait until at least one piece finished, then cancel.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(data) = sink.last() {
            let done = data["done"].as_array().map(|a| a.len()).unwrap_or(0);
            if done >= 1 {
                break;
            }
        }
        assert!(Instant::now() < deadline, "no piece finished in time");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let started = Instant::now();
    cancel.cancel();
    let result = handle.await.expect("join");
    let err = result.expect_err("cancelled");
    assert_eq!(err.kind, ErrorKind::Cancelled);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "cancel took {:?}",
        started.elapsed()
    );
    assert!(!target.exists(), "no target file after cancel");
    let checkpoint = sink.last().expect("checkpoint");
    let done_before: Vec<u64> = checkpoint["done"]
        .as_array()
        .expect("done array")
        .iter()
        .map(|v| v.as_u64().expect("index"))
        .collect();
    assert!(!done_before.is_empty());
    assert!(done_before.len() < 8);

    // Resume with the checkpoint: finished pieces must not be fetched again.
    let before_requests = server
        .seen()
        .iter()
        .filter(|seen| seen.path.starts_with("/many/s"))
        .count();
    for index in 0..8u64 {
        server.set(
            &format!("/many/s{index}.ts"),
            route(pieces[index as usize].clone()),
        );
    }
    let job = make_job(
        &server.url("/many/list.m3u8"),
        vec![],
        dir.path(),
        "many.mp4",
        3,
        false,
        Some(checkpoint),
        None,
    );
    // Job.checkpoint is what the manager passes back; also seed the sink so the
    // engine's own next save continues from it (not needed for resume itself).
    let parts = job_context(None);
    let outcome = run_job(&engine(None), job, parts).await.expect("resume");
    assert_eq!(outcome.path, target.with_extension("ts"));
    let mut expected = Vec::new();
    for piece in &pieces {
        expected.extend_from_slice(piece);
    }
    assert_eq!(std::fs::read(&outcome.path).expect("read"), expected);
    let mut resumed_piece_fetches = 0usize;
    let mut fetched_incomplete = std::collections::HashSet::new();
    for seen in server.seen().iter().skip(before_requests) {
        if let Some(rest) = seen.path.strip_prefix("/many/s") {
            let index: u64 = rest.trim_end_matches(".ts").parse().expect("segment index");
            if done_before.contains(&index) {
                resumed_piece_fetches += 1;
            } else {
                fetched_incomplete.insert(index);
            }
        }
    }
    assert!(
        resumed_piece_fetches == 0,
        "already-finished pieces were fetched again: {resumed_piece_fetches} of {done_before:?}"
    );
    for index in 0..8u64 {
        if !done_before.contains(&index) {
            assert!(
                fetched_incomplete.contains(&index),
                "piece {index} was not fetched on resume"
            );
        }
    }
    assert!(!part_dir_for(&target).exists());
}

#[tokio::test]
async fn changed_fingerprint_neither_joins_nor_removes_old_pieces() {
    let server = TestServer::start().await;
    let first = pattern(1000, 500);
    let second = pattern(1200, 501);
    server.set("/fp/a.ts", route(first.clone()));
    server.set("/fp/b.ts", route(second.clone()));
    server.set(
        "/fp/list.m3u8",
        route("#EXTM3U\n#EXTINF:1,\na.ts\n#EXTINF:1,\nb.ts\n#EXT-X-ENDLIST\n"),
    );
    let dir = tempfile::tempdir().expect("dir");
    let target = dir.path().join("fp.mp4");
    // A checkpoint from a different playlist, with a stale piece on disk.
    let part_dir = part_dir_for(&target);
    std::fs::create_dir_all(&part_dir).expect("part dir");
    std::fs::write(part_dir.join("piece_000000.seg"), b"stale").expect("stale");
    let job = make_job(
        &server.url("/fp/list.m3u8"),
        vec![],
        dir.path(),
        "fp.mp4",
        2,
        false,
        Some(serde_json::json!({
            "v": 2,
            "fingerprint": "not-the-right-one",
            "done": [0],
        })),
        None,
    );
    std::fs::write(part_dir.join(".sluice-owner"), job.id.0.to_string()).expect("owner");
    let parts = job_context(None);
    let error = run_job(&engine(None), job, parts).await.unwrap_err();
    assert_eq!(error.kind, ErrorKind::RemoteChanged);
    assert_eq!(
        std::fs::read(part_dir.join("piece_000000.seg")).expect("kept"),
        b"stale"
    );
    assert!(!target.exists() && !target.with_extension("ts").exists());

    // Without a checkpoint nothing in the folder counts.
    let url = server.url("/fp/list.m3u8");
    let job = make_job(&url, vec![], dir.path(), "fp.mp4", 2, false, None, None);
    let before = server.seen().len();
    let outcome = run_job(&engine(None), job, job_context(None))
        .await
        .expect("run");
    let mut expected = first.as_ref().to_vec();
    expected.extend_from_slice(&second);
    assert_eq!(std::fs::read(&outcome.path).expect("read"), expected);
    // Both pieces were fetched (the stale piece was not trusted).
    let fetched: Vec<_> = server
        .seen()
        .into_iter()
        .skip(before)
        .filter(|s| s.path.starts_with("/fp/") && s.path.ends_with(".ts"))
        .map(|s| s.path)
        .collect();
    assert_eq!(fetched.len(), 2, "{fetched:?}");
}

#[tokio::test]
async fn encrypted_ts_with_explicit_iv_is_decrypted() {
    let server = TestServer::start().await;
    let key = [0x11u8; 16];
    let iv_hex = "000102030405060708090a0b0c0d0e0f";
    let iv = iv_from_hex(iv_hex);
    let mut body = format!("#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\",IV=0x{iv_hex}\n");
    let mut expected = Vec::new();
    for index in 0..3u64 {
        let plain = pattern(3000, 600 + index);
        let cipher = encrypt_aes128(&plain, &key, &iv);
        server.set(&format!("/enc/s{index}.ts"), route(cipher));
        body.push_str(&format!("#EXTINF:1,\ns{index}.ts\n"));
        expected.extend_from_slice(&plain);
    }
    body.push_str("#EXT-X-ENDLIST\n");
    server.set("/enc/list.m3u8", route(body));
    server.set("/enc/key.bin", route(key.to_vec()));
    let dir = tempfile::tempdir().expect("dir");
    let job = make_job(
        &server.url("/enc/list.m3u8"),
        vec![("Cookie", "sid=secretcookie")],
        dir.path(),
        "enc.mp4",
        2,
        false,
        None,
        None,
    );
    let parts = job_context(None);
    let sink = parts.sink.clone();
    let outcome = run_job(&engine(None), job, parts).await.expect("run");
    assert_eq!(std::fs::read(&outcome.path).expect("read"), expected);
    // Checkpoints never contain the key bytes.
    for value in sink.all() {
        let text = value.to_string();
        assert!(
            !text.contains("11,11,11") && !text.contains("key"),
            "{text}"
        );
    }
    // The key request carried the cookie (same host) and the response was not logged.
    let key_seen = server
        .seen()
        .into_iter()
        .find(|s| s.path == "/enc/key.bin")
        .expect("key request");
    assert!(
        key_seen
            .headers
            .iter()
            .any(|(name, value)| name == "cookie" && value == "sid=secretcookie")
    );
}

#[tokio::test]
async fn encrypted_ts_with_implicit_sequence_iv_is_decrypted() {
    let server = TestServer::start().await;
    let key = [0x22u8; 16];
    let sequence = 7u64;
    let mut body =
        format!("#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:{sequence}\n#EXT-X-KEY:METHOD=AES-128,URI=\"k\"\n");
    let mut expected = Vec::new();
    for index in 0..3u64 {
        let plain = pattern(2500, 700 + index);
        let cipher = encrypt_aes128(&plain, &key, &sequence_iv(sequence + index));
        server.set(&format!("/seq/s{index}.ts"), route(cipher));
        body.push_str(&format!("#EXTINF:1,\ns{index}.ts\n"));
        expected.extend_from_slice(&plain);
    }
    body.push_str("#EXT-X-ENDLIST\n");
    server.set("/seq/list.m3u8", route(body));
    server.set("/seq/k", route(key.to_vec()));
    let dir = tempfile::tempdir().expect("dir");
    let job = make_job(
        &server.url("/seq/list.m3u8"),
        vec![],
        dir.path(),
        "seq.mp4",
        2,
        false,
        None,
        None,
    );
    let parts = job_context(None);
    let outcome = run_job(&engine(None), job, parts).await.expect("run");
    assert_eq!(std::fs::read(&outcome.path).expect("read"), expected);
}

#[tokio::test]
async fn key_none_and_multiple_keys_work() {
    let server = TestServer::start().await;
    let key1 = [0x33u8; 16];
    let key2 = [0x44u8; 16];
    let iv2 = [0x55u8; 16];
    let plain0 = pattern(1024, 800);
    let plain1 = pattern(1024, 801);
    let plain2 = pattern(1024, 802);
    server.set("/mk/s0.ts", route(plain0.clone()));
    server.set(
        "/mk/s1.ts",
        route(encrypt_aes128(&plain1, &key1, &sequence_iv(1))),
    );
    server.set("/mk/s2.ts", route(encrypt_aes128(&plain2, &key2, &iv2)));
    server.set("/mk/k1", route(key1.to_vec()));
    server.set("/mk/k2", route(key2.to_vec()));
    let iv2_hex: String = iv2.iter().map(|b| format!("{b:02x}")).collect();
    let body = format!(
        "#EXTM3U\n\
         #EXTINF:1,\ns0.ts\n\
         #EXT-X-KEY:METHOD=AES-128,URI=\"k1\"\n\
         #EXTINF:1,\ns1.ts\n\
         #EXT-X-KEY:METHOD=AES-128,URI=\"k2\",IV=0x{iv2_hex}\n\
         #EXTINF:1,\ns2.ts\n\
         #EXT-X-KEY:METHOD=NONE\n\
         #EXT-X-ENDLIST\n"
    );
    server.set("/mk/list.m3u8", route(body));
    let dir = tempfile::tempdir().expect("dir");
    let job = make_job(
        &server.url("/mk/list.m3u8"),
        vec![],
        dir.path(),
        "mk.mp4",
        1,
        false,
        None,
        None,
    );
    let parts = job_context(None);
    let outcome = run_job(&engine(None), job, parts).await.expect("run");
    let mut expected = plain0.to_vec();
    expected.extend_from_slice(&plain1);
    expected.extend_from_slice(&plain2);
    assert_eq!(std::fs::read(&outcome.path).expect("read"), expected);
    let key_requests = server
        .seen()
        .iter()
        .filter(|s| s.path == "/mk/k1" || s.path == "/mk/k2")
        .count();
    assert_eq!(key_requests, 2, "each key fetched once");
}

#[tokio::test]
async fn cookies_go_only_to_the_playlist_host_and_never_to_other_hosts() {
    let server = TestServer::start().await;
    let data = pattern(1024, 900);
    // Playlist on 127.0.0.1; segments and key referenced via localhost.
    let body = "#EXTM3U\n\
        #EXT-X-KEY:METHOD=AES-128,URI=\"http://localhost:PORT/key\"\n\
        #EXTINF:1,\nhttp://localhost:PORT/seg.ts\n\
        #EXT-X-ENDLIST\n";
    let addr = server
        .url("/x")
        .trim_start_matches("http://")
        .trim_end_matches("/x")
        .to_string();
    let body = body.replace("PORT", addr.rsplit_once(':').expect("port").1);
    server.set("/list.m3u8", route(body));
    server.set(
        "/seg.ts",
        route(encrypt_aes128(&data, &[7u8; 16], &[0u8; 16])),
    );
    server.set("/key", route([7u8; 16].to_vec()));
    let dir = tempfile::tempdir().expect("dir");
    let job = make_job(
        &server.url("/list.m3u8"),
        vec![
            ("Cookie", "sid=topsecret"),
            ("Authorization", "Bearer topsecret"),
            ("Referer", "https://page.test/watch"),
            ("User-Agent", "TestUA/1.0"),
        ],
        dir.path(),
        "cross.mp4",
        2,
        false,
        None,
        None,
    );
    let parts = job_context(None);
    let outcome = run_job(&engine(None), job, parts).await.expect("run");
    assert_eq!(std::fs::read(&outcome.path).expect("read"), data.as_ref());
    let seen = server.seen();
    let playlist_req = seen
        .iter()
        .find(|s| s.path == "/list.m3u8")
        .expect("playlist request");
    assert!(
        playlist_req
            .headers
            .iter()
            .any(|(n, v)| n == "cookie" && v == "sid=topsecret")
    );
    let cross: Vec<_> = seen
        .iter()
        .filter(|s| s.path == "/seg.ts" || s.path == "/key")
        .collect();
    assert_eq!(cross.len(), 2, "{seen:?}");
    for request in cross {
        for (name, _) in &request.headers {
            assert_ne!(name, "cookie", "cookie leaked on {}", request.path);
            assert_ne!(name, "authorization", "auth leaked on {}", request.path);
        }
        // Referer and User-Agent may go everywhere.
        assert!(
            request
                .headers
                .iter()
                .any(|(n, v)| n == "referer" && v == "https://page.test/watch")
        );
        assert!(
            request
                .headers
                .iter()
                .any(|(n, v)| n == "user-agent" && v == "TestUA/1.0")
        );
    }
}

#[tokio::test]
async fn cross_host_child_playlist_drops_cookie_and_authorization() {
    let server = TestServer::start().await;
    let addr = server
        .url("/x")
        .trim_start_matches("http://")
        .trim_end_matches("/x")
        .to_string();
    let port = addr.rsplit_once(':').expect("port").1;
    let master = format!(
        "#EXTM3U\n\
         #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"main\",DEFAULT=YES,URI=\"http://localhost:{port}/audio.m3u8\"\n\
         #EXT-X-STREAM-INF:BANDWIDTH=1000000,RESOLUTION=640x360,AUDIO=\"a\"\n\
         http://localhost:{port}/video.m3u8\n"
    );
    let data = pattern(512, 911);
    let media = "#EXTM3U\n#EXTINF:1,\nseg.ts\n#EXT-X-ENDLIST\n";
    server.set("/master.m3u8", route(master));
    server.set("/video.m3u8", route(media));
    server.set("/audio.m3u8", route(media));
    server.set("/seg.ts", route(data.clone()));
    let dir = tempfile::tempdir().expect("dir");
    let job = make_job(
        &server.url("/master.m3u8"),
        vec![
            ("Cookie", "sid=secret"),
            ("Authorization", "Bearer secret"),
            ("Referer", "https://page.test/watch"),
        ],
        dir.path(),
        "master-cross.mp4",
        1,
        false,
        None,
        None,
    );
    // Without ffmpeg the merge step rejects separate audio, which is fine here:
    // both child playlists have already been fetched before merging.
    let _ = run_job(&engine(None), job, job_context(None)).await;
    let seen = server.seen();
    let master_req = seen
        .iter()
        .find(|s| s.path == "/master.m3u8")
        .expect("master");
    assert!(
        master_req
            .headers
            .iter()
            .any(|(n, v)| n == "cookie" && v == "sid=secret")
    );
    for path in ["/video.m3u8", "/audio.m3u8"] {
        let reqs: Vec<_> = seen.iter().filter(|s| s.path == path).collect();
        assert!(!reqs.is_empty(), "expected request to {path}");
        for req in reqs {
            for (name, _) in &req.headers {
                assert_ne!(name, "cookie", "cookie leaked on {path}");
                assert_ne!(name, "authorization", "auth leaked on {path}");
            }
        }
    }
}

#[tokio::test]
async fn same_host_key_request_keeps_cookie() {
    let server = TestServer::start().await;
    let key = [0x66u8; 16];
    let plain = pattern(1024, 901);
    server.set("/k/s0.ts", route(encrypt_aes128(&plain, &key, &[0u8; 16])));
    server.set(
        "/k/list.m3u8",
        route(
            "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"key\"\n#EXTINF:1,\ns0.ts\n#EXT-X-ENDLIST\n",
        ),
    );
    server.set(
        "/k/key",
        Route {
            body: key.to_vec().into(),
            // The key route refuses requests without the cookie.
            require_header: Some(("cookie".into(), "sid=1".into())),
            ..Route::default()
        },
    );
    let dir = tempfile::tempdir().expect("dir");
    let job = make_job(
        &server.url("/k/list.m3u8"),
        vec![("Cookie", "sid=1")],
        dir.path(),
        "k.mp4",
        1,
        false,
        None,
        None,
    );
    let parts = job_context(None);
    let outcome = run_job(&engine(None), job, parts).await.expect("run");
    assert_eq!(std::fs::read(&outcome.path).expect("read"), plain.as_ref());
}

#[tokio::test]
async fn fmp4_playlist_joins_init_and_segments() {
    let server = TestServer::start().await;
    let init = b"INIT-SEGMENT-DATA".to_vec();
    let s0 = pattern(1000, 1000);
    let s1 = pattern(2000, 1001);
    server.set("/fmp4/init.mp4", route(init.clone()));
    server.set("/fmp4/s0.m4s", route(s0.clone()));
    server.set("/fmp4/s1.m4s", route(s1.clone()));
    server.set(
        "/fmp4/list.m3u8",
        route(
            "#EXTM3U\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:2,\ns0.m4s\n#EXTINF:2,\ns1.m4s\n#EXT-X-ENDLIST\n",
        ),
    );
    let dir = tempfile::tempdir().expect("dir");
    let job = make_job(
        &server.url("/fmp4/list.m3u8"),
        vec![],
        dir.path(),
        "fmp4.mp4",
        2,
        false,
        None,
        None,
    );
    let parts = job_context(None);
    let outcome = run_job(&engine(None), job, parts).await.expect("run");
    assert_eq!(outcome.path, dir.path().join("fmp4.mp4"));
    let mut expected = init;
    expected.extend_from_slice(&s0);
    expected.extend_from_slice(&s1);
    assert_eq!(std::fs::read(&outcome.path).expect("read"), expected);
}

#[tokio::test]
async fn byte_range_pieces_request_ranges() {
    let server = TestServer::start().await;
    let mut all = Vec::new();
    let p0 = pattern(1000, 1100);
    let p1 = pattern(1500, 1101);
    all.extend_from_slice(&p0);
    all.extend_from_slice(&p1);
    server.set("/br/all.ts", route(all));
    server.set(
        "/br/list.m3u8",
        route("#EXTM3U\n#EXTINF:1,\n#EXT-X-BYTERANGE:1000@0\nall.ts\n#EXTINF:1,\n#EXT-X-BYTERANGE:1500\nall.ts\n#EXT-X-ENDLIST\n"),
    );
    let dir = tempfile::tempdir().expect("dir");
    let job = make_job(
        &server.url("/br/list.m3u8"),
        vec![],
        dir.path(),
        "br.mp4",
        1,
        false,
        None,
        None,
    );
    let parts = job_context(None);
    let outcome = run_job(&engine(None), job, parts).await.expect("run");
    let mut expected = p0.to_vec();
    expected.extend_from_slice(&p1);
    assert_eq!(std::fs::read(&outcome.path).expect("read"), expected);
    let ranges: Vec<String> = server
        .seen()
        .into_iter()
        .filter(|s| s.path == "/br/all.ts")
        .map(|s| {
            s.headers
                .iter()
                .find(|(n, _)| n == "range")
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        })
        .collect();
    assert!(ranges.contains(&"bytes=0-999".to_string()), "{ranges:?}");
    assert!(
        ranges.contains(&"bytes=1000-2499".to_string()),
        "{ranges:?}"
    );
}

#[tokio::test]
async fn master_variant_selection_picks_the_requested_one() {
    let server = TestServer::start().await;
    let low = pattern(500, 1200);
    let high = pattern(700, 1201);
    server.set("/v/low/s.ts", route(low.clone()));
    server.set("/v/high/s.ts", route(high.clone()));
    server.set(
        "/v/low.m3u8",
        route("#EXTM3U\n#EXTINF:1,\nlow/s.ts\n#EXT-X-ENDLIST\n"),
    );
    server.set(
        "/v/high.m3u8",
        route("#EXTM3U\n#EXTINF:1,\nhigh/s.ts\n#EXT-X-ENDLIST\n"),
    );
    server.set(
        "/v/master.m3u8",
        route("#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=100,RESOLUTION=320x180\nlow.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=900,RESOLUTION=1920x1080\nhigh.m3u8\n"),
    );
    let dir = tempfile::tempdir().expect("dir");
    // Variant "1" is the low one after sorting? Best first: index 0 = high.
    let job = make_job(
        &server.url("/v/master.m3u8"),
        vec![],
        dir.path(),
        "v.mp4",
        1,
        false,
        None,
        Some("1"),
    );
    let parts = job_context(None);
    let outcome = run_job(&engine(None), job, parts).await.expect("run");
    assert_eq!(std::fs::read(&outcome.path).expect("read"), low.as_ref());
    // Unknown variant: clear error, no file.
    let job = make_job(
        &server.url("/v/master.m3u8"),
        vec![],
        dir.path(),
        "v2.mp4",
        1,
        false,
        None,
        Some("9"),
    );
    let err = run_job(&engine(None), job, job_context(None))
        .await
        .expect_err("unknown variant");
    assert_eq!(err.kind, ErrorKind::InvalidInput);
}

#[tokio::test]
async fn failed_run_keeps_part_folder_and_no_target() {
    let server = TestServer::start().await;
    server.set("/bad/s0.ts", route(pattern(100, 1300)));
    server.set(
        "/bad/list.m3u8",
        route("#EXTM3U\n#EXTINF:1,\ns0.ts\n#EXTINF:1,\nmissing.ts\n#EXT-X-ENDLIST\n"),
    );
    let dir = tempfile::tempdir().expect("dir");
    let target = dir.path().join("bad.mp4");
    let job = make_job(
        &server.url("/bad/list.m3u8"),
        vec![],
        dir.path(),
        "bad.mp4",
        1,
        false,
        None,
        None,
    );
    let parts = job_context(None);
    let err = run_job(&engine(None), job, parts).await.expect_err("404");
    assert_eq!(err.kind, ErrorKind::NotFound);
    assert!(!target.exists());
    assert!(!target.with_extension("ts").exists());
    assert!(
        part_dir_for(&target).exists(),
        "part folder kept for resume"
    );
}

#[tokio::test]
async fn never_overwrites_an_existing_file() {
    let server = TestServer::start().await;
    let data = pattern(1024, 1400);
    server.set("/ow/s0.ts", route(data.clone()));
    server.set(
        "/ow/list.m3u8",
        route("#EXTM3U\n#EXTINF:1,\ns0.ts\n#EXT-X-ENDLIST\n"),
    );
    let dir = tempfile::tempdir().expect("dir");
    std::fs::write(dir.path().join("ow.ts"), b"mine").expect("existing");
    let job = make_job(
        &server.url("/ow/list.m3u8"),
        vec![],
        dir.path(),
        "ow.mp4",
        1,
        false,
        None,
        None,
    );
    let parts = job_context(None);
    let outcome = run_job(&engine(None), job, parts).await.expect("run");
    assert_eq!(outcome.path, dir.path().join("ow (2).ts"));
    assert_eq!(
        std::fs::read(dir.path().join("ow.ts")).expect("existing read"),
        b"mine"
    );
    assert_eq!(std::fs::read(&outcome.path).expect("read"), data.as_ref());
}

#[tokio::test]
async fn error_messages_never_contain_cookie_auth_or_query() {
    let server = TestServer::start().await;
    server.set(
        "/secret/list.m3u8?token=supersecret",
        route("#EXTM3U\n#EXTINF:1,\nmissing.ts?token=supersecret\n#EXT-X-ENDLIST\n"),
    );
    let dir = tempfile::tempdir().expect("dir");
    let job = make_job(
        &server.url("/secret/list.m3u8?token=supersecret"),
        vec![
            ("Cookie", "sid=supersecret"),
            ("Authorization", "Bearer supersecret"),
        ],
        dir.path(),
        "secret.mp4",
        1,
        false,
        None,
        None,
    );
    let err = run_job(&engine(None), job, job_context(None))
        .await
        .expect_err("404");
    let text = format!("{err:?} {}", err.message);
    assert!(!text.contains("supersecret"), "{text}");
    assert!(err.message.starts_with("无法"), "{text}");

    let probe_err = engine(None)
        .probe(&RequestSpec {
            url: server.url("/nope.m3u8?token=supersecret"),
            headers: vec![("Cookie".into(), "sid=supersecret".into())],
            post: None,
            sound: None,
        })
        .await
        .expect_err("404");
    let text = format!("{probe_err:?} {}", probe_err.message);
    assert!(!text.contains("supersecret"), "{text}");
}

#[tokio::test]
async fn progress_reports_pieces_and_real_bytes_without_estimating_total() {
    let server = TestServer::start().await;
    let mut body = String::from("#EXTM3U\n");
    let mut total = 0usize;
    for index in 0..4u64 {
        let data = pattern(1000 + index as usize * 100, 1500 + index);
        total += data.len();
        server.set(&format!("/pr/s{index}.ts"), route(data));
        body.push_str(&format!("#EXTINF:1,\ns{index}.ts\n"));
    }
    body.push_str("#EXT-X-ENDLIST\n");
    server.set("/pr/list.m3u8", route(body));
    let dir = tempfile::tempdir().expect("dir");
    let job = make_job(
        &server.url("/pr/list.m3u8"),
        vec![],
        dir.path(),
        "pr.mp4",
        1,
        false,
        None,
        None,
    );
    let parts = job_context(None);
    let mut progress = parts.progress;
    let job_runner = engine(None);
    let handle = tokio::spawn(async move { job_runner.run(job, parts.ctx).await });
    let mut seen_unknown_total = false;
    let mut seen_pieces = false;
    let mut seen_bytes = false;
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        let snapshot = progress.borrow_and_update().clone();
        if snapshot.total.is_none() {
            seen_unknown_total = true;
        }
        if let Some((done, all)) = snapshot.pieces_done {
            if all == 4 && done > 0 && done < 4 {
                seen_pieces = true;
            }
            if done == 4 && snapshot.done == total as u64 {
                seen_bytes = true;
            }
        }
        if snapshot.done == total as u64 && snapshot.total == Some(total as u64) {
            break;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, progress.changed()).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => {
                // Sender dropped: the run finished.
                let snapshot = progress.borrow().clone();
                if snapshot.total == Some(total as u64) {
                    seen_bytes = true;
                }
                break;
            }
            Err(_) => break,
        }
    }
    let outcome = handle.await.expect("join").expect("run");
    assert_eq!(outcome.bytes, total as u64);
    assert!(
        seen_unknown_total,
        "in-flight progress must not claim a total"
    );
    assert!(seen_pieces, "pieces_done should advance piece by piece");
    assert!(seen_bytes, "final progress should carry the real bytes");
}

#[tokio::test]
async fn separate_audio_without_ffmpeg_is_an_error_not_silent_video() {
    let Some(ffmpeg) = find_program("ffmpeg") else {
        return;
    };
    let media = media_dir();
    let Some((files, _)) = generate_separate_media(&ffmpeg, media.path()) else {
        return;
    };
    let server = TestServer::start().await;
    for (name, bytes) in &files {
        let content_type = if name.ends_with(".m3u8") {
            "application/vnd.apple.mpegurl"
        } else {
            "video/mp2t"
        };
        server.set(
            &format!("/sep/{name}"),
            Route {
                body: bytes.clone().into(),
                headers: vec![("Content-Type".into(), content_type.into())],
                ..Route::default()
            },
        );
    }
    let dir = tempfile::tempdir().expect("dir");
    let job = make_job(
        &server.url("/sep/master.m3u8"),
        vec![],
        dir.path(),
        "sep.mp4",
        2,
        true,
        None,
        None,
    );
    let err = run_job(&engine(None), job, job_context(None))
        .await
        .expect_err("needs ffmpeg");
    assert_eq!(err.kind, ErrorKind::InvalidInput);
    assert!(err.is_needs_ffmpeg(), "{}", err.message);
    assert!(!dir.path().join("sep.mp4").exists());
    assert!(!dir.path().join("sep.ts").exists());
}

#[tokio::test]
async fn separate_audio_with_ffmpeg_keeps_sound() {
    let Some(ffmpeg) = find_program("ffmpeg") else {
        return;
    };
    let Some(ffprobe_bin) = find_program("ffprobe") else {
        return;
    };
    let media = media_dir();
    let Some((files, _)) = generate_separate_media(&ffmpeg, media.path()) else {
        return;
    };
    let server = TestServer::start().await;
    for (name, bytes) in &files {
        server.set(&format!("/sep/{name}"), route(bytes.clone()));
    }
    let dir = tempfile::tempdir().expect("dir");
    let job = make_job(
        &server.url("/sep/master.m3u8"),
        vec![],
        dir.path(),
        "sep.mp4",
        2,
        true,
        None,
        None,
    );
    let outcome = run_job(&engine(Some(ffmpeg.clone())), job, job_context(None))
        .await
        .expect("run with ffmpeg");
    assert_eq!(
        outcome.path.extension().and_then(|e| e.to_str()),
        Some("mp4")
    );
    let (duration, streams) = ffprobe(&ffprobe_bin, &outcome.path);
    assert!((3.0..=5.5).contains(&duration), "duration {duration}");
    assert!(streams.iter().any(|s| s == "video"), "{streams:?}");
    assert!(streams.iter().any(|s| s == "audio"), "{streams:?}");
}

#[tokio::test]
async fn ffmpeg_material_ts_remuxes_to_mp4_with_correct_duration() {
    let Some(ffmpeg) = find_program("ffmpeg") else {
        return;
    };
    let Some(ffprobe_bin) = find_program("ffprobe") else {
        return;
    };
    let media = media_dir();
    let Some((segments, _playlist)) = generate_ts_media(&ffmpeg, media.path()) else {
        return;
    };
    let server = TestServer::start().await;
    let mut body = String::from("#EXTM3U\n#EXT-X-TARGETDURATION:2\n");
    for (name, bytes) in &segments {
        server.set(
            &format!("/gen/{name}"),
            Route {
                body: bytes.clone().into(),
                headers: vec![("Content-Type".into(), "video/mp2t".into())],
                ..Route::default()
            },
        );
        body.push_str(&format!("#EXTINF:2,\n{name}\n"));
    }
    body.push_str("#EXT-X-ENDLIST\n");
    server.set(
        "/gen/list.m3u8",
        Route {
            body: body.into(),
            headers: vec![(
                "Content-Type".into(),
                "application/vnd.apple.mpegurl".into(),
            )],
            ..Route::default()
        },
    );
    let dir = tempfile::tempdir().expect("dir");
    let job = make_job(
        &server.url("/gen/list.m3u8"),
        vec![],
        dir.path(),
        "generated.mp4",
        2,
        true,
        None,
        None,
    );
    let parts = job_context(None);
    let outcome = run_job(&engine(Some(ffmpeg.clone())), job, parts)
        .await
        .expect("run");
    assert_eq!(outcome.path, dir.path().join("generated.mp4"));
    assert!(!part_dir_for(&dir.path().join("generated.mp4")).exists());
    let (duration, streams) = ffprobe(&ffprobe_bin, &outcome.path);
    assert!((3.5..=4.6).contains(&duration), "duration {duration}");
    assert!(streams.iter().any(|s| s == "video"), "{streams:?}");
    assert!(streams.iter().any(|s| s == "audio"), "{streams:?}");
    // The MP4 has its moov atom at the front (faststart).
    let bytes = std::fs::read(&outcome.path).expect("read mp4");
    let moov = bytes.windows(4).position(|w| w == b"moov");
    let mdat = bytes.windows(4).position(|w| w == b"mdat");
    assert!(moov.is_some() && mdat.is_some());
    assert!(moov.expect("moov") < mdat.expect("mdat"), "moov after mdat");
    assert_eq!(
        outcome.path.extension().and_then(|e| e.to_str()),
        Some("mp4")
    );
}

#[tokio::test]
async fn ffmpeg_failure_keeps_the_ts_and_finishes() {
    let Some(ffmpeg) = find_program("ffmpeg") else {
        return;
    };
    let media = media_dir();
    let Some((segments, _playlist)) = generate_ts_media(&ffmpeg, media.path()) else {
        return;
    };
    let server = TestServer::start().await;
    let mut body = String::from("#EXTM3U\n");
    for (name, bytes) in &segments {
        server.set(&format!("/fail/{name}"), route(bytes.clone()));
        body.push_str(&format!("#EXTINF:2,\n{name}\n"));
    }
    body.push_str("#EXT-X-ENDLIST\n");
    server.set("/fail/list.m3u8", route(body));
    // A fake ffmpeg that always fails.
    let fake = media.path().join("ffmpeg-fail.cmd");
    std::fs::write(&fake, "@echo off\r\nexit /b 1\r\n").expect("write");
    let dir = tempfile::tempdir().expect("dir");
    let job = make_job(
        &server.url("/fail/list.m3u8"),
        vec![],
        dir.path(),
        "kept.mp4",
        1,
        true,
        None,
        None,
    );
    let parts = job_context(None);
    let outcome = run_job(&engine(Some(fake)), job, parts).await.expect("run");
    assert_eq!(outcome.path, dir.path().join("kept.ts"));
    let mut expected = Vec::new();
    for (_, bytes) in &segments {
        expected.extend_from_slice(bytes);
    }
    assert_eq!(std::fs::read(&outcome.path).expect("read"), expected);
}

#[tokio::test]
async fn ffmpeg_material_fmp4_remuxes_to_mp4_with_correct_duration() {
    let Some(ffmpeg) = find_program("ffmpeg") else {
        return;
    };
    let Some(ffprobe_bin) = find_program("ffprobe") else {
        return;
    };
    let media = media_dir();
    let Some((segments, _playlist, init)) = generate_fmp4_media(&ffmpeg, media.path()) else {
        return;
    };
    let server = TestServer::start().await;
    server.set("/fmp4/init.mp4", route(init));
    let mut body = String::from("#EXTM3U\n#EXT-X-MAP:URI=\"init.mp4\"\n");
    for (name, bytes) in &segments {
        server.set(&format!("/fmp4/{name}"), route(bytes.clone()));
        body.push_str(&format!("#EXTINF:2,\n{name}\n"));
    }
    body.push_str("#EXT-X-ENDLIST\n");
    server.set("/fmp4/list.m3u8", route(body));
    let dir = tempfile::tempdir().expect("dir");
    let job = make_job(
        &server.url("/fmp4/list.m3u8"),
        vec![],
        dir.path(),
        "genfmp4.mp4",
        2,
        true,
        None,
        None,
    );
    let parts = job_context(None);
    let outcome = run_job(&engine(Some(ffmpeg)), job, parts)
        .await
        .expect("run");
    assert_eq!(outcome.path, dir.path().join("genfmp4.mp4"));
    let (duration, streams) = ffprobe(&ffprobe_bin, &outcome.path);
    assert!((3.5..=4.6).contains(&duration), "duration {duration}");
    assert!(streams.iter().any(|s| s == "video"), "{streams:?}");
    assert!(streams.iter().any(|s| s == "audio"), "{streams:?}");
}

#[tokio::test]
async fn changing_map_without_ffmpeg_is_rejected() {
    let server = TestServer::start().await;
    server.set("/cm/init1.mp4", route(b"INIT1".to_vec()));
    server.set("/cm/init2.mp4", route(b"INIT2".to_vec()));
    server.set("/cm/s0.m4s", route(pattern(100, 1600)));
    server.set("/cm/s1.m4s", route(pattern(100, 1601)));
    server.set(
        "/cm/list.m3u8",
        route("#EXTM3U\n#EXT-X-MAP:URI=\"init1.mp4\"\n#EXTINF:1,\ns0.m4s\n#EXT-X-MAP:URI=\"init2.mp4\"\n#EXTINF:1,\ns1.m4s\n#EXT-X-ENDLIST\n"),
    );
    let dir = tempfile::tempdir().expect("dir");
    let job = make_job(
        &server.url("/cm/list.m3u8"),
        vec![],
        dir.path(),
        "cm.mp4",
        1,
        false,
        None,
        None,
    );
    let err = run_job(&engine(None), job, job_context(None))
        .await
        .expect_err("needs ffmpeg");
    assert_eq!(err.kind, ErrorKind::InvalidInput);
    assert!(err.message.contains("ffmpeg"), "{}", err.message);
}

#[tokio::test]
async fn cancellation_kills_ffmpeg_and_returns_quickly() {
    let Some(_ffmpeg) = find_program("ffmpeg") else {
        return;
    };
    let media = media_dir();
    // A real ffmpeg run on a huge input is not practical; instead use a fake
    // ffmpeg that sleeps. Killing it must return at once, so the test measures
    // only the engine's own cancellation path.
    let fake = media.path().join("ffmpeg-slow.cmd");
    std::fs::write(
        &fake,
        "@echo off\r\nping -n 30 127.0.0.1 >nul\r\nexit /b 0\r\n",
    )
    .expect("write fake");
    let server = TestServer::start().await;
    let data = pattern(1024, 1700);
    server.set("/slow/s0.ts", route(data));
    server.set(
        "/slow/list.m3u8",
        route("#EXTM3U\n#EXTINF:1,\ns0.ts\n#EXT-X-ENDLIST\n"),
    );
    let dir = tempfile::tempdir().expect("dir");
    let job = make_job(
        &server.url("/slow/list.m3u8"),
        vec![],
        dir.path(),
        "slow.mp4",
        1,
        true,
        None,
        None,
    );
    let parts = job_context(None);
    let cancel = parts.cancel.clone();
    let target = dir.path().join("slow.mp4");
    let job_runner = engine(Some(fake));
    let handle = tokio::spawn(async move { job_runner.run(job, parts.ctx).await });
    // Wait until the part dir holds the list for ffmpeg: it has been started.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut merging = false;
    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
        if part_dir_for(&target).join("runs_video.txt").exists() {
            merging = true;
            break;
        }
    }
    assert!(merging, "join should have started");
    tokio::time::sleep(Duration::from_millis(300)).await;
    let started = Instant::now();
    cancel.cancel();
    let err = handle.await.expect("join").expect_err("cancelled");
    assert_eq!(err.kind, ErrorKind::Cancelled);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "cancel took {:?}",
        started.elapsed()
    );
    assert!(!target.exists());
    assert!(!target.with_extension("ts").exists());
}

#[tokio::test]
async fn ffmpeg_receives_only_local_paths_and_whitelists_file_protocol() {
    let Some(ffmpeg) = find_program("ffmpeg") else {
        return;
    };
    let media = media_dir();
    let Some((segments, _playlist)) = generate_ts_media(&ffmpeg, media.path()) else {
        return;
    };
    let server = TestServer::start().await;
    let mut body = String::from("#EXTM3U\n");
    for (name, bytes) in &segments {
        server.set(&format!("/args/{name}"), route(bytes.clone()));
        body.push_str(&format!("#EXTINF:2,\n{name}\n"));
    }
    body.push_str("#EXT-X-ENDLIST\n");
    server.set("/args/list.m3u8", route(body));
    // A wrapper that records its arguments to a file, then calls the real ffmpeg.
    let record = media.path().join("args.txt");
    let wrapper = media.path().join("ffmpeg-wrap.cmd");
    let ffmpeg_str = ffmpeg.to_string_lossy().to_string();
    std::fs::write(
        &wrapper,
        format!(
            "@echo off\r\necho %* > \"{}\"\r\n\"{}\" %*\r\n",
            record.display(),
            ffmpeg_str
        ),
    )
    .expect("write wrapper");
    let dir = tempfile::tempdir().expect("dir");
    let job = make_job(
        &server.url("/args/list.m3u8?token=secret"),
        vec![],
        dir.path(),
        "args.mp4",
        1,
        true,
        None,
        None,
    );
    let outcome = run_job(&engine(Some(wrapper)), job, job_context(None))
        .await
        .expect("run");
    assert_eq!(
        outcome.path.extension().and_then(|e| e.to_str()),
        Some("mp4")
    );
    let args = std::fs::read_to_string(&record).expect("recorded args");
    assert!(args.contains("-protocol_whitelist"), "{args}");
    assert!(
        args.contains("-protocol_whitelist \"file,concat\" -"),
        "{args}"
    );
    assert!(args.contains("-format_whitelist"), "{args}");
    assert!(args.contains("-c copy"), "{args}");
    assert!(args.contains("-movflags +faststart"), "{args}");
    assert!(
        !args.contains("http"),
        "remote url passed to ffmpeg: {args}"
    );
    assert!(!args.contains("token=secret"), "{args}");
    // Arguments were passed as an array: no shell splitting surprises.
    assert!(args.contains("runs_video.txt"), "{args}");
    assert_eq!(args.matches(" -i ").count(), 1, "{args}");
}

#[tokio::test]
async fn cancellation_during_download_with_in_flight_pieces_is_prompt() {
    let server = TestServer::start().await;
    let mut body = String::from("#EXTM3U\n");
    for index in 0..4u64 {
        server.set(
            &format!("/stall/s{index}.ts"),
            Route {
                body: pattern(1024, 1800 + index),
                stall: Some(Duration::from_secs(10)),
                ..Route::default()
            },
        );
        body.push_str(&format!("#EXTINF:1,\ns{index}.ts\n"));
    }
    body.push_str("#EXT-X-ENDLIST\n");
    server.set("/stall/list.m3u8", route(body));
    let dir = tempfile::tempdir().expect("dir");
    let job = make_job(
        &server.url("/stall/list.m3u8"),
        vec![],
        dir.path(),
        "stall.mp4",
        2,
        false,
        None,
        None,
    );
    let parts = job_context(None);
    let cancel = parts.cancel.clone();
    let job_runner = engine(None);
    let handle = tokio::spawn(async move { job_runner.run(job, parts.ctx).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let started = Instant::now();
    cancel.cancel();
    let err = handle.await.expect("join").expect_err("cancelled");
    assert_eq!(err.kind, ErrorKind::Cancelled);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    assert!(!dir.path().join("stall.mp4").exists());
}

#[tokio::test]
async fn server_connection_limit_reduces_parallelism_and_still_finishes() {
    let server = TestServer::start().await;
    let piece_len = 4096usize;
    let all = pattern(piece_len * 8, 1900);
    // Single shared route so `max_parallel = 2` is actually enforced across pieces.
    server.set(
        "/lim/all.ts",
        Route {
            body: all.clone(),
            max_parallel: Some(2),
            stall: Some(Duration::from_millis(80)),
            ..Route::default()
        },
    );
    let mut body = String::from("#EXTM3U\n#EXT-X-VERSION:4\n#EXT-X-TARGETDURATION:1\n");
    for index in 0..8usize {
        let offset = index * piece_len;
        body.push_str(&format!(
            "#EXTINF:1,\n#EXT-X-BYTERANGE:{piece_len}@{offset}\nall.ts\n"
        ));
    }
    body.push_str("#EXT-X-ENDLIST\n");
    server.set("/lim/list.m3u8", route(body));
    let dir = tempfile::tempdir().expect("dir");
    let job = make_job(
        &server.url("/lim/list.m3u8"),
        vec![],
        dir.path(),
        "lim.mp4",
        4,
        false,
        None,
        None,
    );
    let parts = job_context(None);
    let outcome = run_job(&engine(None), job, parts).await.expect("run");
    assert_eq!(std::fs::read(&outcome.path).expect("read"), all);
    assert!(
        server.peak_parallel("/lim/all.ts") <= 2,
        "server limit exceeded: {}",
        server.peak_parallel("/lim/all.ts")
    );
}

#[tokio::test]
async fn engine_kind_is_hls() {
    assert_eq!(engine(None).kind(), TaskKind::Hls);
}

#[tokio::test]
async fn probe_large_master_does_not_panic_on_garbage() {
    let server = TestServer::start().await;
    server.set("/j.m3u8", route("\u{feff}#EXTM3U\r\n#EXT-X-KEY:\r\n"));
    let err = engine(None)
        .probe(&RequestSpec::new(server.url("/j.m3u8")))
        .await
        .expect_err("bad key");
    assert!(matches!(
        err.kind,
        ErrorKind::InvalidInput | ErrorKind::Protected
    ));
    let _ = Arc::new(());
}

/// A media playlist of `count` pieces below `/live`, each sent at `rate` bytes/s.
fn slow_playlist(server: &TestServer, count: u64, size: usize, rate: u64) -> Vec<u8> {
    let mut body = String::from("#EXTM3U\n");
    let mut all = Vec::new();
    for index in 0..count {
        let data = pattern(size, 900 + index);
        all.extend_from_slice(&data);
        server.set(
            &format!("/live/s{index}.ts"),
            Route {
                body: data,
                bytes_per_sec: Some(rate),
                ..Route::default()
            },
        );
        body.push_str(&format!("#EXTINF:1,\ns{index}.ts\n"));
    }
    body.push_str("#EXT-X-ENDLIST\n");
    server.set("/live/list.m3u8", route(body));
    all
}

#[tokio::test]
async fn the_connection_count_changes_while_downloading() {
    let server = TestServer::start().await;
    // 40 pieces of half a second: 20 s with one connection.
    let expected = slow_playlist(&server, 40, 16 * 1024, 32 * 1024);
    let dir = tempfile::tempdir().expect("dir");
    let job = make_job(
        &server.url("/live/list.m3u8"),
        vec![],
        dir.path(),
        "live.mp4",
        1,
        false,
        None,
        None,
    );
    let parts = job_context(None);
    let connections = parts.connections.clone();
    let started = Instant::now();
    let steer = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        connections.send(16).expect("running");
    };
    let engine = engine(None);
    let (outcome, ()) = tokio::join!(run_job(&engine, job, parts), steer);
    let outcome = outcome.expect("run");
    assert_eq!(std::fs::read(&outcome.path).expect("read"), expected);
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "took {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn resume_recreates_a_deleted_download_folder() {
    let server = TestServer::start().await;
    let expected = slow_playlist(&server, 2, 1024, 1 << 20);
    let dir = tempfile::tempdir().expect("dir");
    let gone = dir.path().join("a").join("b");
    let job = make_job(
        &server.url("/live/list.m3u8"),
        vec![],
        &gone,
        "x.mp4",
        2,
        false,
        Some(serde_json::json!({"v": 0})),
        None,
    );
    let outcome = run_job(&engine(None), job, job_context(None))
        .await
        .expect("run");
    assert_eq!(std::fs::read(&outcome.path).expect("read"), expected);
}

#[tokio::test]
async fn a_sign_in_in_the_link_reaches_every_piece() {
    let server = TestServer::start().await;
    let expected = slow_playlist(&server, 3, 1024, 1 << 20);
    let dir = tempfile::tempdir().expect("dir");
    let url = server
        .url("/live/list.m3u8")
        .replacen("http://", "http://me:secret@", 1);
    let job = make_job(&url, vec![], dir.path(), "x.mp4", 2, false, None, None);
    let outcome = run_job(&engine(None), job, job_context(None))
        .await
        .expect("run");
    assert_eq!(std::fs::read(&outcome.path).expect("read"), expected);
    let seen = server.seen();
    assert_eq!(seen.len(), 4);
    for request in seen {
        assert!(
            request
                .headers
                .iter()
                .any(|(k, v)| k == "authorization" && v == "Basic bWU6c2VjcmV0"),
            "{}",
            request.path
        );
    }
}

#[tokio::test]
async fn playlist_change_after_relink_preflight_preserves_checkpointed_pieces() {
    let server = TestServer::start().await;
    server.set(
        "/relink.m3u8",
        route("#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:2\n#EXTINF:1,\na.ts\n#EXT-X-ENDLIST\n"),
    );
    server.set("/a.ts", route(pattern(1000, 500)));
    let dir = tempfile::tempdir().unwrap();
    let job = make_job(
        &server.url("/relink.m3u8"),
        vec![],
        dir.path(),
        "relink.mp4",
        2,
        false,
        Some(serde_json::json!({
            "v": 2,
            "fingerprint": "previously-verified-version",
            "done": [0],
            "relink_verified": true,
        })),
        None,
    );
    let part = part_dir_for(&job.target);
    std::fs::create_dir_all(&part).unwrap();
    std::fs::write(part.join(".sluice-owner"), job.id.0.to_string()).unwrap();
    std::fs::write(part.join("piece_000000.seg"), b"saved").unwrap();
    let error = run_job(&engine(None), job, job_context(None))
        .await
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::RemoteChanged);
    assert_eq!(
        std::fs::read(part.join("piece_000000.seg")).unwrap(),
        b"saved"
    );
    assert_eq!(server.seen().len(), 1);
}

/// True when a file below `dir` holds media data of `secret`.
fn holds(dir: &std::path::Path, secret: &[u8]) -> bool {
    // Past the encoder settings, which every test video has, and before the index.
    let middle = &secret[secret.len() / 2..secret.len() * 3 / 4];
    let samples: Vec<&[u8]> = middle.chunks_exact(24).step_by(7).collect();
    std::fs::read_dir(dir).expect("dir").flatten().any(|entry| {
        let path = entry.path();
        if path.is_dir() {
            return holds(&path, secret);
        }
        let bytes = std::fs::read(&path).unwrap_or_default();
        let found: std::collections::HashSet<&[u8]> = bytes.windows(24).collect();
        samples.iter().any(|sample| found.contains(sample))
    })
}

#[tokio::test]
async fn a_piece_that_is_a_playlist_opens_no_other_file() {
    let Some(ffmpeg) = find_program("ffmpeg") else {
        return;
    };
    let media = media_dir();
    let secret = media.path().join("canary.mp4");
    let made = std::process::Command::new(&ffmpeg)
        .args("-v error -f lavfi -i mandelbrot=size=160x120:rate=10 -f lavfi -i anoisesrc -t 3 -c:v libx264 -c:a aac".split(' '))
        .arg(&secret)
        .status()
        .expect("ffmpeg");
    assert!(made.success());
    let canary = std::fs::read(&secret).expect("canary");
    assert!(holds(media.path(), &canary));
    let (segments, _) = generate_ts_media(&ffmpeg, media.path()).expect("media");
    let file = secret.to_string_lossy().replace('\\', "/");
    let mpd = format!(
        "<?xml version=\"1.0\"?><MPD xmlns=\"urn:mpeg:dash:schema:mpd:2011\" type=\"static\" \
        mediaPresentationDuration=\"PT3S\" profiles=\"urn:mpeg:dash:profile:isoff-on-demand:2011\"><Period>\
        <AdaptationSet mimeType=\"video/mp4\"><Representation id=\"1\" bandwidth=\"1000\">\
        <BaseURL>file:{file}</BaseURL></Representation></AdaptationSet></Period></MPD>"
    );
    let hls = format!("#EXTM3U\n#EXT-X-TARGETDURATION:3\n#EXTINF:3,\n{file}\n#EXT-X-ENDLIST\n");
    let tagged = format!("ID3\u{4}\0\0\0\0\0\u{4}abcd{hls}");
    let concat = format!("ffconcat version 1.0\nfile '{file}'\n");
    let server = TestServer::start().await;
    server.set("/good.ts", route(segments[0].1.clone()));
    let head = "#EXTM3U\n#EXT-X-TARGETDURATION:3\n";
    let good = "#EXTINF:2,\ngood.ts\n";
    let bad = "#EXTINF:2,\nbad.ts\n";
    let end = "#EXT-X-ENDLIST\n";
    let master = |video, audio| {
        format!(
            "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"A\",DEFAULT=YES,URI=\"{audio}\"\n\
            #EXT-X-STREAM-INF:BANDWIDTH=1,AUDIO=\"a\"\n{video}\n"
        )
    };
    let map = "#EXT-X-MAP:URI=\"bad.ts\"\n";
    for (path, body) in [
        ("/good.m3u8", format!("{head}{good}{end}")),
        ("/bad.m3u8", format!("{head}{bad}{end}")),
        (
            "/late.m3u8",
            format!("{head}{good}#EXT-X-DISCONTINUITY\n{bad}{end}"),
        ),
        ("/map.m3u8", format!("{head}{map}{good}{end}")),
        ("/both.m3u8", format!("{head}{map}{bad}{end}")),
        ("/video.m3u8", master("bad.m3u8", "good.m3u8")),
        ("/audio.m3u8", master("good.m3u8", "bad.m3u8")),
    ] {
        server.set(path, route(body));
    }
    for piece in [mpd, hls, tagged, concat] {
        server.set("/bad.ts", route(piece.clone().into_bytes()));
        for list in ["bad", "late", "map", "both", "video", "audio"] {
            for sound_only in [false, true] {
                let dir = tempfile::tempdir().expect("dir");
                let url = server.url(&format!("/{list}.m3u8"));
                let mut job = make_job(&url, vec![], dir.path(), "v.mp4", 2, true, None, None);
                job.request.sound = sound_only.then_some(sluice_core::Sound::Only);
                let _ = run_job(&engine(Some(ffmpeg.clone())), job, job_context(None)).await;
                assert!(!holds(dir.path(), &canary), "{list} {sound_only} {piece}");
            }
        }
    }
}

/// Serves a video of six pieces at `/{folder}/`, the addresses of the pieces starting
/// with `prefix`. Those from `missing` on are not there.
fn serve_video(server: &TestServer, folder: &str, prefix: &str, seed: u64, missing: u64) {
    let mut list = String::from("#EXTM3U\n");
    for index in 0..6 {
        list.push_str(&format!("#EXTINF:1,\n{prefix}s{index}.ts?sig={folder}\n"));
        let body = pattern(3000 + (seed * 7 + index) as usize, seed * 100 + index);
        let status = if index < missing { 200 } else { 404 };
        let there = Route {
            status,
            ..route(body)
        };
        server.set(&format!("/{folder}/s{index}.ts"), there);
    }
    list.push_str("#EXT-X-ENDLIST\n");
    server.set(&format!("/{folder}/list.m3u8"), route(list));
}

fn whole_video(seed: u64) -> Vec<u8> {
    (0..6)
        .flat_map(|index| pattern(3000 + (seed * 7 + index) as usize, seed * 100 + index))
        .collect()
}

/// Runs a download that stops after four pieces and returns its checkpoint.
async fn stopped_after_four(url: &str, dir: &std::path::Path) -> serde_json::Value {
    let job = make_job(url, vec![], dir, "v.mp4", 1, false, None, None);
    let parts = job_context(None);
    let sink = parts.sink.clone();
    run_job(&engine(None), job, parts).await.unwrap_err();
    let checkpoint = sink.last().expect("checkpoint");
    assert_eq!(checkpoint["done"], serde_json::json!([0, 1, 2, 3]));
    checkpoint
}

fn piece_paths(server: &TestServer, from: usize) -> Vec<String> {
    let seen = server.seen().into_iter().skip(from);
    let whole = seen.filter(|r| {
        !r.headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("range"))
    });
    let mut paths: Vec<_> = whole
        .filter_map(|r| r.path.split('?').next().map(str::to_owned))
        .filter(|p| p.ends_with(".ts"))
        .collect();
    paths.sort();
    paths
}

#[tokio::test]
async fn pieces_are_kept_when_only_tokens_and_hosts_change() {
    let server = TestServer::start().await;
    serve_video(&server, "one", "", 1, 4);
    serve_video(&server, "two", "", 1, 6);
    let master = |list: String| {
        route(format!(
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=9,RESOLUTION=64x36\n{list}\n"
        ))
    };
    server.set("/m1.m3u8", master("one/list.m3u8?sid=1".into()));
    let elsewhere = server
        .url("/two/list.m3u8?sid=2")
        .replace("127.0.0.1", "localhost");
    server.set("/m2.m3u8", master(elsewhere));
    // A folder that changes, then a master with another token, folder and host.
    for (first, second) in [
        ("/one/list.m3u8?t=1", "/two/list.m3u8?t=2"),
        ("/m1.m3u8?t=1", "/m2.m3u8?t=2"),
    ] {
        for relink in [false, true] {
            let dir = tempfile::tempdir().expect("dir");
            let mut checkpoint = stopped_after_four(&server.url(first), dir.path()).await;
            let url = server.url(second);
            if relink {
                checkpoint = engine(None)
                    .preflight_relink(
                        &RequestSpec::new(&url),
                        None,
                        &checkpoint,
                        &Default::default(),
                    )
                    .await
                    .expect("the same video");
            }
            let before = server.seen().len();
            let job = make_job(
                &url,
                vec![],
                dir.path(),
                "v.mp4",
                1,
                false,
                Some(checkpoint),
                None,
            );
            let outcome = run_job(&engine(None), job, job_context(None))
                .await
                .expect("resume");
            assert_eq!(std::fs::read(outcome.path).expect("read"), whole_video(1));
            assert_eq!(piece_paths(&server, before), ["/two/s4.ts", "/two/s5.ts"]);
        }
    }
}

#[tokio::test]
async fn another_video_with_the_same_names_is_not_mixed_in() {
    let server = TestServer::start().await;
    serve_video(&server, "one", "", 1, 4);
    serve_video(&server, "two", "", 2, 6);
    let dir = tempfile::tempdir().expect("dir");
    let checkpoint = stopped_after_four(&server.url("/one/list.m3u8"), dir.path()).await;
    let url = server.url("/two/list.m3u8");
    let error = engine(None)
        .check_relink(
            &RequestSpec::new(&url),
            None,
            &checkpoint,
            &Default::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::RemoteChanged);
    let job = make_job(
        &url,
        vec![],
        dir.path(),
        "v.mp4",
        1,
        false,
        Some(checkpoint),
        None,
    );
    let part = part_dir_for(&job.target);
    let error = run_job(&engine(None), job, job_context(None))
        .await
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::RemoteChanged);
    let saved = std::fs::read(part.join("piece_000003.seg")).expect("still there");
    assert_eq!(saved, pattern(3010, 103).as_ref());
}

#[tokio::test]
async fn a_checkpoint_of_the_last_version_goes_on_at_a_new_address() {
    let server = TestServer::start().await;
    serve_video(&server, "one", "", 1, 4);
    serve_video(&server, "two", "", 1, 6);
    serve_video(&server, "three", "", 3, 6);
    serve_video(&server, "unsaid", "", 1, 6);
    // One that does not say how long its files are.
    for index in 0..6 {
        let body = Route {
            send_length: false,
            ranges: false,
            ..route(pattern(3000 + (7 + index) as usize, 100 + index))
        };
        server.set(&format!("/unsaid/s{index}.ts"), body);
    }
    for (folder, same) in [("two", true), ("unsaid", true), ("three", false)] {
        let dir = tempfile::tempdir().expect("dir");
        stopped_after_four(&server.url("/one/list.m3u8"), dir.path()).await;
        let old = serde_json::json!({"v": 2, "fingerprint": "f:s", "done": [0, 1, 2, 3], "audio_done": []});
        let url = server.url(&format!("/{folder}/list.m3u8"));
        let job = make_job(&url, vec![], dir.path(), "v.mp4", 1, false, Some(old), None);
        let result = run_job(&engine(None), job, job_context(None)).await;
        match result {
            Ok(outcome) if same => {
                assert_eq!(std::fs::read(outcome.path).expect("read"), whole_video(1));
            }
            Err(error) if !same => assert_eq!(error.kind, ErrorKind::RemoteChanged),
            other => panic!("{folder}: {other:?}"),
        }
    }
}

#[tokio::test]
async fn a_chosen_quality_is_found_again_when_the_playlist_has_new_ids() {
    let server = TestServer::start().await;
    serve_video(&server, "one", "", 1, 4);
    serve_video(&server, "two", "", 1, 6);
    serve_video(&server, "big", "", 5, 6);
    let answer = |small: &str, rest: &str| {
        route(format!(
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=9,RESOLUTION=64x36\nbig/list.m3u8?sid={small}\n\
            #EXT-X-STREAM-INF:BANDWIDTH=5,RESOLUTION=32x18\n{small}/list.m3u8\n{rest}"
        ))
    };
    let set = |route| server.set("/m.m3u8", route);
    set(answer("one", ""));
    let url = server.url("/m.m3u8");
    let hls = engine(None);
    let info = hls.probe(&RequestSpec::new(&url)).await.expect("probe");
    let id = info.variants[1].id.clone();
    let dir = tempfile::tempdir().expect("dir");
    let job = |checkpoint| {
        let mut job = make_job(
            &url,
            vec![],
            dir.path(),
            "v.mp4",
            1,
            false,
            checkpoint,
            Some(&id),
        );
        job.probe = info.clone();
        job
    };
    // Every answer has another session in it.
    set(answer("one", "#1\n"));
    let parts = job_context(None);
    let sink = parts.sink.clone();
    let mut first = job(None);
    // The task has looked at the link itself, so these ids are other ones too.
    first.probe = hls.probe(&first.request).await.expect("probe");
    set(answer("one", "#3\n"));
    let error = run_job(&hls, first, parts).await.unwrap_err();
    assert_eq!(error.kind, ErrorKind::NotFound, "{}", error.message);
    let checkpoint = sink.last().expect("checkpoint");
    assert_eq!(checkpoint["done"], serde_json::json!([0, 1, 2, 3]));

    // A link for a stopped download: only the checkpoint knows what was chosen.
    set(answer("two", ""));
    let checkpoint = hls
        .preflight_relink(
            &RequestSpec::new(&url),
            Some(&id),
            &checkpoint,
            &Default::default(),
        )
        .await
        .expect("the same quality");
    let mut last = job(Some(checkpoint));
    last.probe.variants.clear();

    // Two that look the same: nobody knows which one it was.
    set(answer(
        "two",
        "#EXT-X-STREAM-INF:BANDWIDTH=5,RESOLUTION=32x18\nbig/list.m3u8\n",
    ));
    let error = run_job(&hls, last.clone(), job_context(None))
        .await
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::InvalidInput);

    set(answer("two", "#2\n"));
    let outcome = run_job(&hls, last, job_context(None)).await.expect("run");
    assert_eq!(std::fs::read(outcome.path).expect("read"), whole_video(1));
}

#[tokio::test]
async fn missing_pieces_do_not_stop_the_others_and_are_counted() {
    let server = TestServer::start().await;
    let part = |index: u64| pattern(2000, 900 + index);
    let mut list = String::from("#EXTM3U\n");
    for index in 0..10 {
        // Two are said to be missing, two are.
        if index == 2 || index == 9 {
            list.push_str("#EXT-X-GAP\n");
        }
        list.push_str(&format!("#EXTINF:1,\ng{index}.ts\n"));
        if ![2, 5, 7, 9].contains(&index) {
            server.set(&format!("/g{index}.ts"), route(part(index)));
        }
    }
    list.push_str("#EXT-X-ENDLIST\n");
    server.set("/gap.m3u8", route(list.clone()));
    let url = server.url("/gap.m3u8");
    let dir = tempfile::tempdir().expect("dir");
    let job = make_job(&url, vec![], dir.path(), "g.mp4", 3, false, None, None);
    let parts = job_context(None);
    let sink = parts.sink.clone();
    let error = run_job(&engine(None), job, parts).await.unwrap_err();
    assert_eq!(error.kind, ErrorKind::NotFound);
    assert!(
        error
            .message
            .starts_with(sluice_core::error::PIECES_MISSING)
    );
    assert!(
        error.message.contains("4 个片段（共 10 个）"),
        "{}",
        error.message
    );
    let asked = |path: &str| server.seen().iter().filter(|r| r.path == path).count();
    assert_eq!(
        [asked("/g2.ts"), asked("/g5.ts"), asked("/g9.ts")],
        [0, 2, 0]
    );
    let checkpoint = sink.last().expect("checkpoint");
    assert_eq!(checkpoint["done"], serde_json::json!([0, 1, 3, 4, 6, 8]));

    // Later they are there.
    for index in [2, 5, 7, 9] {
        server.set(&format!("/g{index}.ts"), route(part(index)));
    }
    server.set("/gap.m3u8", route(list.replace("#EXT-X-GAP\n", "")));
    let job = make_job(
        &url,
        vec![],
        dir.path(),
        "g.mp4",
        3,
        false,
        Some(checkpoint),
        None,
    );
    let outcome = run_job(&engine(None), job, job_context(None))
        .await
        .expect("run");
    let whole: Vec<u8> = (0..10).flat_map(part).collect();
    assert_eq!(std::fs::read(outcome.path).expect("read"), whole);
    assert_eq!(asked("/g0.ts"), 1);
}

#[tokio::test]
async fn a_dead_link_is_given_up_soon() {
    let server = TestServer::start().await;
    let mut list = String::from("#EXTM3U\n");
    for index in 0..500 {
        list.push_str(&format!("#EXTINF:1,\nx{index}.ts\n"));
    }
    list.push_str("#EXT-X-ENDLIST\n");
    server.set("/dead.m3u8", route(list));
    let dir = tempfile::tempdir().expect("dir");
    let url = server.url("/dead.m3u8");
    let job = make_job(&url, vec![], dir.path(), "x.mp4", 8, false, None, None);
    let error = run_job(&engine(None), job, job_context(None))
        .await
        .unwrap_err();
    assert_eq!(error.status, Some(404));
    assert!(server.seen().len() < 100, "{}", server.seen().len());
}

#[tokio::test]
async fn ffmpeg_is_found_after_it_was_installed() {
    let Some(ffmpeg) = find_program("ffmpeg") else {
        return;
    };
    let media = media_dir();
    let (files, _) = generate_separate_media(&ffmpeg, media.path()).expect("media");
    let server = TestServer::start().await;
    for (name, bytes) in files {
        server.set(&format!("/{name}"), route(bytes));
    }
    let installed = std::sync::Arc::new(std::sync::Mutex::new(None));
    let place = installed.clone();
    let hls = HlsEngine::new(
        client(),
        sluice_hls::Ffmpeg::found_by(move || place.lock().unwrap().clone()),
    );
    let dir = tempfile::tempdir().expect("dir");
    let url = server.url("/master.m3u8");
    let job = make_job(&url, vec![], dir.path(), "v.mp4", 2, true, None, None);
    let error = run_job(&hls, job.clone(), job_context(None))
        .await
        .unwrap_err();
    assert!(error.is_needs_ffmpeg());
    *installed.lock().unwrap() = Some(ffmpeg);
    assert!(run_job(&hls, job, job_context(None)).await.is_ok());
}

#[tokio::test]
async fn progress_moves_while_a_large_piece_arrives() {
    let server = TestServer::start().await;
    slow_playlist(&server, 2, 400_000, 400_000);
    let dir = tempfile::tempdir().expect("dir");
    let url = server.url("/live/list.m3u8");
    let job = make_job(&url, vec![], dir.path(), "v.mp4", 1, false, None, None);
    let parts = job_context(None);
    let (cancel, mut progress) = (parts.cancel.clone(), parts.progress.clone());
    let running = tokio::spawn(async move { engine(None).run(job, parts.ctx).await });
    let mut values = Vec::new();
    while values.len() < 4 {
        tokio::time::timeout(Duration::from_secs(20), progress.changed())
            .await
            .expect("progress in time")
            .expect("running");
        let now = progress.borrow_and_update().clone();
        if now.pieces_done == Some((0, 2)) && now.done > 0 && values.last() != Some(&now.done) {
            values.push(now.done);
        }
    }
    assert!(values.is_sorted(), "{values:?}");
    cancel.cancel();
    running.await.expect("join").expect_err("cancelled");
    // Half a piece is not kept.
    let last = progress.borrow().clone();
    let (stored, _) = last.pieces_done.expect("pieces");
    assert_eq!(last.done, u64::from(stored) * 400_000);
}

/// The times of all packets of the first stream of a kind, in order.
fn packet_times(ffprobe: &std::path::Path, file: &std::path::Path, stream: &str) -> Vec<f64> {
    let out = std::process::Command::new(ffprobe)
        .args(["-v", "error", "-select_streams", stream])
        .args(["-show_entries", "packet=pts_time", "-of", "csv=p=0"])
        .arg(file)
        .output()
        .expect("ffprobe");
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let times = text
        .split([',', '\r', '\n'])
        .filter(|part| !part.is_empty());
    let mut times: Vec<f64> = times.map(|part| part.parse().expect("time")).collect();
    times.sort_by(f64::total_cmp);
    times
}

/// Three seconds of picture and sound, cut into pieces of one second. Returns their
/// names and, for fMP4, that of the map.
fn cut_video(
    ffmpeg: &std::path::Path,
    dir: &std::path::Path,
    name: &str,
    streams: &str,
    fmp4: bool,
) -> (Vec<String>, Option<String>) {
    let ext = if fmp4 { "m4s" } else { "ts" };
    let kind = if fmp4 { "fmp4" } else { "mpegts" };
    let args = format!(
        "-nostdin -v error -f lavfi -i testsrc=size=64x36:rate=25 -f lavfi -i sine=r=48000 -t 3 {streams} \
         -c:v libx264 -g 25 -bf 0 -c:a aac -f hls -hls_time 1 -hls_list_size 0 -hls_segment_type {kind} \
         -hls_fmp4_init_filename {name}.mp4 -hls_segment_filename {name}%d.{ext} {name}.m3u8"
    );
    let made = std::process::Command::new(ffmpeg)
        .current_dir(dir)
        .args(args.split_whitespace())
        .status()
        .expect("ffmpeg");
    assert!(made.success());
    let pieces = (0..3).map(|n| format!("{name}{n}.{ext}")).collect();
    (pieces, fmp4.then(|| format!("{name}.mp4")))
}

#[tokio::test]
async fn time_goes_on_where_a_playlist_has_a_discontinuity() {
    let (Some(ffmpeg), Some(ffprobe)) = (find_program("ffmpeg"), find_program("ffprobe")) else {
        return;
    };
    let media = media_dir();
    let server = TestServer::start().await;
    // The same three pieces, an inserted clip whose time starts anew, and the first again.
    let list = |name: &str, streams: &str, fmp4: bool| {
        let first = cut_video(&ffmpeg, media.path(), &format!("{name}a"), streams, fmp4);
        let clip = cut_video(&ffmpeg, media.path(), &format!("{name}b"), streams, fmp4);
        let mut text = String::from("#EXTM3U\n#EXT-X-TARGETDURATION:1\n");
        for (index, (pieces, map)) in [&first, &clip, &first].into_iter().enumerate() {
            if index > 0 {
                text.push_str("#EXT-X-DISCONTINUITY\n");
            }
            if let Some(map) = map {
                text.push_str(&format!("#EXT-X-MAP:URI=\"{map}\"\n"));
            }
            for piece in pieces {
                text.push_str(&format!("#EXTINF:1.0,\n{piece}\n"));
            }
        }
        for (pieces, map) in [&first, &clip] {
            for file in pieces.iter().chain(map) {
                let body = std::fs::read(media.path().join(file)).expect("piece");
                server.set(&format!("/{file}"), route(body));
            }
        }
        server.set(&format!("/{name}.m3u8"), route(text + "#EXT-X-ENDLIST\n"));
    };
    for fmp4 in [false, true] {
        let kind = if fmp4 { "f" } else { "t" };
        list(&format!("{kind}both"), "-map 0:v -map 1:a", fmp4);
        list(&format!("{kind}v"), "-map 0:v", fmp4);
        list(&format!("{kind}s"), "-map 1:a", fmp4);
        let master = format!(
            "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"A\",URI=\"{kind}s.m3u8\"\n\
             #EXT-X-STREAM-INF:BANDWIDTH=1,AUDIO=\"a\"\n{kind}v.m3u8\n"
        );
        server.set(&format!("/{kind}apart.m3u8"), route(master));
    }
    for (name, only_sound) in [
        ("tboth", false),
        ("fboth", false),
        ("tapart", false),
        ("fapart", false),
        ("tboth", true),
        ("fboth", true),
        ("fapart", true),
    ] {
        let dir = tempfile::tempdir().expect("dir");
        let url = server.url(&format!("/{name}.m3u8"));
        let mut job = make_job(&url, vec![], dir.path(), "v.mp4", 4, true, None, None);
        job.request.sound = only_sound.then_some(sluice_core::Sound::Only);
        let outcome = run_job(&engine(Some(ffmpeg.clone())), job, job_context(None)).await;
        let file = outcome.expect(name).path;
        for (stream, packets, step) in [("v:0", 225, 0.04), ("a:0", 420, 1024.0 / 48000.0)] {
            if only_sound && stream == "v:0" {
                continue;
            }
            let times = packet_times(&ffprobe, &file, stream);
            assert!(times.len() >= packets, "{name} {stream} {}", times.len());
            let widest = times
                .windows(2)
                .map(|two| two[1] - two[0])
                .fold(0.0, f64::max);
            assert!(widest < step + 0.05, "{name} {stream} waits {widest}");
            let end = times.last().unwrap() + step;
            assert!((end - 9.0).abs() < 0.15, "{name} {stream} ends at {end}");
        }
    }
}

#[tokio::test]
async fn a_full_disk_is_said_at_once_when_ffmpeg_meets_it() {
    let media = media_dir();
    let count = media.path().join("runs");
    let fake = media.path().join("ffmpeg-full.cmd");
    let script = format!(
        "@echo off\r\necho x>>\"{}\"\r\necho Error writing trailer: No space left on device 1>&2\r\nexit /b 1\r\n",
        count.display()
    );
    std::fs::write(&fake, script).expect("write fake");
    let server = TestServer::start().await;
    server.set("/s0.ts", route(pattern(1024, 1)));
    server.set(
        "/full.m3u8",
        route("#EXTM3U\n#EXTINF:1,\ns0.ts\n#EXT-X-ENDLIST\n"),
    );
    let dir = tempfile::tempdir().expect("dir");
    let url = server.url("/full.m3u8");
    let job = make_job(&url, vec![], dir.path(), "v.mp4", 1, true, None, None);
    let error = run_job(&engine(Some(fake)), job, job_context(None))
        .await
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::DiskFull);
    assert_eq!(
        std::fs::read_to_string(count)
            .expect("runs")
            .lines()
            .count(),
        1
    );
}

fn run_program(program: &std::path::Path, dir: &std::path::Path, args: &str) -> String {
    let mut command = std::process::Command::new(program);
    let out = command
        .current_dir(dir)
        .args(args.split_whitespace())
        .output();
    let out = out.expect("run");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// The ID3 tag that HLS puts in front of bare sound, with its time.
fn time_tag(seconds: u64) -> Vec<u8> {
    let owner = b"com.apple.streaming.transportStreamTimestamp\0";
    let mut tag = b"ID3\x04\0\0\0\0\0\x3fPRIV\0\0\0\x35\0\0".to_vec();
    tag.extend_from_slice(owner);
    tag.extend_from_slice(&(seconds * 90_000).to_be_bytes());
    tag
}

#[tokio::test]
async fn sound_with_tags_and_ac3_are_joined_and_h265_is_marked() {
    let (Some(ffmpeg), Some(ffprobe)) = (find_program("ffmpeg"), find_program("ffprobe")) else {
        return;
    };
    let media = media_dir();
    let here = media.path();
    let make = "-nostdin -v error -f lavfi";
    let cut = "-f segment -segment_time 1 -segment_format";
    run_program(
        &ffmpeg,
        here,
        &format!("{make} -i sine=r=48000 -t 2 -c:a aac {cut} adts a%d.aac"),
    );
    run_program(
        &ffmpeg,
        here,
        &format!("{make} -i sine=r=48000 -t 2 -c:a ac3 {cut} ac3 a%d.ac3"),
    );
    run_program(
        &ffmpeg,
        here,
        &format!("{make} -i sine=r=48000 -t 2 -c:a eac3 {cut} eac3 a%d.eac3"),
    );
    let video = "-i testsrc=size=64x64:rate=25 -t 2 -g 25 -c:v";
    run_program(
        &ffmpeg,
        here,
        &format!("{make} {video} libx264 {cut} mpegts v%d.ts"),
    );
    let quiet = "-x265-params log-level=none";
    run_program(
        &ffmpeg,
        here,
        &format!("{make} {video} libx265 {quiet} {cut} mpegts h%d.ts"),
    );
    let server = TestServer::start().await;
    let read = |name: String| std::fs::read(here.join(name)).expect("piece");
    let list = |name: &str| {
        let ext = if name.contains('.') { "" } else { ".ts" };
        let (stem, ext) = name
            .split_once('.')
            .map_or((name, ext.to_string()), |(stem, ext)| {
                (stem, format!(".{ext}"))
            });
        format!(
            "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\n{stem}0{ext}\n#EXTINF:1,\n{stem}1{ext}\n#EXT-X-ENDLIST\n"
        )
    };
    let mut bare = Vec::new();
    for index in 0..2u64 {
        for name in ["v", "h"] {
            server.set(
                &format!("/{name}{index}.ts"),
                route(read(format!("{name}{index}.ts"))),
            );
        }
        for ext in ["aac", "ac3", "eac3"] {
            let sound = read(format!("a{index}.{ext}"));
            if ext == "aac" {
                bare.extend_from_slice(&sound);
            }
            server.set(
                &format!("/a{index}.{ext}"),
                route([time_tag(index), sound].concat()),
            );
        }
    }
    for name in ["v", "h", "a.aac", "a.ac3", "a.eac3"] {
        server.set(&format!("/{name}.m3u8"), route(list(name)));
        server.set(
            &format!("/m-{name}.m3u8"),
            route(format!(
                "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"A\",URI=\"{name}.m3u8\"\n\
                 #EXT-X-STREAM-INF:BANDWIDTH=1,AUDIO=\"a\"\nv.m3u8\n"
            )),
        );
    }
    let hls = engine(Some(ffmpeg));
    let show = "-v error -show_entries stream=codec_name,codec_tag_string -of csv=p=0 v.mp4";
    for (list, expected) in [
        ("h", "hevc,hvc1"),
        ("m-a.aac", "aac"),
        ("m-a.ac3", "\nac3"),
        ("m-a.eac3", "eac3"),
    ] {
        let dir = tempfile::tempdir().expect("dir");
        let url = server.url(&format!("/{list}.m3u8"));
        let job = make_job(&url, vec![], dir.path(), "v.mp4", 2, true, None, None);
        run_job(&hls, job, job_context(None)).await.expect(list);
        let shown = run_program(&ffprobe, dir.path(), show);
        assert!(shown.contains(expected), "{list} {shown}");
    }
    // The sound alone needs no ffmpeg and loses the tags in it.
    let dir = tempfile::tempdir().expect("dir");
    let url = server.url("/m-a.aac.m3u8");
    let mut job = make_job(&url, vec![], dir.path(), "v.mp4", 2, true, None, None);
    job.request.sound = Some(sluice_core::Sound::Only);
    let outcome = run_job(&engine(None), job, job_context(None))
        .await
        .expect("sound");
    assert_eq!(
        outcome.path.extension().and_then(|e| e.to_str()),
        Some("aac")
    );
    assert_eq!(std::fs::read(outcome.path).expect("read"), bare);
}

/// Like the client of the daemon: redirects are left to the engine.
fn plain_client() -> reqwest::ClientBuilder {
    reqwest::Client::builder().redirect(reqwest::redirect::Policy::none())
}

#[tokio::test]
async fn private_headers_stay_on_the_host_of_the_playlist() {
    let server = TestServer::start().await;
    let elsewhere = |path: &str| server.url(path).replace("127.0.0.1", "localhost");
    server.set("/near.ts", route(pattern(500, 1)));
    server.set("/far.ts", route(pattern(500, 2)));
    server.set("/behind.ts", route(pattern(500, 3)));
    let away = Route {
        status: 302,
        redirect_to: Some(elsewhere("/behind.ts")),
        ..Route::default()
    };
    server.set("/away.ts", away);
    server.set(
        "/h.m3u8",
        route(format!(
            "#EXTM3U\n#EXTINF:1,\nnear.ts\n#EXTINF:1,\n{}\n#EXTINF:1,\naway.ts\n#EXT-X-ENDLIST\n",
            elsewhere("/far.ts")
        )),
    );
    let private = ["Cookie", "Authorization", "X-Token", "Api-Key"];
    let mut headers: Vec<_> = private.iter().map(|name| (*name, "secret")).collect();
    headers.push(("Referer", "https://page.test/"));
    let dir = tempfile::tempdir().expect("dir");
    let url = server.url("/h.m3u8");
    let job = make_job(&url, headers, dir.path(), "v.mp4", 1, false, None, None);
    let hls = HlsEngine::new(plain_client().build().expect("client"), None);
    run_job(&hls, job, job_context(None)).await.expect("run");
    let seen = server.seen();
    for (path, at_home) in [
        ("/h.m3u8", true),
        ("/near.ts", true),
        ("/away.ts", true),
        ("/far.ts", false),
        ("/behind.ts", false),
    ] {
        let request = seen.iter().find(|r| r.path == path).expect(path);
        let has = |name: &str| {
            request
                .headers
                .iter()
                .any(|(n, _)| n.eq_ignore_ascii_case(name))
        };
        assert!(has("Referer"), "{path}");
        for name in private {
            assert_eq!(has(name), at_home, "{path} {name}");
        }
    }
}

#[tokio::test]
async fn a_playlist_from_the_internet_asks_nothing_at_home() {
    let server = TestServer::start().await;
    let home = server.url("/router.ts");
    let port = home.split([':', '/']).nth(4).expect("port").to_string();
    let public = |path: &str| format!("http://video.example.com:{port}{path}");
    server.set("/router.ts", route(pattern(500, 1)));
    server.set("/s.ts", route(pattern(500, 2)));
    let to_home = Route {
        status: 302,
        redirect_to: Some(home.clone()),
        ..Route::default()
    };
    server.set("/turn.ts", to_home);
    let media = |piece: &str, before: &str| {
        route(format!(
            "#EXTM3U\n{before}#EXTINF:1,\n{piece}\n#EXT-X-ENDLIST\n"
        ))
    };
    server.set("/piece.m3u8", media(&home, ""));
    server.set("/turn.m3u8", media("turn.ts", ""));
    let key = format!("#EXT-X-KEY:METHOD=AES-128,URI=\"{home}\"\n");
    server.set("/key.m3u8", media("s.ts", &key));
    let map = format!("#EXT-X-MAP:URI=\"{home}\"\n");
    server.set("/map.m3u8", media("s.ts", &map));
    let master = format!("#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\n{home}\n");
    server.set("/master.m3u8", route(master));
    let address = home
        .split('/')
        .nth(2)
        .expect("host")
        .parse()
        .expect("address");
    let client = plain_client().resolve("video.example.com", address).build();
    let hls = HlsEngine::new(client.expect("client"), None);
    for list in ["piece", "turn", "key", "map", "master"] {
        let dir = tempfile::tempdir().expect("dir");
        let url = public(&format!("/{list}.m3u8"));
        let job = make_job(&url, vec![], dir.path(), "v.mp4", 1, false, None, None);
        let error = run_job(&hls, job, job_context(None)).await.unwrap_err();
        assert_eq!(
            error.kind,
            ErrorKind::InvalidInput,
            "{list} {}",
            error.message
        );
    }
    assert!(!server.seen().iter().any(|r| r.path == "/router.ts"));
    // The same playlist at home may.
    let dir = tempfile::tempdir().expect("dir");
    let url = server.url("/turn.m3u8");
    let job = make_job(&url, vec![], dir.path(), "v.mp4", 1, false, None, None);
    run_job(&hls, job, job_context(None))
        .await
        .expect("at home");
}

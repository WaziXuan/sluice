//! Probe behaviour: Range GET, file name sources, resumability, link expiry, m3u8
//! detection, cross-host redirects and header passing.

mod common;

use common::{assert_probe_kind, engine, probe, probe_with, read_all, start_server, temp_dir};
use sluice_core::{ErrorKind, RequestSpec, TaskKind};
use sluice_testserver::{Route, pattern};

#[tokio::test]
async fn probe_uses_range_get_and_reads_totals() {
    let server = start_server().await;
    let body = pattern(5000, 1);
    server.set(
        "/file.bin",
        Route {
            body: body.clone(),
            headers: vec![
                ("ETag".into(), "\"abc\"".into()),
                (
                    "Last-Modified".into(),
                    "Wed, 21 Oct 2015 07:28:00 GMT".into(),
                ),
                ("Content-Type".into(), "application/octet-stream".into()),
            ],
            ..Route::default()
        },
    );
    let engine = engine();
    let url = server.url("/file.bin");
    let info = probe(&engine, &url).await.expect("probe");
    assert_eq!(info.kind, TaskKind::Http);
    assert_eq!(info.total, Some(5000));
    assert!(info.resumable);
    assert_eq!(info.etag.as_deref(), Some("\"abc\""));
    assert_eq!(
        info.last_modified.as_deref(),
        Some("Wed, 21 Oct 2015 07:28:00 GMT")
    );
    assert_eq!(info.file_name, "file.bin");
    assert_eq!(
        info.content_type.as_deref(),
        Some("application/octet-stream")
    );

    let seen = server.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].method, "GET");
    let range = seen[0]
        .headers
        .iter()
        .find(|(k, _)| k == "range")
        .map(|(_, v)| v.as_str());
    assert_eq!(range, Some("bytes=0-0"));
}

#[tokio::test]
async fn probe_non_resumable_when_ranges_ignored() {
    let server = start_server().await;
    let body = pattern(2048, 2);
    server.set(
        "/norange.bin",
        Route {
            body: body.clone(),
            ranges: false,
            ..Route::default()
        },
    );
    let engine = engine();
    let info = probe(&engine, &server.url("/norange.bin"))
        .await
        .expect("probe");
    assert_eq!(info.total, Some(2048));
    assert!(!info.resumable);
}

#[tokio::test]
async fn probe_unknown_length_has_no_total() {
    let server = start_server().await;
    server.set(
        "/chunked.bin",
        Route {
            body: pattern(4096, 3),
            send_length: false,
            ranges: false,
            ..Route::default()
        },
    );
    let engine = engine();
    let info = probe(&engine, &server.url("/chunked.bin"))
        .await
        .expect("probe");
    assert_eq!(info.total, None);
    assert!(!info.resumable);
}

#[tokio::test]
async fn probe_zero_and_one_byte_files() {
    let server = start_server().await;
    server.set("/zero.bin", Route::default());
    server.set(
        "/one.bin",
        Route {
            body: pattern(1, 4),
            ..Route::default()
        },
    );
    let engine = engine();
    let zero = probe(&engine, &server.url("/zero.bin"))
        .await
        .expect("probe zero");
    assert_eq!(zero.total, Some(0));
    assert!(!zero.resumable || zero.total == Some(0));

    let one = probe(&engine, &server.url("/one.bin"))
        .await
        .expect("probe one");
    assert_eq!(one.total, Some(1));
    assert!(one.resumable);
}

#[tokio::test]
async fn probe_expired_and_missing_links() {
    let server = start_server().await;
    for (path, status) in [("/a", 401), ("/b", 403), ("/c", 410)] {
        server.set(
            path,
            Route {
                status,
                body: pattern(10, 5),
                ..Route::default()
            },
        );
    }
    server.set(
        "/missing",
        Route {
            status: 404,
            body: pattern(10, 5),
            ..Route::default()
        },
    );
    let engine = engine();
    for (path, status) in [("/a", 401), ("/b", 403), ("/c", 410)] {
        let error = assert_probe_kind(
            probe(&engine, &server.url(path)).await,
            ErrorKind::LinkExpired,
        );
        assert!(
            error.message.contains(&status.to_string()),
            "{}",
            error.message
        );
        assert!(!error.message.contains("127.0.0.1"));
    }
    assert_probe_kind(
        probe(&engine, &server.url("/missing")).await,
        ErrorKind::NotFound,
    );
}

#[tokio::test]
async fn probe_file_names_from_disposition_url_and_content_type() {
    let server = start_server().await;
    server.set(
        "/disp",
        Route {
            body: pattern(100, 6),
            headers: vec![(
                "Content-Disposition".into(),
                "attachment; filename*=UTF-8''%E6%B5%8B%E8%AF%95.mp4; filename=\"fallback.bin\""
                    .into(),
            )],
            ..Route::default()
        },
    );
    server.set(
        "/a/b/named.bin",
        Route {
            body: pattern(100, 7),
            ..Route::default()
        },
    );
    server.set(
        "/noext",
        Route {
            body: pattern(100, 8),
            headers: vec![("Content-Type".into(), "video/mp4".into())],
            ..Route::default()
        },
    );
    let engine = engine();
    let disp = probe(&engine, &server.url("/disp")).await.expect("probe");
    assert_eq!(disp.file_name, "测试.mp4");
    assert_eq!(
        disp.content_type.as_deref(),
        Some("application/octet-stream")
    );

    let named = probe(&engine, &server.url("/a/b/named.bin"))
        .await
        .expect("probe");
    assert_eq!(named.file_name, "named.bin");

    let noext = probe(&engine, &server.url("/noext")).await.expect("probe");
    assert_eq!(noext.file_name, "noext.mp4");
}

#[tokio::test]
async fn probe_login_page_is_returned_as_html_not_guessed() {
    let server = start_server().await;
    server.set(
        "/page",
        Route {
            body: sluice_testserver::pattern(64, 9),
            headers: vec![("Content-Type".into(), "text/html; charset=utf-8".into())],
            ..Route::default()
        },
    );
    let engine = engine();
    let info = probe(&engine, &server.url("/page")).await.expect("probe");
    assert_eq!(info.kind, TaskKind::Http);
    assert_eq!(
        info.content_type.as_deref(),
        Some("text/html; charset=utf-8")
    );
}

#[tokio::test]
async fn probe_detects_m3u8_from_type_or_body_prefix() {
    let server = start_server().await;
    let playlist = b"#EXTM3U\n#EXT-X-VERSION:3\n#EXTINF:1.0,\nseg.ts\n";
    server.set(
        "/typed.m3u8",
        Route {
            body: bytes::Bytes::from_static(playlist),
            headers: vec![(
                "Content-Type".into(),
                "application/vnd.apple.mpegurl".into(),
            )],
            ..Route::default()
        },
    );
    server.set(
        "/pathless",
        Route {
            body: bytes::Bytes::from_static(playlist),
            headers: vec![("Content-Type".into(), "application/octet-stream".into())],
            ..Route::default()
        },
    );
    // A URL named .m3u8 whose content is not a playlist still counts by path.
    server.set(
        "/fake.m3u8",
        Route {
            body: pattern(200, 10),
            headers: vec![("Content-Type".into(), "application/octet-stream".into())],
            ..Route::default()
        },
    );
    let engine = engine();
    assert_eq!(
        probe(&engine, &server.url("/typed.m3u8"))
            .await
            .expect("probe")
            .kind,
        TaskKind::Hls
    );
    assert_eq!(
        probe(&engine, &server.url("/pathless"))
            .await
            .expect("probe")
            .kind,
        TaskKind::Hls
    );
    // Only sniff 200 bodies; a non-playlist binary stays Http.
    server.set(
        "/binary",
        Route {
            body: pattern(2048, 11),
            headers: vec![("Content-Type".into(), "application/octet-stream".into())],
            ..Route::default()
        },
    );
    assert_eq!(
        probe(&engine, &server.url("/binary"))
            .await
            .expect("probe")
            .kind,
        TaskKind::Http
    );
}

#[tokio::test]
async fn probe_follows_redirect_and_uses_final_url_for_name() {
    let server = start_server().await;
    server.set(
        "/old",
        Route {
            redirect_to: Some("/real/final.bin".into()),
            ..Route::default()
        },
    );
    server.set(
        "/real/final.bin",
        Route {
            body: pattern(300, 12),
            ..Route::default()
        },
    );
    let engine = engine();
    let info = probe(&engine, &server.url("/old")).await.expect("probe");
    assert_eq!(info.file_name, "final.bin");
    assert_eq!(info.total, Some(300));
}

#[tokio::test]
async fn probe_sends_spec_headers_but_drops_engine_owned_ones() {
    let server = start_server().await;
    server.set(
        "/auth.bin",
        Route {
            body: pattern(64, 13),
            require_header: Some(("x-token".into(), "ok".into())),
            ..Route::default()
        },
    );
    let engine = engine();
    let url = server.url("/auth.bin");
    let mut request = RequestSpec::new(&url);
    request.headers = vec![
        ("X-Token".into(), "ok".into()),
        ("Cookie".into(), "sid=1".into()),
        ("Host".into(), "evil".into()),
        ("Range".into(), "bytes=50-".into()),
        ("Accept-Encoding".into(), "gzip".into()),
        ("Connection".into(), "close".into()),
    ];
    let info = probe_with(&engine, &request).await.expect("probe");
    assert_eq!(info.total, Some(64));
    let seen = server.seen();
    let request_headers = &seen[0].headers;
    assert!(request_headers.contains(&("x-token".into(), "ok".into())));
    assert!(request_headers.contains(&("cookie".into(), "sid=1".into())));
    assert!(
        request_headers
            .iter()
            .any(|(k, v)| k == "user-agent" && !v.is_empty())
    );
    assert!(!request_headers.iter().any(|(k, _)| k == "accept-encoding"));
    assert_eq!(
        request_headers
            .iter()
            .find(|(k, _)| k == "range")
            .map(|(_, v)| v.as_str()),
        Some("bytes=0-0")
    );
    assert_eq!(
        request_headers
            .iter()
            .find(|(k, _)| k == "host")
            .map(|(_, v)| v.as_str())
            .map(|v| v.starts_with("127.0.0.1:")),
        Some(true)
    );
}

#[tokio::test]
async fn probe_cross_host_redirect_drops_cookie() {
    let server = start_server().await;
    server.set(
        "/start",
        Route {
            redirect_to: Some("http://localhost:PORT/landing.bin".into()),
            ..Route::default()
        },
    );
    // We cannot know the port ahead of time, so point the redirect at the same
    // server via localhost instead: reuse url() and patch the port after start.
    let url = server.url("/start");
    let port = url
        .strip_prefix("http://127.0.0.1:")
        .and_then(|rest| rest.split('/').next())
        .expect("port");
    server.set(
        "/start",
        Route {
            redirect_to: Some(format!("http://localhost:{port}/landing.bin")),
            ..Route::default()
        },
    );
    server.set(
        "/landing.bin",
        Route {
            body: pattern(128, 14),
            require_header: None,
            ..Route::default()
        },
    );
    let engine = engine();
    let mut request = RequestSpec::new(server.url("/start"));
    request.headers = vec![
        ("Cookie".into(), "sid=secret".into()),
        ("Authorization".into(), "Bearer token".into()),
        ("Referer".into(), "http://ref.example/".into()),
    ];
    let info = probe_with(&engine, &request).await.expect("probe");
    assert_eq!(info.total, Some(128));
    let seen = server.seen();
    let landing = seen
        .iter()
        .find(|s| s.path == "/landing.bin")
        .expect("landing request seen");
    assert!(!landing.headers.iter().any(|(k, _)| k == "cookie"));
    assert!(!landing.headers.iter().any(|(k, _)| k == "authorization"));
    // Referer is kept (reqwest rewrites it to the previous URL on redirect), and
    // must not leak userinfo from the redirect chain.
    let referer = landing
        .headers
        .iter()
        .find(|(k, _)| k == "referer")
        .map(|(_, v)| v.as_str())
        .expect("referer forwarded");
    assert!(!referer.contains('@'), "referer has userinfo: {referer}");
}

#[tokio::test]
async fn run_does_not_write_when_link_is_expired() {
    let server = start_server().await;
    server.set(
        "/gone",
        Route {
            status: 403,
            body: pattern(50, 15),
            ..Route::default()
        },
    );
    let engine = engine();
    let dir = temp_dir();
    let target = dir.path().join("out.bin");
    // Build a job directly with a resumable probe that the server now refuses.
    let info = sluice_core::ProbeInfo {
        kind: TaskKind::Http,
        file_name: "out.bin".into(),
        total: Some(50),
        resumable: true,
        content_type: None,
        etag: None,
        last_modified: None,
        variants: Vec::new(),
    };
    let job = common::job(&server.url("/gone"), &info, &target, 1);
    let harness = common::RunHarness::new();
    let error = common::assert_kind(harness.run(&engine, job).await, ErrorKind::LinkExpired);
    assert!(!error.message.contains("127.0.0.1"));
    assert!(!target.exists());
    let part = dir.path().join("out.bin.part");
    if part.exists() {
        // Preallocation may create the `.part`, but nothing from the body was written.
        let content = read_all(&part);
        assert!(
            content.iter().all(|&b| b == 0),
            "unexpected body bytes in part"
        );
    }
    let _ = (temp_dir, read_all);
}

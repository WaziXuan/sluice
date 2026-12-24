//! Links that lead to another address: which mirror delivers, and what it is told.

mod common;

use std::time::Duration;

use common::{RunHarness, assert_kind, engine, job, probe, read_all, start_server, temp_dir};
use sluice_core::{Engine, ErrorKind, RequestSpec};
use sluice_testserver::{Route, TestServer, pattern};

const MIB: usize = 1024 * 1024;

fn to(target: &str) -> Route {
    Route {
        redirect_to: Some(target.into()),
        ..Route::default()
    }
}

fn mirror(seed: usize, etag: &str) -> Route {
    Route {
        body: pattern(8 * MIB, seed as u64),
        bytes_per_sec: Some(2 * MIB as u64),
        headers: vec![("ETag".into(), format!("\"{etag}\""))],
        ..Route::default()
    }
}

fn asked(server: &TestServer, path: &str) -> usize {
    let seen = server.seen();
    let same = |s: &&sluice_testserver::Seen| s.path.split('?').next() == Some(path);
    seen.iter().filter(same).count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_mirror_delivers_the_whole_file() {
    let server = start_server().await;
    // The same bytes with a different ETag on each mirror.
    server.set("/m1", mirror(1, "one"));
    server.set("/m2", mirror(1, "two"));
    server.set("/f.bin", to("/m1"));
    let url = server.url("/f.bin");
    let engine = engine();
    let info = probe(&engine, &url).await.expect("probe");
    server.set("/f.bin", to("/m2"));
    let dir = temp_dir();
    let target = dir.path().join("f.bin");
    let outcome = RunHarness::new()
        .run(&engine, job(&url, &info, &target, 8))
        .await
        .expect("run");
    assert_eq!(read_all(&outcome.path), pattern(8 * MIB, 1).as_ref());
    assert_eq!(asked(&server, "/m2"), 0);
    assert_eq!(asked(&server, "/f.bin"), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_expired_address_is_renewed_by_the_link() {
    let server = start_server().await;
    let old = Route {
        drop_after: Some(MIB as u64 / 2),
        drop_times: 100,
        ..mirror(2, "same")
    };
    server.set("/old", old);
    server.set("/new", mirror(2, "same"));
    server.set("/f.bin", to("/old?sig=first-secret"));
    let url = server.url("/f.bin");
    let engine = engine();
    let info = probe(&engine, &url).await.expect("probe");
    // The signed address is never written down.
    assert!(!serde_json::to_string(&info).unwrap().contains("secret"));
    let dir = temp_dir();
    let target = dir.path().join("f.bin");
    let harness = RunHarness::new();
    let expire = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        server.set("/f.bin", to("/new?sig=second-secret"));
        server.set(
            "/old",
            Route {
                status: 403,
                ..Route::default()
            },
        );
    };
    let (outcome, ()) = tokio::join!(harness.run(&engine, job(&url, &info, &target, 8)), expire);
    assert_eq!(
        read_all(&outcome.expect("run").path),
        pattern(8 * MIB, 2).as_ref()
    );
    assert!(asked(&server, "/new") > 0);
    assert!(
        asked(&server, "/f.bin") <= 4,
        "{}",
        asked(&server, "/f.bin")
    );
    for saved in harness.sink.saves() {
        assert!(!saved.to_string().contains("secret"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn another_version_behind_the_link_is_never_mixed_in() {
    let server = start_server().await;
    server.set("/old", mirror(3, "v1"));
    server.set("/f.bin", to("/old"));
    let url = server.url("/f.bin");
    let engine = engine();
    let info = probe(&engine, &url).await.expect("probe");
    server.set(
        "/old",
        Route {
            status: 410,
            ..Route::default()
        },
    );
    server.set("/new", mirror(4, "v2"));
    server.set("/f.bin", to("/new"));
    let dir = temp_dir();
    let target = dir.path().join("f.bin");
    let harness = RunHarness::new();
    let outcome = harness.run(&engine, job(&url, &info, &target, 8)).await;
    assert_kind(outcome, ErrorKind::RemoteChanged);
    assert_eq!(harness.progress.borrow().done, 0);
    assert!(!target.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn private_headers_do_not_reach_another_host() {
    let server = start_server().await;
    server.set("/file.bin", mirror(5, "v1"));
    server.set("/near", to("/file.bin"));
    let far = common::host_url(&server, "/file.bin", "localhost");
    server.set("/far", to(&far));
    let private = ["cookie", "authorization", "x-token", "api-key"];
    for (path, same_host) in [("/near", true), ("/far", false)] {
        let mut request = RequestSpec::new(server.url(path));
        for name in private {
            request.headers.push((name.into(), "secret".into()));
        }
        request
            .headers
            .push(("Referer".into(), "http://r.test/".into()));
        request
            .headers
            .push(("X-Requested-With".into(), "app".into()));
        let engine = engine();
        let info = engine.probe(&request).await.expect("probe");
        let dir = temp_dir();
        let mut job = job(&request.url, &info, &dir.path().join("f.bin"), 4);
        job.request = request;
        let before = server.seen().len();
        let harness = RunHarness::new();
        harness.run(&engine, job).await.expect("run");
        let seen = server.seen();
        // The probe is the last one before the run.
        for request in seen[before - 1..].iter().filter(|s| s.path == "/file.bin") {
            let has = |name: &str| request.headers.iter().any(|(k, _)| k == name);
            for name in private {
                assert_eq!(has(name), same_host, "{path}: {name}");
            }
            assert!(has("referer") && has("x-requested-with") && has("user-agent"));
        }
        assert!(asked(&server, path) == 1);
    }
}

#[tokio::test]
async fn endless_redirects_end() {
    let server = start_server().await;
    server.set("/loop", to("/loop"));
    let error = probe(&engine(), &server.url("/loop"))
        .await
        .expect_err("loop");
    assert_eq!(error.kind, ErrorKind::InvalidInput);
    assert_eq!(asked(&server, "/loop"), 11);
}

//! Kept out of `factory.rs`, which the end-to-end tests include as well.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::time::{Duration, Instant};

use sluice_core::{Engine, ErrorKind, ProxySetting, RequestSpec, Settings, TaskKind};
use sluice_testserver::{Route, TestServer};
use tokio_util::sync::CancellationToken;

use crate::factory::{engine_factory, engines};

/// Instead of the seconds a user may wait.
const PATIENCE: Duration = Duration::from_millis(600);

/// The engines while nothing may go around the proxy at `port`.
fn strict(port: u16) -> Vec<Arc<dyn Engine>> {
    let settings = Settings {
        proxy: ProxySetting::Manual {
            url: format!("http://127.0.0.1:{port}"),
        },
        proxy_fallback: false,
        ..Settings::default()
    };
    engines(&settings, None.into(), PATIENCE).expect("engines")
}

fn listen(port: u16) -> TcpListener {
    TcpListener::bind(("127.0.0.1", port)).expect("listen")
}

fn port_of(listener: &TcpListener) -> u16 {
    listener.local_addr().expect("address").port()
}

#[test]
fn factory_makes_both_engines_for_every_proxy() {
    for proxy in [
        ProxySetting::None,
        ProxySetting::System,
        ProxySetting::Manual {
            url: "http://127.0.0.1:7890".into(),
        },
    ] {
        let settings = Settings {
            proxy,
            ..Settings::default()
        };
        let engines = engine_factory(None)(&settings).expect("build");
        let kinds: Vec<TaskKind> = engines.iter().map(|e| e.kind()).collect();
        assert_eq!(kinds, vec![TaskKind::Http, TaskKind::Hls]);
    }
}

#[test]
fn bad_proxy_is_reported_not_panicked() {
    let settings = Settings {
        proxy: ProxySetting::Manual {
            url: "not a proxy".into(),
        },
        ..Settings::default()
    };
    let err = engine_factory(None)(&settings).err().expect("error");
    assert!(!err.message.contains("not a proxy"), "{}", err.message);
}

#[tokio::test]
async fn without_the_fallback_nothing_goes_around_the_proxy() {
    let server = TestServer::start().await;
    server.set("/file", Route::default());
    let request = RequestSpec::new(server.url("/file"));
    // A port nobody listens on.
    let port = port_of(&listen(0));
    let settings = Settings {
        proxy: ProxySetting::Manual {
            url: format!("http://127.0.0.1:{port}"),
        },
        ..Settings::default()
    };
    let before = engine_factory(None)(&settings).unwrap();
    assert!(before[0].probe(&request).await.is_ok());
    let asked = server.seen().len();

    let strict = strict(port);
    let start = Instant::now();
    let (file, list) = tokio::join!(strict[0].probe(&request), strict[1].probe(&request));
    assert!(start.elapsed() >= PATIENCE, "it may still be starting");
    for e in [file.unwrap_err(), list.unwrap_err()] {
        assert!(e.message.contains("代理"), "{}", e.message);
        assert!(e.retryable());
    }

    // A new link is explained like any other, not answered with "cannot change it".
    let (state, cancel) = (serde_json::json!({}), CancellationToken::new());
    let engine = &strict[1];
    let e = engine.preflight_relink(&request, None, &state, &cancel);
    let e = e.await.unwrap_err();
    assert!(e.message.contains("代理"), "{}", e.message);

    // The link of the sound is held to it too.
    let mut pair = request.clone();
    let sound = RequestSpec::new("ftp://127.0.0.1/sound");
    pair.sound = Some(sluice_core::Sound::From(Box::new(sound)));
    assert!(strict[0].probe(&pair).await.is_err());
    let ftp = RequestSpec::new("FTP://127.0.0.1:9/x");
    let e = strict[0].probe(&ftp).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::InvalidInput);
    assert_eq!(server.seen().len(), asked, "the server was asked directly");
}

/// The proxy ends just after it was seen: the engines then try by themselves for a while.
#[tokio::test]
async fn the_engines_themselves_never_ask_the_server_directly() {
    let server = TestServer::start().await;
    server.set("/file", Route::default());
    let request = RequestSpec::new(server.url("/file"));
    let proxy = listen(0);
    let strict = strict(port_of(&proxy));
    // Lets every engine through once.
    let seen = std::thread::spawn(move || (proxy.accept().is_ok(), proxy.accept().is_ok()));
    let tries = Duration::from_millis(1500);
    let (file, list) = tokio::join!(
        tokio::time::timeout(tries, strict[0].probe(&request)),
        tokio::time::timeout(tries, strict[1].probe(&request)),
    );
    assert_eq!(seen.join().unwrap(), (true, true));
    assert!(!matches!(file, Ok(Ok(_))) && !matches!(list, Ok(Ok(_))));
    assert!(server.seen().is_empty(), "the server was asked directly");
}

#[tokio::test]
async fn a_proxy_that_starts_a_moment_later_is_waited_for() {
    let port = port_of(&listen(0));
    let settings = Settings {
        proxy: ProxySetting::Manual {
            url: format!("http://127.0.0.1:{port}"),
        },
        proxy_fallback: false,
        ..Settings::default()
    };
    let strict = engine_factory(None)(&settings).unwrap();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(1));
        for stream in listen(port).incoming().flatten() {
            answer(stream);
        }
    });
    let request = RequestSpec::new("http://127.0.0.1:9/file");
    let info = strict[0].probe(&request).await.expect("through the proxy");
    assert_eq!(info.total, Some(4));
}

fn answer(mut stream: std::net::TcpStream) {
    let mut head = [0; 4096];
    // Nothing comes from somebody who only looks whether the proxy is there.
    if stream.read(&mut head).unwrap_or(0) > 0 {
        let reply = "HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nfile";
        let _ = stream.write_all(reply.as_bytes());
    }
}

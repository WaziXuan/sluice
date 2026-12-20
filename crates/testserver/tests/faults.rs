//! Misbehaviour knobs: failures, aborts, stalls, redirects, required headers, throttling.

mod common;

use std::{
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use common::{Client, addr_of};
use sluice_testserver::{Route, TestServer, pattern};

#[test]
fn fail_first_and_fail_status_then_success() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let server = runtime.block_on(TestServer::start());
    let body = pattern(64, 100);
    server.set(
        "/flaky",
        Route {
            body: body.clone(),
            fail_first: 2,
            fail_status: 429,
            ..Route::default()
        },
    );
    let mut client = Client::connect(&server);
    for attempt in 0..2 {
        client.send("GET", "/flaky", &[]);
        let response = client.read_response("GET");
        assert_eq!(response.status, 429, "attempt {attempt}");
    }
    client.send("GET", "/flaky", &[]);
    let response = client.read_response("GET");
    assert_eq!(response.status, 200);
    assert_eq!(response.body, body.as_ref());
}

#[test]
fn fail_first_not_counted_when_zero() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let server = runtime.block_on(TestServer::start());
    server.set(
        "/ok",
        Route {
            body: pattern(8, 101),
            fail_first: 0,
            fail_status: 500,
            ..Route::default()
        },
    );
    let mut client = Client::connect(&server);
    client.send("GET", "/ok", &[]);
    assert_eq!(client.read_response("GET").status, 200);
}

#[test]
fn fail_first_counts_before_drop_times() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let server = runtime.block_on(TestServer::start());
    let body = pattern(1000, 102);
    server.set(
        "/both",
        Route {
            body: body.clone(),
            fail_first: 1,
            fail_status: 429,
            drop_after: Some(10),
            drop_times: 1,
            ..Route::default()
        },
    );
    // First request fails; it must not use the single drop slot.
    let mut client = Client::connect(&server);
    client.send("GET", "/both", &[]);
    assert_eq!(client.read_response("GET").status, 429);
    drop(client);

    // Second request is the dropped one: headers, ten bytes, then reset.
    let mut client = Client::connect(&server);
    client.send("GET", "/both", &[]);
    let head = client.read_head();
    assert_eq!(head.status, 200);
    assert_eq!(head.header("Content-Length"), Some("1000"));
    let (received, err) = client.read_until_close();
    assert!(
        received.len() <= 10,
        "received {} bytes after drop_after=10",
        received.len()
    );
    let err = err.expect("dropped response must end with a socket error");
    assert!(
        matches!(
            err.kind(),
            std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
        ),
        "expected reset, got {:?}",
        err.kind()
    );
    drop(client);

    // Third request succeeds in full.
    let mut client = Client::connect(&server);
    client.send("GET", "/both", &[]);
    let response = client.read_response("GET");
    assert_eq!(response.status, 200);
    assert_eq!(response.body, body.as_ref());
}

#[test]
fn drop_after_without_drop_times_never_drops() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let server = runtime.block_on(TestServer::start());
    let body = pattern(500, 103);
    server.set(
        "/fine",
        Route {
            body: body.clone(),
            drop_after: Some(10),
            drop_times: 0,
            ..Route::default()
        },
    );
    let mut client = Client::connect(&server);
    client.send("GET", "/fine", &[]);
    let response = client.read_response("GET");
    assert_eq!(response.status, 200);
    assert_eq!(response.body, body.as_ref());
    // And the connection can be reused.
    client.send("GET", "/fine", &[]);
    assert_eq!(client.read_response("GET").body, body.as_ref());
}

#[test]
fn drop_after_cuts_the_body_and_resets() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let server = runtime.block_on(TestServer::start());
    let body = pattern(200_000, 104);
    server.set(
        "/cut",
        Route {
            body: body.clone(),
            drop_after: Some(4096),
            drop_times: 1,
            ..Route::default()
        },
    );
    let mut client = Client::connect(&server);
    client.send("GET", "/cut", &[]);
    let head = client.read_head();
    assert_eq!(head.status, 200);
    assert_eq!(head.header("Content-Length"), Some("200000"));
    let (received, err) = client.read_until_close();
    assert!(
        received.len() <= 4096,
        "received {} bytes after drop_after=4096",
        received.len()
    );
    assert!(
        received.len() <= body.len(),
        "cannot receive more than the body"
    );
    let err = err.expect("must abort the TCP connection, not finish normally");
    assert!(
        matches!(
            err.kind(),
            std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
        ),
        "expected reset, got {:?}",
        err.kind()
    );
}

#[test]
fn drop_after_zero_resets_after_headers() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let server = runtime.block_on(TestServer::start());
    server.set(
        "/cut0",
        Route {
            body: pattern(4096, 105),
            drop_after: Some(0),
            drop_times: 1,
            ..Route::default()
        },
    );
    let mut client = Client::connect(&server);
    client.send("GET", "/cut0", &[]);
    let head = client.read_head();
    assert_eq!(head.status, 200);
    let (received, err) = client.read_until_close();
    assert!(received.is_empty(), "drop_after=0 must send no body bytes");
    let err = err.expect("must reset after headers");
    assert!(
        matches!(
            err.kind(),
            std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
        ),
        "expected reset, got {:?}",
        err.kind()
    );
}

#[test]
fn drop_after_with_chunked_encoding_resets() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let server = runtime.block_on(TestServer::start());
    server.set(
        "/chunked-cut",
        Route {
            body: pattern(100_000, 106),
            send_length: false,
            drop_after: Some(100),
            drop_times: 1,
            ..Route::default()
        },
    );
    let mut client = Client::connect(&server);
    client.send("GET", "/chunked-cut", &[]);
    let head = client.read_head();
    assert_eq!(head.status, 200);
    assert_eq!(head.header("Transfer-Encoding"), Some("chunked"));
    let (received, err) = client.read_until_close();
    assert!(!received.is_empty());
    assert!(received.len() < 100_000);
    let err = err.expect("chunked drop must reset");
    assert!(
        matches!(
            err.kind(),
            std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
        ),
        "expected reset, got {:?}",
        err.kind()
    );
}

#[test]
fn stall_sends_headers_then_waits_before_body() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let server = runtime.block_on(TestServer::start());
    let body = pattern(32, 107);
    let stall = Duration::from_millis(500);
    server.set(
        "/slow-start",
        Route {
            body: body.clone(),
            stall: Some(stall),
            ..Route::default()
        },
    );
    let mut client = Client::connect(&server);
    let started = Instant::now();
    client.send("GET", "/slow-start", &[]);
    let head = client.read_head();
    let head_at = started.elapsed();
    assert_eq!(head.status, 200);
    assert_eq!(head.header("Content-Length"), Some("32"));
    assert!(
        head_at < stall,
        "headers should arrive before the stall ends ({head_at:?})"
    );
    let received = client.read_body(&head, "GET");
    let done_at = started.elapsed();
    assert_eq!(received, body.as_ref());
    assert!(
        done_at >= stall,
        "body must wait for the stall ({done_at:?})"
    );
}

#[test]
fn redirect_to_returns_302_with_location() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let server = runtime.block_on(TestServer::start());
    server.set(
        "/old",
        Route {
            redirect_to: Some("/new".into()),
            ..Route::default()
        },
    );
    server.set(
        "/new",
        Route {
            body: pattern(3, 108),
            ..Route::default()
        },
    );
    server.set(
        "/moved",
        Route {
            status: 301,
            redirect_to: Some("http://example.invalid/elsewhere".into()),
            ..Route::default()
        },
    );
    let mut client = Client::connect(&server);
    client.send("GET", "/old", &[]);
    let response = client.read_response("GET");
    assert_eq!(response.status, 302);
    assert_eq!(response.header("Location"), Some("/new"));
    // A redirect may point elsewhere; it must not be followed by the server itself.
    client.send("GET", "/new", &[]);
    assert_eq!(
        client.read_response("GET").body.as_slice(),
        pattern(3, 108).as_ref()
    );
    // A 3xx status in the route is kept as the redirect status.
    client.send("GET", "/moved", &[]);
    let response = client.read_response("GET");
    assert_eq!(response.status, 301);
    assert_eq!(
        response.header("Location"),
        Some("http://example.invalid/elsewhere")
    );
}

#[test]
fn require_header_rejects_missing_or_wrong_value() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let server = runtime.block_on(TestServer::start());
    let body = pattern(20, 109);
    server.set(
        "/private",
        Route {
            body: body.clone(),
            require_header: Some(("X-Auth".into(), "secret".into())),
            ..Route::default()
        },
    );
    let mut client = Client::connect(&server);
    client.send("GET", "/private", &[]);
    assert_eq!(client.read_response("GET").status, 403);
    client.send("GET", "/private", &[("X-Auth", "wrong")]);
    assert_eq!(client.read_response("GET").status, 403);
    client.send("GET", "/private", &[("x-auth", "secret")]);
    let response = client.read_response("GET");
    assert_eq!(response.status, 200);
    assert_eq!(response.body, body.as_ref());
    // The rejected requests stay on the same keep-alive connection.
    let seen = server.seen();
    assert_eq!(seen.len(), 3);
    assert_eq!(seen[0].method, "GET");
}

#[test]
fn max_parallel_rejects_extra_requests_with_503() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let server = runtime.block_on(TestServer::start());
    let body = pattern(16, 110);
    server.set(
        "/limit",
        Route {
            body: body.clone(),
            max_parallel: Some(1),
            stall: Some(Duration::from_millis(500)),
            ..Route::default()
        },
    );
    let (head_tx, head_rx) = mpsc::channel();
    let address = addr_of(&server);
    let first = thread::spawn(move || {
        let mut client = Client::connect_addr(address);
        client.send("GET", "/limit", &[]);
        let head = client.read_head();
        head_tx.send(()).expect("signal head");
        let received = client.read_body(&head, "GET");
        (head.status, received)
    });
    head_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("first head");
    // While the first response is stalled in the body phase, a second request is over the limit.
    let mut second = Client::connect(&server);
    second.send("GET", "/limit", &[]);
    let rejected = second.read_response("GET");
    assert_eq!(rejected.status, 503);
    // Once the slot frees up, the route works again.
    let (first_status, first_body) = first.join().expect("first thread");
    assert_eq!(first_status, 200);
    assert_eq!(first_body, body.as_ref());
    let mut third = Client::connect(&server);
    third.send("GET", "/limit", &[]);
    assert_eq!(third.read_response("GET").status, 200);
}

#[test]
fn max_parallel_allows_requests_up_to_the_limit() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let server = runtime.block_on(TestServer::start());
    let body = pattern(16, 111);
    server.set(
        "/limit2",
        Route {
            body: body.clone(),
            max_parallel: Some(2),
            stall: Some(Duration::from_millis(400)),
            ..Route::default()
        },
    );
    let (head_tx, head_rx) = mpsc::channel();
    let address = addr_of(&server);
    let mut handles = Vec::new();
    for _ in 0..2 {
        let head_tx = head_tx.clone();
        handles.push(thread::spawn(move || {
            let mut client = Client::connect_addr(address);
            client.send("GET", "/limit2", &[]);
            let head = client.read_head();
            head_tx.send(()).expect("signal head");
            let received = client.read_body(&head, "GET");
            (head.status, received)
        }));
    }
    for _ in 0..2 {
        head_rx.recv_timeout(Duration::from_secs(5)).expect("head");
    }
    assert_eq!(server.peak_parallel("/limit2"), 2);
    let mut third = Client::connect(&server);
    third.send("GET", "/limit2", &[]);
    assert_eq!(third.read_response("GET").status, 503);
    for handle in handles {
        let (status, received) = handle.join().expect("client thread");
        assert_eq!(status, 200);
        assert_eq!(received, body.as_ref());
    }
}

#[test]
fn peak_parallel_counts_requests_sending_body() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let server = runtime.block_on(TestServer::start());
    let body = pattern(16, 112);
    server.set(
        "/parallel",
        Route {
            body: body.clone(),
            stall: Some(Duration::from_millis(500)),
            ..Route::default()
        },
    );
    let (head_tx, head_rx) = mpsc::channel();
    let address = addr_of(&server);
    let mut handles = Vec::new();
    for _ in 0..3 {
        let head_tx = head_tx.clone();
        handles.push(thread::spawn(move || {
            let mut client = Client::connect_addr(address);
            client.send("GET", "/parallel", &[]);
            let head = client.read_head();
            head_tx.send(()).expect("signal head");
            client.read_body(&head, "GET")
        }));
    }
    for _ in 0..3 {
        head_rx.recv_timeout(Duration::from_secs(5)).expect("head");
    }
    assert_eq!(server.peak_parallel("/parallel"), 3);
    for handle in handles {
        assert_eq!(handle.join().expect("client thread"), body.as_ref());
    }
    // The peak is a high-water mark and stays after the requests finish.
    assert_eq!(server.peak_parallel("/parallel"), 3);
    // A route that was never used reports zero.
    assert_eq!(server.peak_parallel("/unused"), 0);
}

#[test]
fn bytes_per_sec_throttles_each_connection() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let server = runtime.block_on(TestServer::start());
    let body = pattern(24 * 1024, 113);
    server.set(
        "/throttled",
        Route {
            body: body.clone(),
            bytes_per_sec: Some(32 * 1024),
            ..Route::default()
        },
    );
    let mut client = Client::connect(&server);
    let started = Instant::now();
    client.send("GET", "/throttled", &[]);
    let response = client.read_response("GET");
    let elapsed = started.elapsed();
    assert_eq!(response.body, body.as_ref());
    assert!(
        elapsed >= Duration::from_millis(400),
        "throttled transfer returned too fast: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "throttled transfer took too long: {elapsed:?}"
    );
}

#[test]
fn bytes_per_sec_is_aper_connection_budget() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let server = runtime.block_on(TestServer::start());
    let body = pattern(24 * 1024, 114);
    server.set(
        "/throttled-pair",
        Route {
            body: body.clone(),
            bytes_per_sec: Some(32 * 1024),
            ..Route::default()
        },
    );
    let address = addr_of(&server);
    let started = Instant::now();
    let mut handles = Vec::new();
    for _ in 0..2 {
        let body = body.clone();
        handles.push(thread::spawn(move || {
            let mut client = Client::connect_addr(address);
            client.send("GET", "/throttled-pair", &[]);
            let response = client.read_response("GET");
            assert_eq!(response.body, body.as_ref());
        }));
    }
    for handle in handles {
        handle.join().expect("client thread");
    }
    let elapsed = started.elapsed();
    // If the budget were shared, two 24 KiB bodies at 32 KiB/s would take ~1.4 s.
    assert!(
        elapsed < Duration::from_millis(1150),
        "two connections seem to share one budget: {elapsed:?}"
    );
}

#[test]
fn bytes_per_sec_throttles_chunked_body() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let server = runtime.block_on(TestServer::start());
    let body = pattern(24 * 1024, 115);
    server.set(
        "/throttled-chunked",
        Route {
            body: body.clone(),
            send_length: false,
            bytes_per_sec: Some(32 * 1024),
            ..Route::default()
        },
    );
    let mut client = Client::connect(&server);
    let started = Instant::now();
    client.send("GET", "/throttled-chunked", &[]);
    let response = client.read_response("GET");
    let elapsed = started.elapsed();
    assert_eq!(response.body, body.as_ref());
    assert!(
        elapsed >= Duration::from_millis(400),
        "chunked throttled transfer returned too fast: {elapsed:?}"
    );
}

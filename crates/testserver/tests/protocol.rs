//! Protocol behavior: methods, keep-alive, 404, ranges, If-Range, headers, status.

mod common;

use common::{Client, addr_of};
use sluice_testserver::{Route, TestServer, pattern};
use std::{net::TcpStream, time::Duration};

#[tokio::test]
async fn get_returns_configured_status_and_body() {
    let server = TestServer::start().await;
    let body = pattern(1000, 1);
    server.set(
        "/file",
        Route {
            body: body.clone(),
            headers: vec![("X-Custom".into(), "yes".into())],
            ..Route::default()
        },
    );
    let mut client = Client::connect(&server);
    client.send("GET", "/file", &[]);
    let response = client.read_response("GET");
    assert_eq!(response.status, 200);
    assert_eq!(response.body, body.as_ref());
    assert_eq!(response.header("X-Custom"), Some("yes"));
    assert_eq!(response.header("Content-Length"), Some("1000"));
    assert_eq!(
        response.header("Content-Type"),
        Some("application/octet-stream")
    );
}

#[tokio::test]
async fn get_custom_status_and_header() {
    let server = TestServer::start().await;
    server.set(
        "/file",
        Route {
            body: pattern(10, 2),
            status: 201,
            headers: vec![("Content-Type".into(), "text/plain".into())],
            ..Route::default()
        },
    );
    let mut client = Client::connect(&server);
    client.send("GET", "/file", &[]);
    let response = client.read_response("GET");
    assert_eq!(response.status, 201);
    assert_eq!(response.header("Content-Type"), Some("text/plain"));
}

#[tokio::test]
async fn head_has_headers_without_body() {
    let server = TestServer::start().await;
    let body = pattern(500, 3);
    server.set(
        "/file",
        Route {
            body: body.clone(),
            ..Route::default()
        },
    );
    let mut client = Client::connect(&server);
    client.send("HEAD", "/file", &[]);
    let response = client.read_response("HEAD");
    assert_eq!(response.status, 200);
    assert_eq!(response.header("Content-Length"), Some("500"));
    assert!(response.body.is_empty());
    // The next response on the same connection proves nothing extra was sent for HEAD.
    client.send("GET", "/file", &[]);
    let next = client.read_response("GET");
    assert_eq!(next.body, body.as_ref());
}

#[tokio::test]
async fn head_with_range_has_partial_headers_and_no_body() {
    let server = TestServer::start().await;
    let body = pattern(100, 4);
    server.set(
        "/file",
        Route {
            body: body.clone(),
            ..Route::default()
        },
    );
    let mut client = Client::connect(&server);
    client.send("HEAD", "/file", &[("Range", "bytes=10-19")]);
    let response = client.read_response("HEAD");
    assert_eq!(response.status, 206);
    assert_eq!(response.header("Content-Range"), Some("bytes 10-19/100"));
    assert_eq!(response.header("Content-Length"), Some("10"));
    assert!(response.body.is_empty());
    client.send("GET", "/file", &[("Range", "bytes=10-19")]);
    let next = client.read_response("GET");
    assert_eq!(next.body, body[10..=19].to_vec());
}

#[tokio::test]
async fn keep_alive_serves_several_requests_on_one_connection() {
    let server = TestServer::start().await;
    let body = pattern(20, 5);
    server.set(
        "/a",
        Route {
            body: body.clone(),
            ..Route::default()
        },
    );
    server.set(
        "/b",
        Route {
            body: pattern(5, 6),
            ..Route::default()
        },
    );
    let mut client = Client::connect(&server);
    client.send("GET", "/a", &[]);
    assert_eq!(client.read_response("GET").body, body.as_ref());
    client.send("GET", "/b", &[]);
    assert_eq!(client.read_response("GET").body.len(), 5);
    assert_eq!(server.seen().len(), 2);
}

#[tokio::test]
async fn connection_close_is_honoured() {
    let server = TestServer::start().await;
    server.set(
        "/a",
        Route {
            body: pattern(5, 7),
            ..Route::default()
        },
    );
    let mut client = Client::connect(&server);
    client.send("GET", "/a", &[("Connection", "close")]);
    assert_eq!(
        client.read_response("GET").header("Connection"),
        Some("close")
    );
    let (_, err) = client.read_until_close();
    assert!(err.is_none(), "closing should be clean: {err:?}");
}

#[tokio::test]
async fn unknown_path_is_404() {
    let server = TestServer::start().await;
    let mut client = Client::connect(&server);
    client.send("GET", "/missing", &[]);
    let response = client.read_response("GET");
    assert_eq!(response.status, 404);
    client.send("HEAD", "/missing", &[]);
    let head = client.read_response("HEAD");
    assert_eq!(head.status, 404);
    assert!(head.body.is_empty());
    // 404 must keep the connection usable.
    client.send("GET", "/missing", &[]);
    assert_eq!(client.read_response("GET").status, 404);
}

#[tokio::test]
async fn unsupported_method_is_rejected() {
    let server = TestServer::start().await;
    server.set(
        "/a",
        Route {
            body: pattern(5, 8),
            ..Route::default()
        },
    );
    let mut client = Client::connect(&server);
    client.send("POST", "/a", &[]);
    let response = client.read_response("POST");
    assert_eq!(response.status, 405);
    assert_eq!(response.header("Allow"), Some("GET, HEAD"));
    assert_eq!(response.header("Connection"), Some("close"));
    let (_, err) = client.read_until_close();
    assert!(err.is_none());
}

#[tokio::test]
async fn query_string_matches_bare_route() {
    let server = TestServer::start().await;
    let body = pattern(12, 9);
    server.set(
        "/file",
        Route {
            body: body.clone(),
            ..Route::default()
        },
    );
    let mut client = Client::connect(&server);
    client.send("GET", "/file?token=abc", &[]);
    let response = client.read_response("GET");
    assert_eq!(response.status, 200);
    assert_eq!(response.body, body.as_ref());
    assert_eq!(server.seen()[0].path, "/file?token=abc");
}

#[tokio::test]
async fn range_forms_return_206_with_content_range() {
    let server = TestServer::start().await;
    let body = pattern(100, 10);
    server.set(
        "/file",
        Route {
            body: body.clone(),
            ..Route::default()
        },
    );
    let mut client = Client::connect(&server);

    client.send("GET", "/file", &[("Range", "bytes=10-19")]);
    let response = client.read_response("GET");
    assert_eq!(response.status, 206);
    assert_eq!(response.header("Content-Range"), Some("bytes 10-19/100"));
    assert_eq!(response.header("Content-Length"), Some("10"));
    assert_eq!(response.body, body[10..=19].to_vec());

    client.send("GET", "/file", &[("Range", "bytes=90-")]);
    let response = client.read_response("GET");
    assert_eq!(response.status, 206);
    assert_eq!(response.header("Content-Range"), Some("bytes 90-99/100"));
    assert_eq!(response.body, body[90..].to_vec());

    client.send("GET", "/file", &[("Range", "bytes=-10")]);
    let response = client.read_response("GET");
    assert_eq!(response.status, 206);
    assert_eq!(response.header("Content-Range"), Some("bytes 90-99/100"));
    assert_eq!(response.body, body[90..].to_vec());

    // Suffix larger than the body clamps to the whole body.
    client.send("GET", "/file", &[("Range", "bytes=-500")]);
    let response = client.read_response("GET");
    assert_eq!(response.status, 206);
    assert_eq!(response.header("Content-Range"), Some("bytes 0-99/100"));
    assert_eq!(response.body, body.as_ref());

    // End past the last byte is clamped.
    client.send("GET", "/file", &[("Range", "bytes=95-1000")]);
    let response = client.read_response("GET");
    assert_eq!(response.status, 206);
    assert_eq!(response.header("Content-Range"), Some("bytes 95-99/100"));
    assert_eq!(response.body, body[95..].to_vec());
}

#[tokio::test]
async fn out_of_bounds_range_is_416() {
    let server = TestServer::start().await;
    let body = pattern(100, 11);
    server.set(
        "/file",
        Route {
            body: body.clone(),
            ..Route::default()
        },
    );
    let mut client = Client::connect(&server);
    for range in ["bytes=100-", "bytes=100-200", "bytes=200-300", "bytes=-0"] {
        client.send("GET", "/file", &[("Range", range)]);
        let response = client.read_response("GET");
        assert_eq!(response.status, 416, "range {range}");
        assert_eq!(
            response.header("Content-Range"),
            Some("bytes */100"),
            "range {range}"
        );
    }
    // 416 must keep the connection usable.
    client.send("GET", "/file", &[]);
    assert_eq!(client.read_response("GET").status, 200);
}

#[tokio::test]
async fn empty_body_range_is_416() {
    let server = TestServer::start().await;
    server.set("/empty", Route::default());
    let mut client = Client::connect(&server);
    client.send("GET", "/empty", &[("Range", "bytes=0-")]);
    let response = client.read_response("GET");
    assert_eq!(response.status, 416);
    assert_eq!(response.header("Content-Range"), Some("bytes */0"));
}

#[tokio::test]
async fn malformed_range_returns_full_body() {
    let server = TestServer::start().await;
    let body = pattern(50, 12);
    server.set(
        "/file",
        Route {
            body: body.clone(),
            ..Route::default()
        },
    );
    let mut client = Client::connect(&server);
    for range in ["bytes=20-10", "bytes=abc", "items=0-5", "bytes=0-1,5-6"] {
        client.send("GET", "/file", &[("Range", range)]);
        let response = client.read_response("GET");
        assert_eq!(response.status, 200, "range {range}");
        assert_eq!(response.body, body.as_ref(), "range {range}");
    }
}

#[tokio::test]
async fn ranges_false_ignores_range() {
    let server = TestServer::start().await;
    let body = pattern(100, 13);
    server.set(
        "/file",
        Route {
            body: body.clone(),
            ranges: false,
            ..Route::default()
        },
    );
    let mut client = Client::connect(&server);
    client.send("GET", "/file", &[("Range", "bytes=10-19")]);
    let response = client.read_response("GET");
    assert_eq!(response.status, 200);
    assert_eq!(response.header("Accept-Ranges"), Some("none"));
    assert_eq!(response.header("Content-Range"), None);
    assert_eq!(response.body, body.as_ref());
}

#[tokio::test]
async fn if_range_matching_etag_gets_206() {
    let server = TestServer::start().await;
    let body = pattern(100, 14);
    server.set(
        "/file",
        Route {
            body: body.clone(),
            headers: vec![("ETag".into(), "\"v1\"".into())],
            ..Route::default()
        },
    );
    let mut client = Client::connect(&server);
    client.send(
        "GET",
        "/file",
        &[("Range", "bytes=10-19"), ("If-Range", "\"v1\"")],
    );
    let response = client.read_response("GET");
    assert_eq!(response.status, 206);
    assert_eq!(response.header("Content-Range"), Some("bytes 10-19/100"));
    assert_eq!(response.header("ETag"), Some("\"v1\""));
    assert_eq!(response.body, body[10..=19].to_vec());
}

#[tokio::test]
async fn if_range_mismatched_etag_gets_200_full_body() {
    let server = TestServer::start().await;
    let body = pattern(100, 15);
    server.set(
        "/file",
        Route {
            body: body.clone(),
            headers: vec![("ETag".into(), "\"v2\"".into())],
            ..Route::default()
        },
    );
    let mut client = Client::connect(&server);
    client.send(
        "GET",
        "/file",
        &[("Range", "bytes=10-19"), ("If-Range", "\"v1\"")],
    );
    let response = client.read_response("GET");
    assert_eq!(response.status, 200);
    assert_eq!(response.header("Content-Range"), None);
    assert_eq!(response.body, body.as_ref());
}

#[tokio::test]
async fn if_range_without_etag_is_ignored() {
    let server = TestServer::start().await;
    let body = pattern(100, 16);
    server.set(
        "/file",
        Route {
            body: body.clone(),
            ..Route::default()
        },
    );
    let mut client = Client::connect(&server);
    client.send(
        "GET",
        "/file",
        &[("Range", "bytes=10-19"), ("If-Range", "\"v1\"")],
    );
    let response = client.read_response("GET");
    assert_eq!(response.status, 206);
    assert_eq!(response.body, body[10..=19].to_vec());
}

#[tokio::test]
async fn send_length_false_uses_chunked_encoding() {
    let server = TestServer::start().await;
    let body = pattern(40000, 17);
    server.set(
        "/file",
        Route {
            body: body.clone(),
            send_length: false,
            ..Route::default()
        },
    );
    let mut client = Client::connect(&server);
    client.send("GET", "/file", &[]);
    let head = client.read_head();
    assert_eq!(head.status, 200);
    assert_eq!(head.header("Transfer-Encoding"), Some("chunked"));
    assert_eq!(head.header("Content-Length"), None);
    let received = client.read_body(&head, "GET");
    assert_eq!(received, body.as_ref());
    // Chunked keep-alive must still work.
    client.send("GET", "/file", &[]);
    let head = client.read_head();
    assert_eq!(client.read_body(&head, "GET"), body.as_ref());
}

#[tokio::test]
async fn chunked_out_of_bounds_range_is_416() {
    let server = TestServer::start().await;
    server.set(
        "/file",
        Route {
            body: pattern(10, 18),
            send_length: false,
            ..Route::default()
        },
    );
    let mut client = Client::connect(&server);
    client.send("GET", "/file", &[("Range", "bytes=50-")]);
    assert_eq!(client.read_response("GET").status, 416);
}

#[tokio::test]
async fn status_field_overrides_default() {
    let server = TestServer::start().await;
    server.set(
        "/teapot",
        Route {
            status: 418,
            body: pattern(3, 19),
            ..Route::default()
        },
    );
    let mut client = Client::connect(&server);
    client.send("GET", "/teapot", &[]);
    let response = client.read_response("GET");
    assert_eq!(response.status, 418);
    assert_eq!(response.body.len(), 3);
}

#[tokio::test]
async fn url_uses_bound_port_and_path() {
    let server = TestServer::start().await;
    let url = server.url("/x");
    assert!(url.starts_with("http://127.0.0.1:"), "{url}");
    assert!(url.ends_with("/x"), "{url}");
    assert_ne!(addr_of(&server).port(), 0);
}

#[tokio::test]
async fn seen_records_requests_in_arrival_order() {
    let server = TestServer::start().await;
    server.set(
        "/a",
        Route {
            body: pattern(1, 20),
            ..Route::default()
        },
    );
    server.set(
        "/b",
        Route {
            body: pattern(1, 21),
            ..Route::default()
        },
    );
    let mut client = Client::connect(&server);
    client.send("GET", "/a", &[("X-Token", "one")]);
    client.read_response("GET");
    client.send("HEAD", "/b", &[]);
    client.read_response("HEAD");
    let seen = server.seen();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].method, "GET");
    assert_eq!(seen[0].path, "/a");
    assert!(
        seen[0]
            .headers
            .iter()
            .any(|(name, value)| name == "x-token" && value == "one")
    );
    assert!(seen[0].headers.iter().any(|(name, _)| name == "host"));
    assert_eq!(seen[1].method, "HEAD");
    assert_eq!(seen[1].path, "/b");
}

#[tokio::test]
async fn set_replaces_route_and_resets_counters() {
    let server = TestServer::start().await;
    server.set(
        "/file",
        Route {
            body: pattern(10, 22),
            fail_first: 1,
            fail_status: 500,
            ..Route::default()
        },
    );
    let mut client = Client::connect(&server);
    client.send("GET", "/file", &[]);
    assert_eq!(client.read_response("GET").status, 500);
    client.send("GET", "/file", &[]);
    assert_eq!(client.read_response("GET").status, 200);

    server.set(
        "/file",
        Route {
            body: pattern(20, 23),
            fail_first: 1,
            fail_status: 500,
            ..Route::default()
        },
    );
    client.send("GET", "/file", &[]);
    assert_eq!(client.read_response("GET").status, 500);
    client.send("GET", "/file", &[]);
    let response = client.read_response("GET");
    assert_eq!(response.status, 200);
    assert_eq!(response.body.len(), 20);
}

#[tokio::test]
async fn peak_parallel_is_zero_for_unused_route() {
    let server = TestServer::start().await;
    assert_eq!(server.peak_parallel("/none"), 0);
}

#[tokio::test]
async fn drop_closes_port() {
    let server = TestServer::start().await;
    server.set(
        "/a",
        Route {
            body: pattern(4, 24),
            ..Route::default()
        },
    );
    let addr = addr_of(&server);
    {
        let mut client = Client::connect(&server);
        client.send("GET", "/a", &[]);
        assert_eq!(client.read_response("GET").status, 200);
    }
    drop(server);
    // The listener must be gone immediately: binding the port again succeeds.
    let rebound = std::net::TcpListener::bind(addr);
    assert!(
        rebound.is_ok(),
        "port should be free after drop: {rebound:?}"
    );
    // Release the probe listener again before testing that nothing accepts.
    drop(rebound);
    let connected = TcpStream::connect_timeout(&addr, Duration::from_millis(500));
    assert!(connected.is_err(), "nothing should accept after drop");
    // The port stays free for another bind after the failed connect.
    let again = std::net::TcpListener::bind(addr);
    assert!(again.is_ok(), "port should stay free: {again:?}");
}

#[tokio::test]
async fn drop_kills_connections_in_flight() {
    let server = TestServer::start().await;
    server.set(
        "/slow",
        Route {
            body: pattern(1024 * 1024, 30),
            bytes_per_sec: Some(32 * 1024),
            ..Route::default()
        },
    );
    let mut client = Client::connect(&server);
    client.send("GET", "/slow", &[]);
    let head = client.read_head();
    assert_eq!(head.status, 200);
    let started = std::time::Instant::now();
    drop(server);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "Drop must not wait for a slow body"
    );
    // The body stream must terminate soon after the server is gone.
    let (received, _err) = client.read_until_close();
    assert!(received.len() < 1024 * 1024, "body should be cut short");
}

#[tokio::test]
async fn abrupt_client_disconnect_does_not_hang_server() {
    let server = TestServer::start().await;
    server.set(
        "/slow",
        Route {
            body: pattern(1024 * 1024, 25),
            bytes_per_sec: Some(64 * 1024),
            ..Route::default()
        },
    );
    let mut client = Client::connect(&server);
    client.send("GET", "/slow", &[]);
    // Drop the client while the server is throttling its response body.
    drop(client);
    // The server must accept and serve another connection afterwards.
    let mut client = Client::connect(&server);
    client.send("GET", "/missing", &[]);
    assert_eq!(client.read_response("GET").status, 404);
}

#[tokio::test]
async fn drop_returns_promptly_with_a_stalled_connection_open() {
    let server = TestServer::start().await;
    server.set(
        "/stalled",
        Route {
            body: pattern(64, 26),
            stall: Some(Duration::from_secs(30)),
            ..Route::default()
        },
    );
    let addr = addr_of(&server);
    let mut client = Client::connect(&server);
    client.send("GET", "/stalled", &[]);
    // The head arrives; the body would not for 30 seconds.
    let head = client.read_head();
    assert_eq!(head.status, 200);
    let started = std::time::Instant::now();
    drop(server);
    let waited = started.elapsed();
    assert!(
        waited < Duration::from_secs(2),
        "Drop waited for the stalled connection: {waited:?}"
    );
    assert!(
        std::net::TcpListener::bind(addr).is_ok(),
        "listener must be released even with connections open"
    );
}

#[tokio::test]
async fn seen_order_is_arrival_order_not_completion_order() {
    let server = TestServer::start().await;
    server.set(
        "/stall",
        Route {
            body: pattern(8, 27),
            stall: Some(Duration::from_millis(600)),
            ..Route::default()
        },
    );
    server.set(
        "/quick",
        Route {
            body: pattern(8, 28),
            ..Route::default()
        },
    );
    let mut slow = Client::connect(&server);
    slow.send("GET", "/stall", &[]);
    // Wait for the slow request to have been received (headers arrived) while its body stalls.
    let slow_head = slow.read_head();
    let mut quick = Client::connect(&server);
    quick.send("GET", "/quick", &[]);
    assert_eq!(quick.read_response("GET").status, 200);
    let seen = server.seen();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].path, "/stall");
    assert_eq!(seen[1].path, "/quick");
    let _ = slow.read_body(&slow_head, "GET");
}

#[tokio::test]
async fn non_200_status_ignores_range() {
    let server = TestServer::start().await;
    server.set(
        "/gone",
        Route {
            status: 410,
            body: pattern(20, 29),
            ..Route::default()
        },
    );
    let mut client = Client::connect(&server);
    client.send("GET", "/gone", &[("Range", "bytes=0-3")]);
    let response = client.read_response("GET");
    assert_eq!(response.status, 410);
    assert_eq!(response.header("Content-Range"), None);
    assert_eq!(response.body.len(), 20);
}

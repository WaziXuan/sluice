use crate::ids::EXTENSION_ID;
use crate::native::Disposition;
use crate::native::io::*;
use serde_json::Value;
use std::io::Cursor;

/// Decodes a reply body produced by `encode_json`.
fn parse_reply(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).expect("reply is JSON")
}

#[test]
fn origin_check_accepts_only_our_extension() {
    assert!(origin_allowed(&format!(
        "chrome-extension://{EXTENSION_ID}/"
    )));
    assert!(origin_allowed(EXTENSION_ID));
    assert!(!origin_allowed(
        "chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/"
    ));
    assert!(!origin_allowed(&format!(
        "chrome-extension://{EXTENSION_ID}//"
    )));
    assert!(!origin_allowed(&format!("{EXTENSION_ID}/")));
    assert!(!origin_allowed(&format!(
        "chrome-extension://{EXTENSION_ID}/extra"
    )));
    assert!(!origin_allowed(""));
    assert!(!origin_allowed("https://example.test"));
}

#[test]
fn frames_round_trip_and_reject_overlong() {
    let body = br#"{"cmd":"hello","version":1}"#;
    let mut encoded = Vec::new();
    write_frame(&mut encoded, body).unwrap();
    assert_eq!(
        u32::from_ne_bytes(encoded[..4].try_into().unwrap()) as usize,
        body.len()
    );
    let mut cursor = Cursor::new(encoded);
    assert_eq!(read_frame_from(&mut cursor).as_deref(), Some(&body[..]));

    // Clean EOF, truncated header and truncated body all end the stream quietly.
    let mut empty = Cursor::new(Vec::new());
    assert!(read_frame_from(&mut empty).is_none());
    let mut short = Cursor::new(vec![1]);
    assert!(read_frame_from(&mut short).is_none());
    let mut cut = Cursor::new(vec![10, 0, 0, 0, b'{']);
    assert!(read_frame_from(&mut cut).is_none());

    // A declared length above 4 MiB is refused without reading the body.
    let mut huge = Cursor::new((MAX_INCOMING as u32 + 1).to_ne_bytes().to_vec());
    assert!(read_frame_from(&mut huge).is_none());
    let mut zero = Cursor::new(0u32.to_ne_bytes().to_vec());
    assert!(read_frame_from(&mut zero).is_none());

    // Exactly at the incoming limit is accepted.
    let mut max = Cursor::new((MAX_INCOMING as u32).to_ne_bytes().to_vec());
    max.get_mut()
        .extend(std::iter::repeat_n(b' ', MAX_INCOMING));
    assert_eq!(
        read_frame_from(&mut max).map(|v| v.len()),
        Some(MAX_INCOMING)
    );

    assert!(write_frame(&mut Vec::new(), &vec![b'x'; MAX_OUTGOING + 1]).is_err());
    assert!(write_frame(&mut Vec::new(), &[]).is_err());
    // Serializing a Rust string adds two quote bytes, so a content of
    // MAX_OUTGOING - 2 is the largest JSON body that fits.
    let fits = "a".repeat(MAX_OUTGOING - 2);
    assert_eq!(encode_json(&fits).map(|v| v.len()), Some(MAX_OUTGOING));
    let too_big = "a".repeat(MAX_OUTGOING - 1);
    assert!(encode_json(&too_big).is_none());
}

#[tokio::test]
async fn rejects_commands_outside_the_whitelist() {
    let mut host = Host::new();
    for cmd in [
        "quit",
        "add",
        "subscribe",
        "set_settings",
        "remove",
        "pause",
        "show_window",
    ] {
        let c = if cmd == "show_window" {
            "showwindow"
        } else {
            cmd
        };
        let frame = format!(r#"{{"seq":3,"cmd":"{c}"}}"#);
        match host.handle_frame(frame.as_bytes()).await {
            Disposition::Reply(bytes) => {
                let value = parse_reply(&bytes);
                assert_eq!(value["seq"], 3);
                assert_eq!(value["reply"], "error");
                assert!(
                    value["error"]["message"]
                        .as_str()
                        .unwrap()
                        .contains("不支持的命令"),
                    "{c}"
                );
            }
            _ => panic!("expected a reply for {c}"),
        }
    }
}

#[tokio::test]
async fn hello_checks_protocol_version_locally() {
    let mut host = Host::new();
    match host
        .handle_frame(br#"{"seq":2,"cmd":"hello","version":99}"#)
        .await
    {
        Disposition::Reply(bytes) => {
            let value = parse_reply(&bytes);
            assert_eq!(value["seq"], 2);
            assert_eq!(value["reply"], "error");
            assert_eq!(value["error"]["kind"], "invalid_input");
        }
        _ => panic!("expected error reply"),
    }
    // A hello without a version is a mismatch too.
    match host.handle_frame(br#"{"seq":3,"cmd":"hello"}"#).await {
        Disposition::Reply(bytes) => {
            assert_eq!(parse_reply(&bytes)["reply"], "error");
        }
        _ => panic!("expected error reply"),
    }
}

#[tokio::test]
async fn garbage_and_bad_payloads_are_ignored_or_rejected() {
    let mut host = Host::new();
    assert!(matches!(
        host.handle_frame(b"\xff\xfe").await,
        Disposition::Silent
    ));
    assert!(matches!(
        host.handle_frame(b"not json").await,
        Disposition::Silent
    ));
    assert!(matches!(
        host.handle_frame(b"[]").await,
        Disposition::Silent
    ));
    assert!(matches!(
        host.handle_frame(b"null").await,
        Disposition::Silent
    ));
    assert!(matches!(host.handle_frame(b"").await, Disposition::Silent));
    // Missing cmd: rejected, not forwarded.
    match host.handle_frame(br#"{"seq":4}"#).await {
        Disposition::Reply(bytes) => {
            let value = parse_reply(&bytes);
            assert_eq!(value["seq"], 4);
            assert_eq!(value["reply"], "error");
        }
        _ => panic!("expected rejection"),
    }
    // Capture for a non-http scheme is rejected before any backend call.
    for url in [
        "file:///c:/a",
        "javascript:alert(1)",
        "ftp://a.test/x",
        "https://",
        "https://a b/x",
    ] {
        let frame = serde_json::json!({
            "seq": 5,
            "cmd": "capture",
            "capture": {"request": {"url": url}}
        });
        match host.handle_frame(frame.to_string().as_bytes()).await {
            Disposition::Reply(bytes) => {
                let value = parse_reply(&bytes);
                assert_eq!(value["reply"], "error", "{url}");
                assert!(value["error"]["message"].as_str().unwrap().contains("链接"));
            }
            _ => panic!("expected rejection for {url}"),
        }
    }
    // A capture whose payload does not match `Capture` at all.
    match host
        .handle_frame(br#"{"seq":6,"cmd":"capture","capture":null}"#)
        .await
    {
        Disposition::Reply(bytes) => {
            assert_eq!(parse_reply(&bytes)["reply"], "error");
        }
        _ => panic!("expected rejection"),
    }
    // `get` without an id.
    match host.handle_frame(br#"{"seq":7,"cmd":"get"}"#).await {
        Disposition::Reply(bytes) => {
            let value = parse_reply(&bytes);
            assert_eq!(value["reply"], "error");
            assert!(value["error"]["message"].as_str().unwrap().contains("编号"));
        }
        _ => panic!("expected rejection"),
    }
}

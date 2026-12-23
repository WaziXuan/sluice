use crate::ids::EXTENSION_IDS;
use crate::native::Disposition;
use crate::native::io::*;
use serde_json::Value;
use std::io::Cursor;

/// Decodes a reply body produced by `encode_json`.
fn parse_reply(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).expect("reply is JSON")
}

#[test]
fn origin_check_accepts_only_our_extensions() {
    for id in EXTENSION_IDS {
        assert!(origin_allowed(&format!("chrome-extension://{id}/")));
        assert!(origin_allowed(id));
        assert!(!origin_allowed(
            "chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/"
        ));
        assert!(!origin_allowed(&format!("chrome-extension://{id}//")));
        assert!(!origin_allowed(&format!("{id}/")));
        assert!(!origin_allowed(&format!("chrome-extension://{id}/extra")));
        assert!(!origin_allowed(""));
        assert!(!origin_allowed("https://example.test"));
    }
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
        // The same for the link of a separate sound.
        let sound = serde_json::json!({"from": {"url": url}});
        let frame = serde_json::json!({
            "seq": 6,
            "cmd": "capture",
            "capture": {"request": {"url": "https://a.test/v", "sound": sound}}
        });
        let Disposition::Reply(bytes) = host.handle_frame(frame.to_string().as_bytes()).await
        else {
            panic!("expected rejection for {url}");
        };
        let message = parse_reply(&bytes)["error"]["message"].to_string();
        assert!(message.contains("链接"), "{message}");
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

#[test]
fn hello_reply_adds_explicit_features_without_affecting_other_replies() {
    use sluice_core::CaptureMode;
    use sluice_core::protocol::Reply;

    let hello = Reply::Hello {
        version: 1,
        app_version: "0.2.0".into(),
        capture: CaptureMode::Ask,
        capture_min_bytes: 0,
        capture_skip_ext: vec![],
        features: Vec::new(),
    };
    let out = match encode_reply_for_test(7, hello) {
        Disposition::Reply(bytes) => parse_reply(&bytes),
        _ => panic!("expected reply"),
    };
    assert_eq!(out["seq"], 7);
    assert_eq!(out["reply"], "hello");
    assert_eq!(
        out["features"],
        serde_json::json!([
            "hello",
            "capture",
            "get",
            "show_window",
            "summary",
            "summaries",
            "task_action",
            "diag"
        ])
    );
    assert_eq!(
        HOST_FEATURES,
        &[
            "hello",
            "capture",
            "get",
            "show_window",
            "summary",
            "summaries",
            "task_action",
            "diag"
        ]
    );

    let ok = match encode_reply_for_test(8, Reply::Ok) {
        Disposition::Reply(bytes) => parse_reply(&bytes),
        _ => panic!("expected reply"),
    };
    assert_eq!(ok["reply"], "ok");
    assert!(ok.get("features").is_none());
}

#[test]
fn host_advertises_only_wire_features_supported_by_the_daemon() {
    let reply = sluice_core::protocol::Reply::Hello {
        version: 1,
        app_version: "0.2.0".into(),
        capture: sluice_core::CaptureMode::Ask,
        capture_min_bytes: 0,
        capture_skip_ext: vec![],
        features: ["corr", "track", "qprio", "site", "relink", "rules", "other"]
            .map(String::from)
            .to_vec(),
    };
    let Disposition::Reply(bytes) = encode_reply_for_test(3, reply) else {
        panic!("expected a native hello");
    };
    let decoded = parse_reply(&bytes);
    let expected: Vec<&str> = HOST_FEATURES
        .iter()
        .copied()
        .chain(["corr", "track", "qprio", "site", "relink", "rules"])
        .collect();
    assert_eq!(decoded["features"], serde_json::json!(expected));
}

#[test]
fn hello_json_keys_are_exact_superset_and_other_replies_omit_features() {
    use sluice_core::CaptureMode;
    use sluice_core::protocol::Reply;

    let hello = Reply::Hello {
        version: 1,
        app_version: "0.2.0".into(),
        capture: CaptureMode::Ask,
        capture_min_bytes: 2 * 1024 * 1024,
        capture_skip_ext: vec!["txt".into()],
        features: Vec::new(),
    };
    let hello_val = match encode_reply_for_test(1, hello) {
        Disposition::Reply(bytes) => parse_reply(&bytes),
        _ => panic!("expected hello reply"),
    };
    let mut hello_keys: Vec<&str> = hello_val
        .as_object()
        .expect("hello must be json object")
        .keys()
        .map(String::as_str)
        .collect();
    hello_keys.sort_unstable();
    assert_eq!(
        hello_keys,
        vec![
            "app_version",
            "capture",
            "capture_min_bytes",
            "capture_skip_ext",
            "features",
            "reply",
            "seq",
            "version",
        ]
    );

    let others = vec![
        Reply::Ok,
        Reply::Declined,
        Reply::Tasks { tasks: vec![] },
        Reply::AwaitingLink {
            page: None,
            session: None,
        },
        Reply::Plugins { plugins: vec![] },
    ];
    for (idx, reply) in others.into_iter().enumerate() {
        let val = match encode_reply_for_test(idx as u64 + 10, reply) {
            Disposition::Reply(bytes) => parse_reply(&bytes),
            _ => panic!("expected reply"),
        };
        assert!(
            val.get("features").is_none(),
            "non-hello reply unexpectedly carried features: {val}"
        );
    }
}

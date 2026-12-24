//! Side-effect-free diagnosis for `sluice-host`.
//!
//! Probes the daemon pipe and the NDM compatibility port without starting
//! anything and answers with stable codes only: never pipe names, paths,
//! usernames, daemon error text, or URL parts.

use serde_json::{Map, Value, json};
use sluice_core::protocol::{BridgeStatus, Command, PROTOCOL_VERSION, Reply};
use sluice_core::{CaptureMode, Error, ErrorKind};

use crate::backend;
use crate::native::Disposition;
use crate::native::io::{HOST_FEATURES, encode_disposition, encode_error};

const MAX_VERSION_LEN: usize = 32;

/// One diagnostic check: stable id, state, and stable code. No free text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Check {
    id: &'static str,
    status: &'static str,
    code: &'static str,
}

fn check(id: &'static str, status: &'static str, code: &'static str) -> Check {
    Check { id, status, code }
}

fn checks_json(checks: &[Check]) -> Value {
    Value::Array(
        checks
            .iter()
            .map(|c| json!({ "id": c.id, "status": c.status, "code": c.code }))
            .collect(),
    )
}

/// Accepts a short numeric version with an optional pre-release/build suffix.
fn sanitize_version(value: Option<&Value>) -> Option<String> {
    let text = value?.as_str()?.trim();
    if text.len() > MAX_VERSION_LEN {
        return None;
    }
    let suffix_start = text.find(['-', '+']).unwrap_or(text.len());
    let (base, suffix) = text.split_at(suffix_start);
    let parts = base.split('.');
    if !(2..=4).contains(&parts.clone().count())
        || !parts
            .into_iter()
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    if !suffix.is_empty()
        && (!suffix
            .as_bytes()
            .get(1)
            .is_some_and(u8::is_ascii_alphanumeric)
            || !suffix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'-')))
    {
        return None;
    }
    Some(text.to_string())
}

fn capture_name(mode: CaptureMode) -> &'static str {
    match mode {
        CaptureMode::Ask => "ask",
        CaptureMode::Direct => "direct",
        CaptureMode::Off => "off",
    }
}

/// The extension that belongs to this version. It has a version of its own, because it
/// does not change with every release.
fn own_extension() -> Option<String> {
    let manifest = include_str!("../../../../extension/manifest.json");
    let manifest: Value = serde_json::from_str(manifest).ok()?;
    sanitize_version(manifest.get("version"))
}

/// The numbers of a version that passed `sanitize_version`; `1.2` is the same as `1.2.0`.
fn numbers(version: &str) -> [u128; 4] {
    let base = version.split(['-', '+']).next().unwrap_or_default();
    let mut parts = base
        .split('.')
        .map(|part| part.parse().unwrap_or(u128::MAX));
    std::array::from_fn(|_| parts.next().unwrap_or(0))
}

fn compare_versions(app: Option<&str>, ext: Option<&str>, own: Option<&str>) -> Check {
    match (app, ext) {
        (Some(_), Some(e)) if own.is_some_and(|own| numbers(e) < numbers(own)) => {
            check("version_compare", "fail", "EXT_OUTDATED")
        }
        (Some(a), Some(e)) if a == e => check("version_compare", "ok", "VERSION_MATCH"),
        (Some(_), Some(_)) => check("version_compare", "ok", "VERSION_DIFF_COMPAT"),
        (Some(_), None) => check("version_compare", "unknown", "EXT_VERSION_UNKNOWN"),
        _ => check("version_compare", "unknown", "APP_VERSION_UNKNOWN"),
    }
}

/// Maps the NDM compatibility port state. `connected` means Sluice's own
/// listener saw an NDM extension Hello; a busy port never means connected.
fn ndm_of(status: &BridgeStatus) -> (&'static str, Option<u32>, &'static str) {
    match status {
        BridgeStatus::Off => ("off", None, "NDM_OFF"),
        BridgeStatus::Busy => ("busy", None, "NDM_BUSY"),
        BridgeStatus::Listening { browsers: 0 } => ("idle", None, "NDM_IDLE"),
        BridgeStatus::Listening { browsers } => ("connected", Some(*browsers), "NDM_CONNECTED"),
    }
}

const NDM_UNKNOWN: (&str, Option<u32>, &str) = ("unknown", None, "NDM_UNKNOWN");

struct Probe {
    pipe_reachable: Check,
    daemon_answering: Check,
    own_bridge: &'static str,
    app_version: Option<String>,
    capture: Option<&'static str>,
    ndm: (&'static str, Option<u32>, &'static str),
}

fn connect_failure(error: &Error) -> Probe {
    let disconnected = |pipe: Check, daemon: Check| Probe {
        pipe_reachable: pipe,
        daemon_answering: daemon,
        own_bridge: "disconnected",
        app_version: None,
        capture: None,
        ndm: NDM_UNKNOWN,
    };
    let message = error.message.to_ascii_lowercase();
    match error.kind {
        ErrorKind::NotFound => disconnected(
            check("pipe_reachable", "fail", "PIPE_NOT_FOUND"),
            check("daemon_answering", "fail", "DAEMON_NOT_RUNNING"),
        ),
        ErrorKind::Timeout if message.starts_with("the sluice service is busy") => disconnected(
            check("pipe_reachable", "fail", "PIPE_BUSY"),
            check("daemon_answering", "fail", "DAEMON_TIMEOUT"),
        ),
        ErrorKind::Timeout => disconnected(
            check("pipe_reachable", "ok", "PIPE_OK"),
            check("daemon_answering", "fail", "DAEMON_TIMEOUT"),
        ),
        ErrorKind::InvalidInput if ipc_protocol_mismatch(&message) => Probe {
            pipe_reachable: check("pipe_reachable", "ok", "PIPE_OK"),
            daemon_answering: check("daemon_answering", "fail", "DAEMON_PROTOCOL_MISMATCH"),
            own_bridge: "incompatible",
            app_version: None,
            capture: None,
            ndm: NDM_UNKNOWN,
        },
        ErrorKind::InvalidInput
            if matches!(
                message.as_str(),
                "the sluice pipe belongs to another user" | "access to the sluice pipe was denied"
            ) =>
        {
            disconnected(
                check("pipe_reachable", "fail", "PIPE_FORBIDDEN"),
                check("daemon_answering", "fail", "DAEMON_NOT_RUNNING"),
            )
        }
        ErrorKind::InvalidInput => disconnected(
            check("pipe_reachable", "ok", "PIPE_OK"),
            check("daemon_answering", "fail", "DAEMON_MALFORMED"),
        ),
        _ => disconnected(
            check("pipe_reachable", "ok", "PIPE_OK"),
            check("daemon_answering", "fail", "DAEMON_ERROR"),
        ),
    }
}

fn ipc_protocol_mismatch(message: &str) -> bool {
    message
        .strip_prefix("the sluice service speaks protocol version ")
        .and_then(|versions| versions.split_once(", but this client uses version "))
        .is_some_and(|(peer, client)| {
            peer.parse::<u32>()
                .is_ok_and(|version| version != PROTOCOL_VERSION)
                && client.parse::<u32>() == Ok(PROTOCOL_VERSION)
        })
}

fn request_failure(error: &Error) -> Probe {
    let (pipe_status, pipe_code, daemon_code) = match error.kind {
        ErrorKind::NotFound => ("ok", "PIPE_OK", "DAEMON_NOT_RUNNING"),
        ErrorKind::Timeout => ("ok", "PIPE_OK", "DAEMON_TIMEOUT"),
        ErrorKind::Io => ("fail", "PIPE_LOST", "DAEMON_DISCONNECTED"),
        ErrorKind::InvalidInput => ("ok", "PIPE_OK", "DAEMON_MALFORMED"),
        _ => ("ok", "PIPE_OK", "DAEMON_ERROR"),
    };
    Probe {
        pipe_reachable: check("pipe_reachable", pipe_status, pipe_code),
        daemon_answering: check("daemon_answering", "fail", daemon_code),
        own_bridge: "disconnected",
        app_version: None,
        capture: None,
        ndm: NDM_UNKNOWN,
    }
}

async fn probe_daemon() -> Probe {
    let client = match backend::connect_direct().await {
        Ok(client) => client,
        Err(error) => return connect_failure(&error),
    };

    let (app_version, capture) = match client
        .request(Command::Hello {
            version: PROTOCOL_VERSION,
        })
        .await
    {
        Ok(Reply::Hello {
            app_version,
            capture,
            ..
        }) => (
            Some(app_version).and_then(|v| sanitize_version(Some(&Value::String(v)))),
            Some(capture_name(capture)),
        ),
        Ok(Reply::Error { error }) | Err(error) => return request_failure(&error),
        Ok(_) => return request_failure(&Error::new(ErrorKind::InvalidInput, "unexpected")),
    };

    let ndm = match client.request(Command::BridgeStatus).await {
        Ok(Reply::Bridge { status }) => ndm_of(&status),
        _ => NDM_UNKNOWN,
    };

    Probe {
        pipe_reachable: check("pipe_reachable", "ok", "PIPE_OK"),
        daemon_answering: check("daemon_answering", "ok", "DAEMON_OK"),
        own_bridge: "connected",
        app_version,
        capture,
        ndm,
    }
}

fn check_keys(object: &Map<String, Value>) -> Result<(), Error> {
    for key in object.keys() {
        if !matches!(key.as_str(), "seq" | "cmd" | "version" | "ext_version") {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "拒绝执行：不允许的字段",
            ));
        }
    }
    Ok(())
}

/// Handles one `diag` frame. Never starts the daemon and never mutates settings.
pub(super) async fn handle_diag(seq: u64, object: &Map<String, Value>) -> Disposition {
    if let Err(err) = check_keys(object) {
        return encode_error(seq, err);
    }
    let ext_version = sanitize_version(object.get("ext_version"));
    let requested = object.get("version").and_then(Value::as_u64);

    let protocol_check = match requested {
        Some(v) if v == u64::from(PROTOCOL_VERSION) => {
            check("protocol_compat", "ok", "PROTOCOL_OK")
        }
        Some(_) => check("protocol_compat", "fail", "PROTOCOL_MISMATCH"),
        None => check("protocol_compat", "fail", "PROTOCOL_MISSING"),
    };
    let protocol_ok = protocol_check.status == "ok";

    let probe = if protocol_ok {
        probe_daemon().await
    } else {
        Probe {
            pipe_reachable: check("pipe_reachable", "unknown", "PIPE_NOT_CHECKED"),
            daemon_answering: check("daemon_answering", "unknown", "DAEMON_NOT_CHECKED"),
            own_bridge: "incompatible",
            app_version: None,
            capture: None,
            ndm: NDM_UNKNOWN,
        }
    };

    let (ndm_state, ndm_browsers, ndm_code) = probe.ndm;
    let ndm_check = check(
        "ndm_bridge",
        if protocol_ok && ndm_state != "unknown" {
            "ok"
        } else {
            "unknown"
        },
        ndm_code,
    );
    let own = own_extension();
    let version_check = compare_versions(
        probe.app_version.as_deref(),
        ext_version.as_deref(),
        own.as_deref(),
    );
    let checks = [
        check("host_binary", "ok", "HOST_OK"),
        probe.pipe_reachable,
        probe.daemon_answering,
        protocol_check,
        version_check,
        ndm_check,
    ];
    let features = HOST_FEATURES.to_vec();

    let mut body = json!({
        "seq": seq,
        "reply": "diag",
        "protocol": PROTOCOL_VERSION,
        "own_bridge": probe.own_bridge,
        "ndm_bridge": ndm_state,
        "app_version": probe.app_version,
        "ext_version": ext_version,
        "ext_expected": own,
        "capture": probe.capture,
        "features": features,
        "checks": checks_json(&checks),
    });
    if let Some(browsers) = ndm_browsers
        && let Some(map) = body.as_object_mut()
    {
        map.insert("ndm_browsers".to_string(), json!(browsers));
    }
    encode_disposition(&body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_sanitizer_rejects_paths_and_odd_input() {
        assert_eq!(
            sanitize_version(Some(&json!("0.1.5"))),
            Some("0.1.5".to_string())
        );
        assert_eq!(
            sanitize_version(Some(&json!(" 0.2.0-beta+1 "))),
            Some("0.2.0-beta+1".to_string())
        );
        for bad in [
            json!("../../C:/Users/secret?token=abc"),
            json!("C:\\Users\\alice"),
            json!(""),
            json!("   "),
            json!("a".repeat(33)),
            json!("-1.0"),
            json!(".hidden"),
            json!("1.0 2.0"),
            json!("1.0\n2"),
            json!(42),
            json!(null),
            json!(["1.0"]),
        ] {
            assert_eq!(sanitize_version(Some(&bad)), None, "{bad}");
        }
        assert_eq!(sanitize_version(None), None);
    }

    #[test]
    fn only_an_extension_older_than_the_one_that_belongs_here_is_outdated() {
        let compare = |app, ext| {
            let check = compare_versions(app, ext, Some("0.3.0"));
            (check.status, check.code)
        };
        let outdated = ("fail", "EXT_OUTDATED");
        for old in ["0.2.0", "0.2.10", "0.2", "0.2.9.9", "0.2.0-beta"] {
            assert_eq!(compare(Some("0.3.1"), Some(old)), outdated, "{old}");
        }
        // The app moved on and the extension did not have to, or it is ahead.
        for fine in ["0.3.0", "0.3", "0.3.0.1", "0.10.0", "1.0"] {
            let expected = ("ok", "VERSION_DIFF_COMPAT");
            assert_eq!(compare(Some("0.3.1"), Some(fine)), expected, "{fine}");
        }
        let same = ("ok", "VERSION_MATCH");
        assert_eq!(compare(Some("0.3.0"), Some("0.3.0")), same);
        let unknown = ("unknown", "EXT_VERSION_UNKNOWN");
        assert_eq!(compare(Some("0.3.1"), None), unknown);
        let unknown = ("unknown", "APP_VERSION_UNKNOWN");
        assert_eq!(compare(None, Some("0.1.5")), unknown);
        assert_eq!(compare(None, None), unknown);
    }

    #[test]
    fn the_version_of_the_own_extension_is_known() {
        assert!(own_extension().is_some_and(|own| numbers(&own) >= [0, 3, 0, 0]));
    }

    #[test]
    fn ndm_mapping_never_reports_busy_or_off_as_connected() {
        assert_eq!(ndm_of(&BridgeStatus::Off), ("off", None, "NDM_OFF"));
        assert_eq!(ndm_of(&BridgeStatus::Busy), ("busy", None, "NDM_BUSY"));
        assert_eq!(
            ndm_of(&BridgeStatus::Listening { browsers: 0 }),
            ("idle", None, "NDM_IDLE")
        );
        assert_eq!(
            ndm_of(&BridgeStatus::Listening { browsers: 3 }),
            ("connected", Some(3), "NDM_CONNECTED")
        );
    }

    #[test]
    fn diag_rejects_unknown_fields() {
        let mut object = Map::new();
        object.insert("cmd".into(), json!("diag"));
        object.insert("version".into(), json!(1));
        object.insert("path".into(), json!("C:/Users/x"));
        assert!(check_keys(&object).is_err());
    }

    #[test]
    fn connect_failures_map_to_stable_codes_without_echoing_messages() {
        let cases = [
            (
                Error::new(ErrorKind::NotFound, "无法连接后台"),
                "PIPE_NOT_FOUND",
                "disconnected",
            ),
            (
                Error::new(ErrorKind::Timeout, "busy"),
                "PIPE_OK",
                "disconnected",
            ),
            (
                Error::new(
                    ErrorKind::InvalidInput,
                    "the Sluice service speaks protocol version 2, but this client uses version 1",
                ),
                "PIPE_OK",
                "incompatible",
            ),
            (
                Error::new(
                    ErrorKind::InvalidInput,
                    "access to the Sluice pipe was denied",
                ),
                "PIPE_FORBIDDEN",
                "disconnected",
            ),
            (
                Error::new(ErrorKind::Internal, "cannot read the current user SID: x"),
                "PIPE_OK",
                "disconnected",
            ),
        ];
        for (error, pipe_code, own) in cases {
            let probe = connect_failure(&error);
            assert_eq!(probe.pipe_reachable.code, pipe_code, "{error:?}");
            assert_eq!(probe.own_bridge, own, "{error:?}");
            assert_eq!(probe.app_version, None);
            assert_eq!(probe.capture, None);
            assert_eq!(probe.ndm, NDM_UNKNOWN);
        }
    }

    #[test]
    fn busy_pipe_and_timeout_after_open_have_distinct_reachability() {
        let busy = connect_failure(&Error::new(
            ErrorKind::Timeout,
            "the Sluice service is busy; try again",
        ));
        assert_eq!(busy.pipe_reachable.status, "fail");
        assert_eq!(busy.daemon_answering.code, "DAEMON_TIMEOUT");
        let opened = request_failure(&Error::new(ErrorKind::Timeout, "the request timed out"));
        assert_eq!(opened.pipe_reachable.status, "ok");
        assert_eq!(opened.daemon_answering.code, "DAEMON_TIMEOUT");
    }
}

//! Messages on the named pipe: UTF-8 JSON, one message per line, at most `MAX_LINE` bytes
//! to the server and `MAX_REPLY` back.
//! Client sends `Envelope<Command>`, server answers with `ServerMessage::Reply` of the same `seq`.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::{
    CaptureMode, Error, NewTask, PluginView, ProbeInfo, RequestSpec, Resolved, Settings,
    SiteCaptureRule, TaskId, TaskKind, TaskView,
};

pub const PROTOCOL_VERSION: u32 = 1;
pub const CAPTURE_FEATURES: &[&str] = &[
    "corr",
    "track",
    "qprio",
    "site",
    "relink",
    "rules",
    "site_override",
    "quiet",
    "sound",
];
pub const MAX_LINE: usize = 4 * 1024 * 1024;
/// A client reads more from its own service than that takes: the list of many tasks comes
/// in one message. Clients up to 0.3 stop at `MAX_LINE`.
pub const MAX_REPLY: usize = 64 * 1024 * 1024;

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope<T> {
    pub seq: u64,
    #[serde(flatten)]
    pub body: T,
}

/// A download or media link handed over by the browser extension.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capture {
    pub request: RequestSpec,
    #[serde(default)]
    pub kind: Option<TaskKind>,
    #[serde(default)]
    pub file_name: Option<String>,
    #[serde(default)]
    pub size: Option<u64>,
    #[serde(default)]
    pub page_title: Option<String>,
    /// The user picked it in the extension, so size and type filters do not apply.
    #[serde(default)]
    pub explicit: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
    /// What the user chose for `site` in the extension. Counts only where the settings
    /// here have no rule for that site, and never turns taking over back on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_mode: Option<SiteCaptureRule>,
    /// The browser itself tells the user, so no progress window opens for this one.
    #[serde(default, skip_serializing_if = "is_false")]
    pub quiet: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relink: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub save_anyway: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueTier {
    Normal,
    Priority,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuePriorityEntry {
    pub id: TaskId,
    pub tier: QueueTier,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum BridgeStatus {
    #[default]
    Off,
    /// Another program, usually Neat Download Manager itself, holds the port.
    Busy,
    Listening {
        /// Browsers connected right now.
        browsers: u32,
    },
}

/// Whether Sluice starts with Windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Startup {
    On,
    Off,
    /// It would, but was switched off in Task Manager or in the settings of Windows.
    Blocked,
    /// This copy cannot be the one that starts with Windows.
    #[default]
    Unavailable,
}

/// What to do with the computer once all downloads have finished.
/// Session-only and one-shot: never persisted to settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AfterAction {
    #[default]
    None,
    Sleep,
    Shutdown,
}

/// Live state of the one-shot post-download power action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AfterStatus {
    pub action: AfterAction,
    /// Remaining seconds once all downloads finished and the 60s countdown started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub countdown_secs: Option<u8>,
}

/// What the service finds around it on this computer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Surroundings {
    pub startup: Startup,
    /// Needed to turn m3u8 video into MP4.
    pub ffmpeg: bool,
    /// Sluice's own browser extension has called at least once.
    pub extension: bool,
    /// Folder where the unpacked browser extension lives (or will be unpacked).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension_dir: Option<PathBuf>,
    /// Version in `extension_dir/manifest.json`, when unpacked on disk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension_version: Option<String>,
    /// One-shot post-download sleep/shutdown state.
    #[serde(default)]
    pub after: AfterStatus,
}

/// What the updater is doing right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum UpdatePhase {
    #[default]
    Idle,
    Checking,
    /// Automatic updates wait until nothing downloads and no window is open.
    Waiting,
    Downloading {
        done: u64,
        total: u64,
    },
    /// The service is about to end and come back as the new version.
    Restarting,
}

/// Why the last check or update came to nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateProblem {
    /// GitHub could not be reached, or gave no usable answer.
    Unreachable,
    /// The proxy is off and the settings do not allow going without it.
    ProxyDown,
    /// The files did not match their checksums.
    BadFile,
    /// The release does not carry the author's signature.
    NotSigned,
    /// The program files could not be replaced. Nothing was changed.
    NotReplaced,
    /// The new version did not start, so the one before it is back.
    DidNotStart,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateOffer {
    pub version: String,
    pub notes_zh: String,
    pub notes_en: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct UpdateStatus {
    /// The version that runs.
    pub version: String,
    pub phase: UpdatePhase,
    /// A newer version, when there is one.
    pub offer: Option<UpdateOffer>,
    /// When GitHub last answered, in Unix seconds.
    pub checked: Option<u64>,
    pub problem: Option<UpdateProblem>,
    /// False for a copy that the install script did not put in place.
    pub can_install: bool,
}

/// What to change about an installed plugin.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "what", rename_all = "snake_case")]
pub enum PluginChange {
    Enabled {
        on: bool,
    },
    /// Approves sites it asked for.
    Allow {
        sites: Vec<String>,
    },
    /// Takes back a site approved later.
    Forbid {
        site: String,
    },
    Setting {
        name: String,
        value: serde_json::Value,
    },
}

impl std::fmt::Debug for PluginChange {
    /// Without the value of a setting: it can be a sign-in.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Enabled { on } => write!(f, "Enabled({on})"),
            Self::Allow { sites } => write!(f, "Allow({sites:?})"),
            Self::Forbid { site } => write!(f, "Forbid({site:?})"),
            Self::Setting { name, .. } => write!(f, "Setting({name:?})"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Command {
    Hello {
        version: u32,
    },
    Probe {
        request: RequestSpec,
    },
    Add {
        task: NewTask,
    },
    /// Follows `Settings::capture`.
    Capture {
        capture: Capture,
    },
    /// Turns an `AwaitingConfirm` task into a queued one.
    Confirm {
        id: TaskId,
        dir: Option<PathBuf>,
        file_name: Option<String>,
        connections: Option<u8>,
        variant: Option<String>,
    },
    List,
    /// Owner IPC only. The batch identifier is 32 hexadecimal digits.
    LookupBatchRow {
        batch: String,
        row: u32,
    },
    GetQueuePriorities,
    SetQueuePriority {
        ids: Vec<TaskId>,
        prioritized: bool,
    },
    Get {
        id: TaskId,
    },
    Pause {
        id: TaskId,
    },
    Resume {
        id: TaskId,
    },
    /// Downloads the same thing again as a new task, with the same sign-in.
    Again {
        id: TaskId,
    },
    /// New link for a task whose old one expired; the bytes already there are kept.
    Relink {
        id: TaskId,
        request: RequestSpec,
    },
    /// Uses the next link the browser hands over as the new link for this task.
    /// Answered with `Reply::AwaitingLink`.
    AwaitLink {
        id: TaskId,
        /// false = stop waiting.
        on: bool,
    },
    /// Changes a task at any time, also while it downloads. `None` = leave as is.
    Tune {
        id: TaskId,
        #[serde(default)]
        speed_limit: Option<u64>,
        #[serde(default)]
        connections: Option<u8>,
    },
    Remove {
        id: TaskId,
        delete_file: bool,
    },
    GetSettings,
    SetSettings {
        settings: Settings,
        /// The fields that are meant. All others stay as the service has them, whatever
        /// `settings` says, so that two places can change different things at once.
        /// `None` = all of them, which is also what a service up to 0.3.3 does.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        only: Option<Vec<String>>,
    },
    /// After the reply, this connection also receives `ServerMessage::Event`.
    Subscribe,
    /// State of the Neat Download Manager extension port.
    BridgeStatus,
    /// Answered with `Reply::Surroundings`, and so are `SetStartup`, `SetAfterAction`,
    /// `RunAfterActionNow` and `UnpackExtension`.
    Surroundings,
    /// Unpacks or updates the embedded browser extension folder and registers the native host.
    UnpackExtension,
    /// Whether to start with Windows.
    SetStartup {
        on: bool,
    },
    /// Arm or cancel the one-shot sleep/shutdown action after all downloads finish.
    SetAfterAction {
        action: AfterAction,
    },
    /// Execute the currently armed post-download power action immediately.
    RunAfterActionNow,
    /// The host passes on that the browser extension is there.
    ExtensionHere,
    UpdateStatus,
    /// Looks for a new version in the background. Without `force` only if the last look
    /// was a while ago. Answered at once with `Reply::Update`.
    CheckUpdate {
        #[serde(default)]
        force: bool,
    },
    /// Installs the version on offer now. Downloads stop and go on afterwards.
    InstallUpdate,
    Plugins,
    /// Reads a plugin from a folder or from GitHub, without installing it.
    InspectPlugin {
        source: String,
    },
    /// Installs what was last read. This is the approval of its `sites`.
    InstallPlugin {
        id: String,
        digest: String,
    },
    ChangePlugin {
        id: String,
        change: PluginChange,
    },
    RemovePlugin {
        id: String,
    },
    /// Lets the plugin for this link, if there is one, find the files behind it.
    Resolve {
        url: String,
    },
    ShowWindow,
    /// Pauses everything safely and ends the background process.
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CaptureReason {
    NoConsent,
    Pause,
    GlobalOff,
    GlobalAsk,
    GlobalDirect,
    SiteBrowser,
    SiteAsk,
    SiteDirect,
    OriginUnknownRestricted,
    InvalidSite,
    SizeFilter,
    TypeFilter,
    /// Sluice asked for the file and did not get it, so the browser goes on with its own.
    NotFetchable,
    Explicit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BatchRowStatus {
    Created,
    Reused,
    Skipped,
    Failed,
    Absent,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reply", rename_all = "snake_case")]
pub enum Reply {
    Hello {
        version: u32,
        app_version: String,
        capture: CaptureMode,
        capture_min_bytes: u64,
        capture_skip_ext: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        features: Vec<String>,
    },
    Ok,
    Probe {
        info: ProbeInfo,
    },
    Task {
        task: Box<TaskView>,
    },
    Tasks {
        tasks: Vec<TaskView>,
    },
    /// Capture declined by the settings: the browser should keep the download.
    Declined,
    CaptureResult {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        correlation: Option<String>,
        disposition: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<Box<TaskView>>,
        #[serde(default, skip_serializing_if = "is_false")]
        reused: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        possible_duplicate: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        candidate: Option<TaskId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<CaptureReason>,
    },
    QueuePriorities {
        entries: Vec<QueuePriorityEntry>,
    },
    QueuePrioritySet {
        changed: usize,
    },
    BatchRow {
        status: BatchRowStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<TaskId>,
    },
    Settings {
        settings: Settings,
    },
    AwaitingLink {
        /// Page to open and click the download on again, if known.
        page: Option<String>,
        /// One waiting session, valid only for the task and initiating host.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<String>,
    },
    Bridge {
        status: BridgeStatus,
    },
    Surroundings {
        found: Surroundings,
    },
    Update {
        status: UpdateStatus,
    },
    Plugins {
        plugins: Vec<PluginView>,
    },
    Plugin {
        plugin: Box<PluginView>,
    },
    /// `None`: no plugin handles this link, or it left the link as it is.
    Resolved {
        found: Option<Resolved>,
    },
    /// The plugin could not finish without these sites, which are not approved.
    NeedsSites {
        id: String,
        plugin: String,
        sites: Vec<String>,
    },
    Error {
        error: Error,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    /// Sent on state changes, and at most 4 times a second for progress.
    Task {
        task: Box<TaskView>,
    },
    Removed {
        id: TaskId,
    },
    Settings {
        settings: Settings,
    },
    /// This client was too slow and missed events: send `List` again.
    Lagged,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    Reply(Envelope<Reply>),
    Event(Event),
}

#[cfg(test)]
mod tests {
    #[test]
    fn awaiting_link_session_is_optional_on_old_and_new_wire() {
        let legacy = serde_json::json!({"reply":"awaiting_link","page":null});
        let parsed: super::Reply = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(
            parsed,
            super::Reply::AwaitingLink {
                page: None,
                session: None
            }
        );
        assert_eq!(serde_json::to_value(parsed).unwrap(), legacy);

        let current = super::Reply::AwaitingLink {
            page: None,
            session: Some("session-fixture".into()),
        };
        let json = serde_json::to_value(&current).unwrap();
        assert_eq!(json["session"], "session-fixture");
        assert_eq!(
            serde_json::from_value::<super::Reply>(json).unwrap(),
            current
        );
    }

    use super::*;

    #[test]
    fn capture_fields_are_optional_and_old_parsers_ignore_them() {
        #[derive(Deserialize)]
        struct OldCapture {
            request: RequestSpec,
            explicit: bool,
        }

        let old = serde_json::json!({
            "request": RequestSpec::new("http://127.0.0.1/file"),
            "explicit": true
        });
        let round_trip =
            serde_json::to_value(serde_json::from_value::<Capture>(old.clone()).unwrap()).unwrap();
        for field in ["correlation", "save_anyway", "variant", "track"] {
            assert!(round_trip.get(field).is_none());
        }
        let mut new = old;
        new["correlation"] = "intent-1".into();
        new["save_anyway"] = true.into();
        new["variant"] = "720".into();
        new["track"] = "audio-1".into();
        let previous: OldCapture = serde_json::from_value(new.clone()).unwrap();
        assert!(previous.explicit);
        assert_eq!(previous.request.url, "http://127.0.0.1/file");
        let actual =
            serde_json::to_value(serde_json::from_value::<Capture>(new.clone()).unwrap()).unwrap();
        for field in ["correlation", "save_anyway", "variant", "track"] {
            assert_eq!(actual[field], new[field], "{field}");
        }
    }

    #[test]
    fn priority_commands_use_the_agreed_wire_names() {
        for input in [
            serde_json::json!({"seq": 1, "cmd": "get_queue_priorities"}),
            serde_json::json!({"seq": 2, "cmd": "set_queue_priority", "ids": [4], "prioritized": true}),
        ] {
            let parsed = serde_json::from_value::<Envelope<Command>>(input.clone()).unwrap();
            assert_eq!(serde_json::to_value(parsed).unwrap(), input);
        }
    }

    #[test]
    fn site_and_relink_round_trip_and_remain_optional() {
        #[derive(Deserialize)]
        struct OldCapture {
            explicit: bool,
        }
        let old = serde_json::json!({"request": RequestSpec::new("http://127.0.0.1/file"), "explicit": true});
        let parsed: Capture = serde_json::from_value(old.clone()).unwrap();
        let old_round_trip = serde_json::to_value(parsed).unwrap();
        assert!(old_round_trip.get("site").is_none());
        assert!(old_round_trip.get("relink").is_none());
        assert!(old_round_trip.get("site_mode").is_none());
        assert!(old_round_trip.get("quiet").is_none());
        let mut new = old;
        new["site"] = "127.0.0.1".into();
        new["relink"] = "session_12345678".into();
        new["site_mode"] = "direct".into();
        new["quiet"] = true.into();
        assert!(
            serde_json::from_value::<OldCapture>(new.clone())
                .unwrap()
                .explicit
        );
        let wire =
            serde_json::to_value(serde_json::from_value::<Capture>(new.clone()).unwrap()).unwrap();
        assert_eq!(wire["site"], new["site"]);
        assert_eq!(wire["relink"], new["relink"]);
        assert_eq!(wire["site_mode"], new["site_mode"]);
        assert_eq!(wire["quiet"], new["quiet"]);
        let reply =
            serde_json::json!({"reply":"awaiting_link","page":null,"session":"session_12345678"});
        assert_eq!(
            serde_json::to_value(serde_json::from_value::<Reply>(reply.clone()).unwrap()).unwrap(),
            reply
        );
    }

    #[test]
    fn old_window_parses_hello_and_rejects_only_new_commands() {
        #[derive(Deserialize)]
        #[serde(tag = "cmd", rename_all = "snake_case")]
        enum OldCommand {
            List,
            Pause { id: TaskId },
        }
        #[derive(Deserialize)]
        struct OldHello {
            version: u32,
        }
        let reply = Reply::Hello {
            version: PROTOCOL_VERSION,
            app_version: "0.2.0".into(),
            capture: CaptureMode::Ask,
            capture_min_bytes: 0,
            capture_skip_ext: vec![],
            features: CAPTURE_FEATURES.iter().map(ToString::to_string).collect(),
        };
        let old = serde_json::from_value::<OldHello>(serde_json::to_value(reply).unwrap()).unwrap();
        assert_eq!(old.version, PROTOCOL_VERSION);
        let old_parse =
            |cmd| serde_json::from_value::<OldCommand>(serde_json::to_value(cmd).unwrap());
        assert!(old_parse(Command::GetQueuePriorities).is_err());
        assert!(
            old_parse(Command::SetQueuePriority {
                ids: vec![TaskId(7)],
                prioritized: true
            })
            .is_err()
        );
        assert!(matches!(old_parse(Command::List), Ok(OldCommand::List)));
        assert!(matches!(
            old_parse(Command::Pause { id: TaskId(7) }),
            Ok(OldCommand::Pause { id: TaskId(7) })
        ));
    }

    #[test]
    fn old_window_can_read_relink_reply_and_rejects_unsolicited_new_tags() {
        #[derive(Deserialize)]
        #[serde(tag = "reply", rename_all = "snake_case")]
        enum OldReply {
            AwaitingLink { page: Option<String> },
            Ok,
        }
        let old_parse =
            |reply| serde_json::from_value::<OldReply>(serde_json::to_value(reply).unwrap());
        assert!(matches!(old_parse(Reply::Ok), Ok(OldReply::Ok)));
        let reply = Reply::AwaitingLink {
            page: Some("http://127.0.0.1/page".into()),
            session: Some("session_12345678".into()),
        };
        assert!(matches!(
            old_parse(reply),
            Ok(OldReply::AwaitingLink { page: Some(_) })
        ));
        assert!(
            old_parse(Reply::QueuePriorities {
                entries: Vec::new()
            })
            .is_err()
        );
        assert!(
            old_parse(Reply::CaptureResult {
                correlation: Some("intent-123".into()),
                disposition: "declined".into(),
                task: None,
                reused: false,
                possible_duplicate: false,
                candidate: None,
                reason: None,
            })
            .is_err()
        );
    }

    #[test]
    fn surroundings_without_after_parses_with_defaults_and_new_commands_round_trip() {
        let legacy = serde_json::json!({
            "startup": "on",
            "ffmpeg": true,
            "extension": false
        });
        let parsed: Surroundings = serde_json::from_value(legacy).unwrap();
        assert_eq!(parsed.startup, Startup::On);
        assert!(parsed.ffmpeg);
        assert!(!parsed.extension);
        assert_eq!(parsed.after, AfterStatus::default());
        assert_eq!(parsed.after.action, AfterAction::None);
        assert_eq!(parsed.after.countdown_secs, None);

        let armed = Surroundings {
            after: AfterStatus {
                action: AfterAction::Sleep,
                countdown_secs: None,
            },
            ..parsed.clone()
        };
        let armed_json = serde_json::to_value(armed).unwrap();
        assert_eq!(armed_json["after"], serde_json::json!({"action": "sleep"}));

        let counting = AfterStatus {
            action: AfterAction::Shutdown,
            countdown_secs: Some(42),
        };
        let counting_json = serde_json::to_value(counting).unwrap();
        assert_eq!(
            counting_json,
            serde_json::json!({"action": "shutdown", "countdown_secs": 42})
        );
        assert_eq!(
            serde_json::from_value::<AfterStatus>(counting_json).unwrap(),
            counting
        );

        for input in [
            serde_json::json!({"seq": 10, "cmd": "set_after_action", "action": "sleep"}),
            serde_json::json!({"seq": 11, "cmd": "set_after_action", "action": "shutdown"}),
            serde_json::json!({"seq": 12, "cmd": "set_after_action", "action": "none"}),
            serde_json::json!({"seq": 13, "cmd": "run_after_action_now"}),
            serde_json::json!({"seq": 14, "cmd": "unpack_extension"}),
        ] {
            let cmd: Envelope<Command> = serde_json::from_value(input.clone()).unwrap();
            assert_eq!(serde_json::to_value(cmd).unwrap(), input);
        }

        assert_eq!(parsed.extension_dir, None);
        assert_eq!(parsed.extension_version, None);
        let with_ext = Surroundings {
            extension_dir: Some(PathBuf::from(r"C:\Sluice\extension")),
            extension_version: Some("0.3.8".into()),
            ..Default::default()
        };
        let ext_json = serde_json::to_value(&with_ext).unwrap();
        assert_eq!(ext_json["extension_version"], "0.3.8");
        assert_eq!(
            serde_json::from_value::<Surroundings>(ext_json).unwrap(),
            with_ext
        );
    }

    #[test]
    fn wire_format_is_stable() {
        let c = Envelope {
            seq: 7,
            body: Command::Pause { id: TaskId(3) },
        };
        // Flattened together, so the envelope field must not be called "id".
        let s = serde_json::to_string(&c).unwrap();
        assert_eq!(
            serde_json::from_str::<Envelope<Command>>(&s).unwrap(),
            c,
            "{s}"
        );
    }

    #[test]
    fn debug_hides_secrets() {
        let mut r = RequestSpec::new("https://a.test/f?token=hunter2");
        r.headers.push(("Cookie".into(), "sid=hunter2".into()));
        assert!(!format!("{r:?}").contains("hunter2"));
        let change = PluginChange::Setting {
            name: "cookie".into(),
            value: "hunter2".into(),
        };
        assert!(!format!("{change:?}").contains("hunter2"));
    }
}

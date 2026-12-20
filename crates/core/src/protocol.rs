//! Messages on the named pipe: UTF-8 JSON, one message per line, at most `MAX_LINE` bytes.
//! Client sends `Envelope<Command>`, server answers with `ServerMessage::Reply` of the same `seq`.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::{
    CaptureMode, Error, NewTask, PluginView, ProbeInfo, RequestSpec, Resolved, Settings, TaskId,
    TaskKind, TaskView,
};

pub const PROTOCOL_VERSION: u32 = 1;
pub const MAX_LINE: usize = 4 * 1024 * 1024;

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
    },
    /// After the reply, this connection also receives `ServerMessage::Event`.
    Subscribe,
    /// State of the Neat Download Manager extension port.
    BridgeStatus,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reply", rename_all = "snake_case")]
pub enum Reply {
    Hello {
        version: u32,
        app_version: String,
        capture: CaptureMode,
        capture_min_bytes: u64,
        capture_skip_ext: Vec<String>,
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
    Settings {
        settings: Settings,
    },
    AwaitingLink {
        /// Page to open and click the download on again, if known.
        page: Option<String>,
    },
    Bridge {
        status: BridgeStatus,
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
    use super::*;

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

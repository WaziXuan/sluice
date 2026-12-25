use std::{fmt, path::PathBuf};

use serde::{Deserialize, Serialize};

use crate::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TaskId(pub u64);

impl fmt::Display for TaskId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// What to fetch, with the browser's headers (Cookie, Referer, User-Agent, ...).
/// `Debug` hides header values and the URL query because they can carry sign-ins.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestSpec {
    pub url: String,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    /// Form data of a POST download; `None` = GET.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post: Option<Vec<u8>>,
    /// `None` = the file as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sound: Option<Sound>,
}

/// What else to do about the sound of a video.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sound {
    /// It is a file of its own, to be put into the video.
    From(Box<RequestSpec>),
    /// Keep nothing but the sound.
    Only,
}

impl RequestSpec {
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            headers: Vec::new(),
            post: None,
            sound: None,
        }
    }
    /// The second link, when the sound comes from one.
    pub fn sound_link(&self) -> Option<&RequestSpec> {
        match &self.sound {
            Some(Sound::From(link)) => Some(link),
            _ => None,
        }
    }
    pub fn sound_only(&self) -> bool {
        self.sound == Some(Sound::Only)
    }
    /// URL without sign-in, query or fragment, safe for logs and error messages.
    pub fn safe_url(&self) -> String {
        let url = self.url.split(['?', '#']).next().unwrap_or("");
        let Some((scheme, rest)) = url.split_once("://") else {
            return url.to_string();
        };
        let (host, path) = match rest.find('/') {
            Some(at) => rest.split_at(at),
            None => (rest, ""),
        };
        match host.rsplit_once('@') {
            Some((_, host)) => format!("{scheme}://{host}{path}"),
            None => url.to_string(),
        }
    }
    /// The page the download was started from, when the browser told us.
    pub fn page_url(&self) -> Option<&str> {
        self.headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("referer"))
            .map(|(_, value)| value.as_str())
    }
}

impl fmt::Debug for RequestSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<&str> = self.headers.iter().map(|(k, _)| k.as_str()).collect();
        f.debug_struct("RequestSpec")
            .field("url", &self.safe_url())
            .field("header_names", &names)
            .field("post_bytes", &self.post.as_ref().map(Vec::len))
            .field("sound", &self.sound)
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    Http,
    Hls,
}

/// One quality of an HLS master playlist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Variant {
    /// Stable within one playlist; passed back in `NewTask::variant`.
    pub id: String,
    pub bandwidth: u64,
    pub resolution: Option<(u32, u32)>,
    pub codecs: Option<String>,
}

/// Result of looking at a link before downloading it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeInfo {
    pub kind: TaskKind,
    pub file_name: String,
    pub total: Option<u64>,
    /// Byte ranges work, so the task can be split and resumed.
    pub resumable: bool,
    pub content_type: Option<String>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    /// Best quality first; empty unless this is an HLS master playlist.
    #[serde(default)]
    pub variants: Vec<Variant>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewTask {
    pub request: RequestSpec,
    /// None = decide from the probe.
    #[serde(default)]
    pub kind: Option<TaskKind>,
    #[serde(default)]
    pub dir: Option<PathBuf>,
    #[serde(default)]
    pub file_name: Option<String>,
    #[serde(default)]
    pub connections: Option<u8>,
    #[serde(default)]
    pub variant: Option<String>,
    /// Bytes per second for this task alone; `None` or 0 = no limit of its own.
    #[serde(default)]
    pub speed_limit: Option<u64>,
    /// Add to the list without starting.
    #[serde(default)]
    pub paused: bool,
}

impl NewTask {
    /// A task with every choice left to the settings and the probe.
    pub fn new(request: RequestSpec) -> Self {
        Self {
            request,
            kind: None,
            dir: None,
            file_name: None,
            connections: None,
            variant: None,
            speed_limit: None,
            paused: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum TaskState {
    /// Waiting for the user to confirm (browser capture in `CaptureMode::Ask`).
    AwaitingConfirm,
    Queued,
    Probing,
    Running,
    /// HLS only: joining pieces or remuxing.
    Merging,
    Paused,
    Done,
    Failed {
        error: Error,
    },
}

impl TaskState {
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Probing | Self::Running | Self::Merging)
    }
    pub fn is_finished(&self) -> bool {
        matches!(self, Self::Done | Self::Failed { .. })
    }
}

/// One piece of the file, for the progress map in the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PieceView {
    pub start: u64,
    pub end: u64,
    pub done: u64,
    pub active: bool,
}

/// A queued task that lost the network and is tried again by itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitingRetry {
    pub at_unix: u64,
    pub error: Error,
}

/// Everything the window, CLI and MCP may know about a task. Carries no headers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskView {
    pub id: TaskId,
    pub kind: TaskKind,
    pub url: String,
    pub dir: PathBuf,
    pub file_name: String,
    #[serde(flatten)]
    pub state: TaskState,
    pub total: Option<u64>,
    pub done: u64,
    /// HLS: pieces finished / all pieces.
    pub pieces_done: Option<(u32, u32)>,
    pub bytes_per_sec: u64,
    pub eta_secs: Option<u64>,
    pub connections: u8,
    /// Bytes per second for this task alone; 0 = no limit of its own.
    #[serde(default)]
    pub speed_limit: u64,
    pub resumable: bool,
    #[serde(default)]
    pub pieces: Vec<PieceView>,
    #[serde(default)]
    pub variants: Vec<Variant>,
    pub created_unix: u64,
    pub finished_unix: Option<u64>,
    /// Only while `Queued`: it waits for the network.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry: Option<WaitingRetry>,
}

/// Stored form of a task. The store encrypts `request` at rest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskRecord {
    pub view: TaskView,
    pub request: RequestSpec,
    pub probe: Option<ProbeInfo>,
    pub variant: Option<String>,
    /// Engine-owned resume data; opaque to everyone else.
    pub checkpoint: Option<serde_json::Value>,
    #[serde(default)]
    pub wish: Wish,
}

/// What was asked for but can only be settled by looking at the link.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Wish {
    /// The kind was not given: HTTP first, HLS if the link says so.
    pub auto_kind: bool,
    /// The folder came from the settings, so it may become a category folder.
    pub auto_dir: bool,
    /// The name before extension and uniqueness.
    pub name: Option<String>,
    /// `name` is a page title; a dot in it does not start an extension.
    pub name_is_title: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CaptureMode {
    /// Show the confirm window first.
    #[default]
    Ask,
    /// Start at once in the default folder.
    Direct,
    /// Leave browser downloads alone; sniffing still works.
    Off,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ProxySetting {
    #[default]
    None,
    System,
    /// http://, https:// or socks5:// URL.
    Manual {
        url: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub download_dir: PathBuf,
    pub connections: u8,
    pub max_active: u8,
    /// Bytes per second for all tasks together; 0 = no limit.
    pub speed_limit: u64,
    /// What `speed_limit` was before the tray menu switched it off; 0 = never set.
    pub last_limit: u64,
    pub capture: CaptureMode,
    /// Browser downloads smaller than this stay in the browser.
    pub capture_min_bytes: u64,
    /// Extensions never taken from the browser, lower case without dot.
    pub capture_skip_ext: Vec<String>,
    /// Exact initiating hosts configured by the IPC owner. An empty map clears
    /// the rules; an omitted map in a settings update preserves them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capture_site_rules: Option<std::collections::BTreeMap<String, SiteCaptureRule>>,
    pub proxy: ProxySetting,
    /// Go without a manual proxy on this computer while it is not running. When false,
    /// nothing goes around a manual proxy.
    pub proxy_fallback: bool,
    pub remux_mp4: bool,
    pub notify_done: bool,
    /// Show a small window with the progress of each download from the browser.
    pub progress_window: bool,
    /// Show a small window with "open" and "open folder" when a download ends.
    pub done_window: bool,
    /// Sort downloads without a chosen folder into 视频, 音乐, ... below `download_dir`.
    pub category_folders: bool,
    /// Finished files get the date the server has for them, not the time of the download.
    pub server_date: bool,
    /// Sent when the browser gave none; empty = the built-in one.
    pub user_agent: String,
    /// Listen on 127.0.0.1:10007 for the Neat Download Manager browser extension.
    pub ndm_bridge: bool,
    /// Whether that extension shows its button on videos.
    pub ndm_panel: bool,
    /// Install new versions without asking. They are looked for either way.
    pub auto_update: bool,
    /// "zh-CN", "en" or "" to follow Windows.
    pub language: String,
}

impl Settings {
    fn fields(&self) -> serde_json::Map<String, serde_json::Value> {
        match serde_json::to_value(self) {
            Ok(serde_json::Value::Object(fields)) => fields,
            _ => Default::default(),
        }
    }

    /// The names of the fields that are not as in `other`.
    pub fn differing(&self, other: &Settings) -> Vec<String> {
        let (mine, theirs) = (self.fields(), other.fields());
        let mut names: Vec<String> = mine.keys().chain(theirs.keys()).cloned().collect();
        names.sort();
        names.dedup();
        names.retain(|name| mine.get(name) != theirs.get(name));
        names
    }

    /// These settings with the fields `only` taken from `new`. A name that is no field is an
    /// error: what it stands for would not be saved.
    pub fn with(&self, new: &Settings, only: &[String]) -> Result<Settings, crate::Error> {
        let (mut fields, new) = (self.fields(), new.fields());
        for name in only {
            if let Some(value) = new.get(name) {
                fields.insert(name.clone(), value.clone());
            } else if name != "capture_site_rules" {
                // Without site rules in an update the ones there are stay.
                let what = format!("没有名为“{name}”的设置");
                return Err(crate::Error::new(crate::ErrorKind::InvalidInput, what));
            }
        }
        serde_json::from_value(serde_json::Value::Object(fields))
            .map_err(|e| crate::Error::new(crate::ErrorKind::InvalidInput, e.to_string()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SiteCaptureRule {
    Ask,
    Direct,
    Browser,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            download_dir: PathBuf::new(),
            connections: 16,
            max_active: 3,
            speed_limit: 0,
            last_limit: 0,
            capture: CaptureMode::Ask,
            capture_min_bytes: 1024 * 1024,
            capture_skip_ext: Vec::new(),
            capture_site_rules: None,
            proxy: ProxySetting::None,
            proxy_fallback: true,
            remux_mp4: true,
            notify_done: true,
            progress_window: true,
            done_window: false,
            category_folders: false,
            server_date: false,
            user_agent: String::new(),
            ndm_bridge: true,
            ndm_panel: true,
            auto_update: false,
            language: String::new(),
        }
    }
}

/// File type groups for the sidebar and the optional folders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Video,
    Audio,
    Image,
    Document,
    Archive,
    Program,
    Other,
}

impl Category {
    pub const ALL: [Self; 7] = [
        Self::Video,
        Self::Audio,
        Self::Image,
        Self::Document,
        Self::Archive,
        Self::Program,
        Self::Other,
    ];

    /// By extension; playlists always become a video file.
    pub fn of(file_name: &str, kind: TaskKind) -> Self {
        if kind == TaskKind::Hls {
            return Self::Video;
        }
        let ext = match file_name.rsplit_once('.') {
            Some((stem, ext)) if !stem.is_empty() => ext.to_ascii_lowercase(),
            _ => return Self::Other,
        };
        match ext.as_str() {
            "mp4" | "mkv" | "webm" | "avi" | "mov" | "flv" | "ts" | "m2ts" | "wmv" | "m4v"
            | "mpg" | "mpeg" | "3gp" | "rmvb" | "rm" | "ogv" | "vob" | "m3u8" | "srt" | "ass"
            | "vtt" => Self::Video,
            "mp3" | "flac" | "wav" | "m4a" | "aac" | "ogg" | "opus" | "wma" | "ape" | "aiff"
            | "mid" | "midi" => Self::Audio,
            "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "svg" | "tif" | "tiff" | "heic"
            | "avif" | "ico" | "psd" | "raw" => Self::Image,
            "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "md" | "csv"
            | "epub" | "mobi" | "azw3" | "rtf" | "odt" | "ods" | "odp" | "json" | "xml"
            | "html" | "tex" | "djvu" => Self::Document,
            "zip" | "rar" | "7z" | "tar" | "gz" | "bz2" | "xz" | "zst" | "tgz" | "txz" | "cab"
            | "lz" | "lzma" | "iso" | "img" | "wim" => Self::Archive,
            "exe" | "msi" | "msix" | "appx" | "msixbundle" | "apk" | "dmg" | "pkg" | "deb"
            | "rpm" | "appimage" | "jar" | "bat" | "cmd" | "ps1" | "sh" | "vsix" | "crx" => {
                Self::Program
            }
            _ => Self::Other,
        }
    }

    /// Folder below the download folder.
    pub fn folder(self, english: bool) -> &'static str {
        match (self, english) {
            (Self::Video, false) => "视频",
            (Self::Audio, false) => "音乐",
            (Self::Image, false) => "图片",
            (Self::Document, false) => "文档",
            (Self::Archive, false) => "压缩包",
            (Self::Program, false) => "程序",
            (Self::Other, false) => "其他",
            (Self::Video, true) => "Video",
            (Self::Audio, true) => "Music",
            (Self::Image, true) => "Images",
            (Self::Document, true) => "Documents",
            (Self::Archive, true) => "Archives",
            (Self::Program, true) => "Programs",
            (Self::Other, true) => "Other",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_url_drops_sign_in_query_and_fragment() {
        for (url, safe) in [
            ("https://a.test/f.zip?token=x#y", "https://a.test/f.zip"),
            (
                "ftp://me:p%40ss@a.test:21/d/f.zip",
                "ftp://a.test:21/d/f.zip",
            ),
            ("https://me:pw@a.test", "https://a.test"),
            ("https://a.test/@user/f.zip", "https://a.test/@user/f.zip"),
            ("nonsense", "nonsense"),
        ] {
            assert_eq!(RequestSpec::new(url).safe_url(), safe);
        }
    }

    #[test]
    fn categories_follow_the_extension() {
        for (name, want) in [
            ("a.MP4", Category::Video),
            ("a.tar.gz", Category::Archive),
            ("setup.exe", Category::Program),
            ("a.flac", Category::Audio),
            (".gitignore", Category::Other),
            ("README", Category::Other),
            ("论文.pdf", Category::Document),
        ] {
            assert_eq!(Category::of(name, TaskKind::Http), want, "{name}");
        }
        assert_eq!(Category::of("index", TaskKind::Hls), Category::Video);
    }

    /// Two places start from the same settings and each changes one field. For every two
    /// fields both changes last; for the same field the later one does.
    #[test]
    fn changes_to_different_settings_do_not_undo_each_other() {
        let old = Settings::default();
        let new = Settings {
            download_dir: "D:/x".into(),
            connections: 5,
            max_active: 7,
            speed_limit: 9,
            last_limit: 7,
            capture: CaptureMode::Off,
            capture_min_bytes: 1,
            capture_skip_ext: vec!["iso".into()],
            capture_site_rules: Some([("a.test".to_string(), SiteCaptureRule::Ask)].into()),
            proxy: ProxySetting::System,
            proxy_fallback: false,
            remux_mp4: false,
            notify_done: false,
            progress_window: false,
            done_window: true,
            category_folders: true,
            server_date: true,
            user_agent: "me".into(),
            ndm_bridge: false,
            ndm_panel: false,
            auto_update: true,
            language: "en".into(),
        };
        let names = new.differing(&old);
        assert_eq!(names.len(), 22, "every field: {names:?}");
        for a in &names {
            let first = old.with(&new, std::slice::from_ref(a)).unwrap();
            assert_eq!(first.differing(&old), [a.as_str()]);
            for b in &names {
                let both = first.with(&new, std::slice::from_ref(b)).unwrap();
                let mut want = vec![a.clone(), b.clone()];
                want.sort();
                want.dedup();
                assert_eq!(both.differing(&old), want);
            }
        }
        assert_eq!(old.with(&new, &[]).unwrap(), old);
        assert_eq!(old.with(&new, &names).unwrap(), new);
        // Leaving out the site rules keeps them.
        assert_eq!(new.with(&old, &["capture_site_rules".into()]).unwrap(), new);
        assert!(old.with(&new, &["speed_limits".into()]).is_err());
    }

    #[test]
    fn old_settings_files_get_the_new_defaults() {
        let s: Settings = serde_json::from_str(r#"{"connections":8}"#).unwrap();
        assert_eq!(s.connections, 8);
        assert!(
            s.ndm_bridge
                && s.ndm_panel
                && !s.category_folders
                && !s.server_date
                && !s.done_window
                && s.progress_window
        );
    }
}

/// A plugin as the window shows it. Sign-ins in its settings are left out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginView {
    /// `author@name`.
    pub id: String,
    pub title: String,
    pub author: String,
    pub description: String,
    pub version: String,
    /// Folder or GitHub address it came from.
    pub source: String,
    /// Names exactly what was read; installing refuses anything else.
    pub digest: String,
    pub enabled: bool,
    /// Address patterns of the links it handles.
    pub links: Vec<String>,
    /// Sites it may reach; `*` = all.
    pub sites: Vec<String>,
    /// Sites it needs at least; they cannot be taken away one by one.
    pub own_sites: Vec<String>,
    /// Version installed now, when this one was only looked at.
    pub installed: Option<String>,
    /// Parts of Gopeed it uses that Sluice does not have.
    pub missing: Vec<String>,
    pub settings: Vec<PluginSetting>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginSetting {
    pub name: String,
    pub title: String,
    pub description: String,
    /// `string`, `number` or `boolean`.
    pub kind: String,
    /// `Null` for a sign-in.
    pub value: serde_json::Value,
    pub secret: bool,
    /// It has a value, also when that is not shown.
    pub filled: bool,
    pub options: Vec<PluginOption>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginOption {
    pub label: String,
    pub value: serde_json::Value,
}

/// What a plugin made of a link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resolved {
    /// The plugin's title.
    pub plugin: String,
    /// Folder for several files.
    pub name: String,
    pub files: Vec<ResolvedFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedFile {
    pub name: String,
    /// Folders below `Resolved::name`, with `/` between them.
    pub path: String,
    pub size: Option<u64>,
    pub request: RequestSpec,
}

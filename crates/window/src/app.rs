//! Application state. The window draws a mirror of the daemon's tasks; every command
//! goes through the background worker in `backend`.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Duration;

use eframe::egui::{self, Key, Modifiers, TextureHandle};
use sluice_core::protocol::{
    AfterAction, AfterStatus, BridgeStatus, Command, PluginChange, Reply, Startup, Surroundings,
    UpdateStatus,
};
use sluice_core::{
    ErrorKind, NewTask, ProbeInfo, ProxySetting, RequestSpec, Settings, TaskId, TaskState, TaskView,
};

use crate::backend::{Backend, Incoming, ReplyError, Sequencer, WorkerMsg};
use crate::batch::ProbeResult;
use crate::i18n::Lang;
use crate::model::{self, Filter, Op, ProxyForm, Selection, Sort};
use crate::place::Saved;
use crate::play::Play;
use crate::shot::Shots;
use crate::theme::Tone;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Mode {
    #[default]
    Main,
    /// Asks about a download the browser handed over.
    Confirm(TaskId),
    /// Follows a download to its end.
    Progress(TaskId),
    /// Says that a download is complete.
    Done(TaskId),
    /// Countdown before sleeping or shutting down after all downloads finish.
    AfterAll,
}

#[derive(Clone, Default)]
pub struct Options {
    pub mode: Mode,
    pub focus: Option<TaskId>,
    pub play: Option<String>,
    pub live: bool,
    pub shot: Option<PathBuf>,
    pub theme: Option<String>,
    pub size: Option<String>,
    pub lang: Option<String>,
    pub updated: Option<String>,
    /// How the main window was left; `None` when that is not to be touched.
    pub saved: Option<Saved>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum View {
    List,
    Plugins,
    Settings,
}

/// Version of this desktop build, matched against unpacked `extension/manifest.json`.
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// True when `current` is strictly older than `target` (or unparseable and different).
pub(crate) fn version_older(current: &str, target: &str) -> bool {
    let parse = |v: &str| -> Option<[u64; 3]> {
        let mut it = v.trim().trim_start_matches('v').split('.');
        let a = it.next()?.parse().ok()?;
        let b = it.next()?.parse().ok()?;
        let c = it.next()?.parse().ok()?;
        it.next().is_none().then_some([a, b, c])
    };
    match (parse(current), parse(target)) {
        (Some(cur), Some(tgt)) => cur < tgt,
        _ => current.trim() != target.trim(),
    }
}

/// What a request was for, so its answer reaches the right place.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Intent {
    Other,
    Add,
    /// Both name their task: another one's dialog may be open when the answer comes.
    Relink(TaskId),
    AwaitLink(TaskId),
    Remove(TaskId),
    /// A removed task pauses, or goes on after an undo.
    Hold,
    Settings,
    /// Quick speed-limit toggle from the sidebar traffic card; preserves unsaved form drafts.
    SpeedLimit,
    Bridge,
    Surroundings,
    /// One-click unpack or update of the embedded browser extension folder.
    UnpackExtension {
        copy_path: bool,
        reveal_folder: bool,
        is_update: bool,
    },
    /// The switch for starting with Windows.
    Startup,
    /// Post-download sleep/shutdown command.
    After,
    Update,
    Tune,
    /// The small window's question about its task.
    Load,
    /// Something on the plugin page; its answer goes there.
    Plugin,
    /// What a plugin makes of the link in the new-download dialog.
    Resolve,
    /// How large a link of the batch dialog is.
    Size,
    /// Sites a plugin asked for were approved; its link is tried again.
    Allow,
    /// Something the small window does before it closes.
    Small,
    /// Something it does and stays.
    SmallStep,
}

/// What a row, a menu or the details panel asks for.
#[derive(Clone, Debug)]
pub enum Act {
    Priority(Vec<TaskId>, bool),
    Open(TaskId),
    OpenFolder(TaskId),
    CopyLinks(Vec<TaskId>),
    ProxySettings,
    Relink(TaskId),
    Again(Vec<TaskId>),
    Pause(Vec<TaskId>),
    Resume(Vec<TaskId>),
    Remove(Vec<TaskId>),
    RemoveFiles(Vec<TaskId>),
}

/// The folder dialog runs on a thread of its own; its answer arrives here.
#[derive(Default)]
pub struct FolderPick(Option<Receiver<PathBuf>>);

impl FolderPick {
    pub fn open(&mut self, ctx: &egui::Context, start: PathBuf, title: &'static str) {
        if self.0.is_some() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let mut dialog = rfd::FileDialog::new().set_title(title);
            if start.is_dir() {
                dialog = dialog.set_directory(start);
            }
            if let Some(folder) = dialog.pick_folder() {
                let _ = tx.send(folder);
            }
            drop(tx);
            ctx.request_repaint();
        });
        self.0 = Some(rx);
    }

    pub fn is_open(&self) -> bool {
        self.0.is_some()
    }

    pub fn poll(&mut self) -> Option<PathBuf> {
        match self.0.as_ref()?.try_recv() {
            Ok(folder) => {
                self.0 = None;
                Some(folder)
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                self.0 = None;
                None
            }
        }
    }
}

/// A save or open file dialog runs on a thread of its own; its answer arrives here.
#[derive(Default)]
pub struct FilePick(Option<Receiver<PathBuf>>);

impl FilePick {
    pub fn open_save(&mut self, ctx: &egui::Context, file_name: &'static str, title: &'static str) {
        if self.0.is_some() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let dialog = rfd::FileDialog::new()
                .set_title(title)
                .add_filter("JSON", &["json"])
                .set_file_name(file_name);
            if let Some(path) = dialog.save_file() {
                let _ = tx.send(path);
            }
            drop(tx);
            ctx.request_repaint();
        });
        self.0 = Some(rx);
    }

    pub fn open_load(&mut self, ctx: &egui::Context, title: &'static str) {
        if self.0.is_some() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let dialog = rfd::FileDialog::new()
                .set_title(title)
                .add_filter("JSON", &["json"]);
            if let Some(path) = dialog.pick_file() {
                let _ = tx.send(path);
            }
            drop(tx);
            ctx.request_repaint();
        });
        self.0 = Some(rx);
    }

    pub fn poll(&mut self) -> Option<PathBuf> {
        match self.0.as_ref()?.try_recv() {
            Ok(path) => {
                self.0 = None;
                Some(path)
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                self.0 = None;
                None
            }
        }
    }
}

/// The new-download dialog.
#[derive(Default)]
pub struct NewPanel {
    pub(crate) batch: Option<crate::batch::Dialog>,
    pub links: String,
    pub focus: bool,
    pub probe_seq: Option<u64>,
    pub probe: Option<ProbeInfo>,
    pub probe_error: Option<String>,
    /// What was last asked about, sign-in included.
    pub probed: String,
    pub probe_at: Option<f64>,
    pub plugin: crate::scripts::Found,
    pub file_name: String,
    pub name_edited: bool,
    /// `None` = the folder from the settings.
    pub dir: Option<PathBuf>,
    pub folder: FolderPick,
    pub variant: Option<String>,
    pub more: bool,
    pub user: String,
    pub password: String,
    pub referer: String,
    pub connections: u8,
    pub speed_limit: u64,
    /// What was asked for and has no answer yet. Until then the dialog stays.
    pub(crate) adding: Option<Adding>,
    /// Why some of it was not added.
    pub failed: Option<String>,
}

/// Downloads on their way to the service. Those it does not take stay in the dialog.
#[derive(Debug, Default)]
pub(crate) struct Adding {
    /// The requests, and what each is for: the place of its link, file or row.
    left: HashMap<u64, usize>,
    added: BTreeSet<usize>,
    failed: BTreeSet<usize>,
    why: Option<String>,
    links: Vec<String>,
    paused: bool,
    since: f64,
}

impl Adding {
    /// It takes long enough to say so. Usually the answer is there at once.
    pub fn slow(&self, now: f64) -> bool {
        now - self.since >= ADDING_SHOWN
    }
}

/// Seconds before a dialog shows that it waits for the service.
pub(crate) const ADDING_SHOWN: f64 = 0.15;

impl NewPanel {
    /// One task for each link chosen in the batch dialog, with the number of its row.
    fn batch_tasks(&self) -> Vec<(usize, NewTask)> {
        let Some(batch) = &self.batch else {
            return Vec::new();
        };
        let dir = batch.dir().map(PathBuf::from).or_else(|| self.dir.clone());
        let chosen = batch.chosen().into_iter();
        chosen
            .map(|(number, link, name)| {
                let mut task = NewTask::new(self.request(&link));
                task.dir = dir.clone();
                task.file_name = name;
                task.connections = Some(self.connections);
                task.speed_limit = (self.speed_limit > 0).then_some(self.speed_limit);
                (number, task)
            })
            .collect()
    }

    /// The request for one link, with what was filled in under "more options".
    pub fn request(&self, link: &str) -> RequestSpec {
        let url = model::with_sign_in(link, self.user.trim(), &self.password);
        let mut request = RequestSpec::new(url);
        let referer = self.referer.trim();
        if model::looks_like_url(referer) {
            request.headers.push(("Referer".into(), referer.into()));
        }
        request
    }
}

/// The replace-link dialog.
pub struct RelinkDialog {
    pub id: TaskId,
    pub link: String,
    pub invalid: bool,
    /// The new link is being checked.
    pub busy: bool,
    /// Waiting for the browser to hand one over.
    pub waiting: bool,
    pub error: Option<String>,
    pub focus: bool,
}

/// Tasks taken off the list but not yet removed, so that undo loses nothing.
#[derive(Clone, Debug, Default)]
pub struct Removal {
    pub ids: Vec<TaskId>,
    /// Those that were at work and go on after an undo.
    pub resume: Vec<TaskId>,
}

/// A note at the bottom right.
pub struct Toast {
    pub id: u64,
    pub text: String,
    pub tone: Tone,
    pub until: f64,
    pub undo: Option<Removal>,
}

/// State of the small confirm and done windows.
pub struct Small {
    pub id: TaskId,
    pub task: Option<TaskView>,
    pub file_name: String,
    pub name_edited: bool,
    pub dir: Option<PathBuf>,
    pub folder: FolderPick,
    pub variant: Option<String>,
    /// "Start right away from now on" is ticked.
    pub always: bool,
    pub error: Option<String>,
    /// Requests still to be answered before the window closes.
    pub waiting: usize,
    pub gone: bool,
    pub closing: bool,
    /// Goes on as the progress window once the requests are answered.
    pub follow: bool,
    /// What to say when the service refuses what was asked last, and when that was.
    pub failing: &'static str,
    pub sent_at: f64,
    /// Since when "Cancel download" asks again.
    pub cancel_since: Option<f64>,
    /// Which buttons are shown, and since when if there were others before.
    pub buttons: Option<(u8, f64)>,
    /// Since when the keyboard is the question's, and whether its keys count by now.
    pub asked_since: Option<f64>,
    pub keys_count: bool,
    /// The height its content was last given.
    pub fitted: f32,
    /// The title last given to the window.
    pub title: String,
    /// Where the window was before it got another size: it keeps its lower right corner.
    /// With the time, because a size it has already changes nothing.
    pub resized: Option<(crate::place::Area, f64)>,
    pub opened: Option<f64>,
    /// Since when a finished progress window has been left alone.
    pub idle_since: Option<f64>,
    /// Seconds until it closes by itself; infinite while the mouse is over it.
    pub closes_in: Option<f64>,
}

impl Small {
    pub(crate) fn new(id: TaskId) -> Self {
        Small {
            id,
            task: None,
            file_name: String::new(),
            name_edited: false,
            dir: None,
            folder: FolderPick::default(),
            variant: None,
            always: false,
            error: None,
            waiting: 0,
            gone: false,
            closing: false,
            follow: false,
            failing: "",
            sent_at: 0.0,
            cancel_since: None,
            buttons: None,
            asked_since: None,
            keys_count: false,
            fitted: 0.0,
            title: String::new(),
            resized: None,
            opened: None,
            idle_since: None,
            closes_in: None,
        }
    }

    pub fn apply(&mut self, task: &TaskView) {
        if !self.name_edited && !task.file_name.is_empty() {
            self.file_name = task.file_name.clone();
        }
        // What was refused before is no news once the download has gone on.
        let state = |t: &TaskView| std::mem::discriminant(&t.state);
        if self.task.as_ref().map(state) != Some(state(task)) {
            self.error = None;
        }
        self.task = Some(task.clone());
    }
}

/// The settings page's own copy, saved shortly after each change.
pub struct SettingsForm {
    pub draft: Settings,
    pub proxy: ProxyForm,
    pub skip: String,
    pub due: Option<f64>,
    pub folder: FolderPick,
    pub export_pick: FilePick,
    pub import_pick: FilePick,
    /// What the service has, as far as it is known. Where the page differs, the user did it.
    base: Settings,
    /// Saves that have no answer yet, the oldest first; also those cut off with the connection.
    sent: Vec<Settings>,
    /// The fields that saves without an answer are about. A later save names them again:
    /// it may set one back, or follow one that is refused.
    touched: Vec<String>,
    /// What the service had when it last said so while a save was on its way.
    heard: Option<Settings>,
    /// The last save did not work: what is on the page is not what the service has.
    pub unsaved: bool,
    /// When the service said that it has what is on the page.
    pub saved_at: Option<f64>,
    /// The service has said what its settings are. Before that nothing is saved: it would
    /// put everything else back to what this window started with.
    known: bool,
}

impl SettingsForm {
    fn new(settings: &Settings) -> Self {
        SettingsForm {
            base: settings.clone(),
            sent: Vec::new(),
            touched: Vec::new(),
            heard: None,
            unsaved: false,
            saved_at: None,
            known: false,
            draft: settings.clone(),
            proxy: match &settings.proxy {
                ProxySetting::Manual { url } => ProxyForm::parse(url),
                _ => ProxyForm::default(),
            },
            skip: settings.capture_skip_ext.join(", "),
            due: None,
            folder: FolderPick::default(),
            export_pick: FilePick::default(),
            import_pick: FilePick::default(),
        }
    }

    /// The page as the service has it. File and folder pickers that are open still count.
    fn renew(&mut self, settings: &Settings) {
        let new = SettingsForm::new(settings);
        let old = std::mem::replace(self, new);
        (
            self.folder,
            self.export_pick,
            self.import_pick,
            self.known,
            self.saved_at,
        ) = (
            old.folder,
            old.export_pick,
            old.import_pick,
            old.known,
            old.saved_at,
        );
    }

    /// The service has other settings now. What the user changed here stays, field by field:
    /// whatever is not as it was before, or not as it was sent since.
    fn rebase(&mut self, new: &Settings) {
        let mine = self.result(&self.base);
        let old = std::mem::replace(&mut self.base, new.clone());
        let sent = std::mem::take(&mut self.sent);
        let olds: Vec<&Settings> = sent.iter().chain([&old]).collect();
        if olds.iter().all(|s| s.proxy == mine.proxy) && new.proxy != old.proxy && !self.proxy_bad()
        {
            self.proxy = SettingsForm::new(new).proxy;
        }
        let skips = |s: &Settings| s.capture_skip_ext == mine.capture_skip_ext;
        if olds.iter().all(|s| skips(s)) && !skips(new) {
            self.skip = new.capture_skip_ext.join(", ");
        }
        let (proxy, agent) = (self.draft.proxy.clone(), self.draft.user_agent.clone());
        let unfinished = self.proxy_bad();
        self.draft = merged(&olds, &mine, new);
        if unfinished {
            self.draft.proxy = proxy;
        }
        if agent.trim() == self.draft.user_agent {
            self.draft.user_agent = agent;
        }
    }

    pub fn proxy_bad(&self) -> bool {
        matches!(self.draft.proxy, ProxySetting::Manual { .. }) && self.proxy.url().is_none()
    }

    /// What is to be saved. An unfinished proxy address leaves the old proxy in use.
    fn result(&self, old: &Settings) -> Settings {
        let mut settings = self.draft.clone();
        if matches!(settings.proxy, ProxySetting::Manual { .. }) {
            settings.proxy = match self.proxy.url() {
                Some(url) => ProxySetting::Manual { url },
                None => old.proxy.clone(),
            };
        }
        settings.capture_skip_ext = self
            .skip
            .split([',', '，', ' ', ';', '、'])
            .map(|s| s.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        settings.user_agent = settings.user_agent.trim().to_string();
        settings
    }
}

/// `new` with every field in which `mine` differs from one of the `old` ones.
fn merged(old: &[&Settings], mine: &Settings, new: &Settings) -> Settings {
    use serde_json::{Value, from_value, to_value};
    let fields = |s: &Settings| to_value(s).ok();
    let old: Option<Vec<Value>> = old.iter().map(|s| fields(s)).collect();
    let (Some(old), Some(Value::Object(changed)), Some(mut out)) = (old, fields(mine), fields(new))
    else {
        return mine.clone();
    };
    for (name, value) in changed {
        if old.iter().any(|s| s.get(&name) != Some(&value)) {
            out[&name] = value;
        }
    }
    from_value(out).unwrap_or_else(|_| mine.clone())
}

/// A change to one task that is sent once the value has settled.
pub struct Tuning {
    pub id: TaskId,
    pub connections: u8,
    pub speed_limit: u64,
    pub due: f64,
}

pub struct App {
    pub mode: Mode,
    pub demo: bool,
    pub lang: Lang,
    pub tasks: Vec<TaskView>,
    index: HashMap<TaskId, usize>,
    /// Removed here, but still to be undone.
    hidden: BTreeSet<TaskId>,
    pub visible: Vec<TaskId>,
    pub dirty_list: bool,
    pub settings: Settings,
    pub form: SettingsForm,
    pub bridge: Option<BridgeStatus>,
    bridge_at: f64,
    /// What the service found on this computer. `None`: not known yet.
    pub around: Option<Surroundings>,
    around_at: f64,
    /// Highest `seq` whose `Reply::Surroundings` was applied, guarding against late poll replies.
    around_seq: u64,
    /// True once `Mode::AfterAll` has received at least one `Surroundings` reply.
    after_seen: bool,
    pub update: Option<UpdateStatus>,
    pub update_at: f64,
    /// Since when the service is away to be replaced.
    pub updating: Option<f64>,
    /// The place of this window is to be written down when it closes.
    keeps_place: bool,
    /// The version of the service that the window before this one closed for.
    pub updated: Option<String>,
    pub backend: Option<Backend>,
    pub connected: bool,
    pub priorities: Option<crate::priority_ui::Priorities>,
    /// `None` = still connecting; empty = the daemon simply isn't running.
    pub offline_reason: Option<String>,
    seq: Sequencer,
    pub(crate) pending: HashMap<u64, Intent>,
    pub view: View,
    /// The open section of the settings page.
    pub section: usize,
    pub plugins: crate::plugins::Plugins,
    pub categories: Option<bool>,
    pub filter: Filter,
    pub search: String,
    pub sort: Sort,
    pub reverse: bool,
    /// Rows the list has room for: how far a page key goes.
    pub page: usize,
    pub selection: Selection,
    /// The box being pulled over the list.
    pub pull: Option<Pull>,
    /// Files queued by a drag-out hotspot to start after the UI frame finishes.
    pub(crate) pending_drag: Vec<PathBuf>,
    #[cfg(test)]
    pub(crate) dragged_files: Vec<Vec<PathBuf>>,
    #[cfg(test)]
    pub(crate) opened_folders: Vec<TaskId>,
    #[cfg(test)]
    pub(crate) opened_paths: Vec<PathBuf>,
    pub details_open: bool,
    pub details_height: f32,
    pub scroll_to: Option<TaskId>,
    /// The row that has the keyboard focus.
    pub row_focus: Option<egui::Id>,
    /// That row stays in view while the details open.
    pub keep_shown: bool,
    /// The chosen row is on the screen in full.
    pub in_sight: bool,
    /// Until when the details stay as they are, for the second half of a double click.
    pub details_wait: Option<f64>,
    /// Whether they were open, and at full height, before that.
    pub details_was: (bool, bool),
    /// What they showed last, for the moment in which they close.
    pub details_last: Vec<TaskId>,
    /// The row whose menu was opened with the keyboard, and for how many frames it is open.
    pub menu_at: Option<(TaskId, u8)>,
    /// A text field had the keyboard in the last frame.
    typing: bool,
    pub tuning: Option<Tuning>,
    pub new_panel: Option<NewPanel>,
    clipboard: Clipboard,
    pub relink: Option<RelinkDialog>,
    pub confirm_delete: Option<Vec<TaskId>>,
    pub pending_focus: Option<TaskId>,
    pub toasts: Vec<Toast>,
    toast_seq: u64,
    toast_at: Option<f64>,
    pub toast_hover: bool,
    pub small: Option<Small>,
    play: Option<Play>,
    pub shots: Option<Shots>,
    pub tour: Option<crate::tour::Tour>,
    title_dark: Option<bool>,
    pub logo: Option<TextureHandle>,
    pub now: f64,
}

/// Whether the new download dialog waits to see a copied link.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Clipboard {
    Left,
    Wanted,
    Asked,
}

/// A box pulled over the list with the mouse to select tasks.
pub struct Pull {
    /// Where it began: x on the screen, y from the top of the first row.
    pub from: egui::Pos2,
    /// The pointer, also while it is outside the window.
    pub to: egui::Pos2,
    pub mods: model::Mods,
    /// The selection to go back to with Esc.
    pub before: Selection,
}

pub const SEARCH_ID: &str = "search";

/// Notes without an undo that are kept, and notes of any kind on the screen.
const MAX_NOTES: usize = 3;
const MAX_SHOWN: usize = 5;

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, opt: Options) -> Self {
        let ctx = &cc.egui_ctx;
        crate::theme::install_fonts(ctx);
        crate::theme::apply_style(ctx, opt.theme.as_deref().map(|t| t == "dark"));
        let acted = opt.play.is_some() || opt.shot.is_some();
        let demo = acted && !opt.live;
        let dir = r"C:\Downloads";
        let settings = if demo {
            crate::demo::demo_settings(dir)
        } else {
            Settings::default()
        };
        let keeps_place = opt.saved.is_some();
        let saved = opt.saved.unwrap_or_default();
        if saved.maximized {
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
        }
        let mut app = App {
            mode: opt.mode,
            demo,
            lang: opt
                .lang
                .as_deref()
                .and_then(Lang::from_code)
                .unwrap_or_else(|| Lang::pick("", crate::win::system_lang_zh())),
            tasks: Vec::new(),
            index: HashMap::new(),
            hidden: BTreeSet::new(),
            visible: Vec::new(),
            dirty_list: true,
            form: SettingsForm::new(&settings),
            settings,
            bridge: demo.then_some(BridgeStatus::Listening { browsers: 1 }),
            bridge_at: 0.0,
            around: demo.then_some(Surroundings {
                startup: Startup::On,
                ffmpeg: true,
                extension: true,
                extension_dir: Some(
                    r"C:\Users\Demo\AppData\Local\Programs\Sluice\extension".into(),
                ),
                extension_version: Some(APP_VERSION.into()),
                after: if opt.mode == Mode::AfterAll {
                    AfterStatus {
                        action: AfterAction::Sleep,
                        countdown_secs: Some(45),
                    }
                } else {
                    AfterStatus::default()
                },
            }),
            around_at: 0.0,
            around_seq: 0,
            after_seen: false,
            update: None,
            update_at: 0.0,
            updating: None,
            keeps_place,
            updated: opt.updated,
            backend: None,
            connected: demo,
            priorities: None,
            offline_reason: None,
            seq: Sequencer::new(),
            pending: HashMap::new(),
            view: View::List,
            section: 0,
            categories: saved.categories,
            plugins: crate::plugins::Plugins::new(demo || opt.mode != Mode::Main),
            filter: Filter::All,
            search: String::new(),
            sort: saved.sort,
            reverse: saved.reverse,
            page: 1,
            selection: Selection::default(),
            pull: None,
            pending_drag: Vec::new(),
            #[cfg(test)]
            dragged_files: Vec::new(),
            #[cfg(test)]
            opened_folders: Vec::new(),
            #[cfg(test)]
            opened_paths: Vec::new(),
            details_open: !saved.details_closed,
            details_height: 0.0,
            scroll_to: None,
            row_focus: None,
            keep_shown: false,
            in_sight: false,
            details_wait: None,
            details_was: (false, false),
            details_last: Vec::new(),
            menu_at: None,
            typing: false,
            tuning: None,
            new_panel: None,
            clipboard: Clipboard::Left,
            relink: None,
            confirm_delete: None,
            pending_focus: opt.focus,
            toasts: Vec::new(),
            toast_seq: 0,
            toast_at: None,
            toast_hover: false,
            small: match opt.mode {
                Mode::Main => None,
                Mode::Confirm(id) | Mode::Progress(id) | Mode::Done(id) => Some(Small::new(id)),
                Mode::AfterAll => Some(Small::new(TaskId(0))),
            },
            play: opt.play.as_deref().map(Play::load),
            shots: acted.then(|| Shots::new(true)),
            tour: None,
            title_dark: None,
            logo: None,
            now: 0.0,
        };
        app.form.known = demo;
        if demo {
            app.start_demo(opt.shot, dir);
        } else {
            let backend = crate::backend::start();
            backend.attach_ctx(ctx.clone());
            app.backend = Some(backend);
            app.load_small();
        }
        if app.updated.is_some() {
            let text = app.lang.updated(env!("CARGO_PKG_VERSION"));
            app.toast(text, Tone::Green);
        }
        app
    }

    fn start_demo(&mut self, shots: Option<PathBuf>, dir: &str) {
        match self.mode {
            Mode::Main => self.replace_tasks(crate::demo::demo_tasks(dir)),
            Mode::Confirm(id) => {
                let task = crate::demo::demo_confirm_task(id, dir);
                self.small.as_mut().unwrap().apply(&task);
            }
            Mode::Progress(id) => {
                let task = crate::demo::demo_progress_task(id, dir);
                self.small.as_mut().unwrap().apply(&task);
            }
            Mode::Done(id) => {
                let task = crate::demo::demo_done_task(id, dir);
                self.small.as_mut().unwrap().apply(&task);
            }
            Mode::AfterAll => {}
        }
        self.tour = shots.map(|dir| crate::tour::Tour::new(dir, self.mode));
    }

    fn load_small(&mut self) {
        if self.mode == Mode::AfterAll {
            self.request(Command::Surroundings, Intent::Surroundings);
        } else if let Some(id) = self.small.as_ref().map(|s| s.id) {
            self.request(Command::Get { id }, Intent::Load);
        }
    }

    pub fn request(&mut self, command: Command, intent: Intent) -> u64 {
        let req = self.seq.make(command);
        let seq = req.seq;
        if let Some(b) = &self.backend {
            self.pending.insert(seq, intent);
            b.request(req);
        }
        seq
    }

    // ------------------------------------------------------------ notes

    pub fn toast(&mut self, text: impl Into<String>, tone: Tone) {
        self.note(text.into(), tone, None);
    }

    fn note(&mut self, text: String, tone: Tone, undo: Option<Removal>) {
        // Saying the same again only keeps it up longer.
        if undo.is_none() {
            self.toasts.retain(|t| t.undo.is_some() || t.text != text);
        }
        let secs = match (tone, &undo) {
            // An error stays until it has been read.
            (Tone::Red, _) => f64::INFINITY,
            (_, Some(_)) => 10.0,
            _ => 6.0,
        };
        self.toast_seq = self.toast_seq.wrapping_add(1);
        self.toasts.push(Toast {
            id: self.toast_seq,
            text,
            tone,
            until: self.now + secs,
            undo,
        });
        // The oldest makes room, but never one with an undo: that would remove its tasks.
        let plain = |t: &Toast| t.undo.is_none();
        if self.toasts.iter().filter(|t| plain(t)).count() > MAX_NOTES
            && let Some(oldest) = self.toasts.iter().position(plain)
        {
            self.toasts.remove(oldest);
        }
    }

    /// The notes there is room for. Of many undos the newest are shown; the others wait
    /// behind them, still on offer.
    pub fn notes_shown(&self) -> Vec<usize> {
        let undos = self.toasts.iter().filter(|t| t.undo.is_some()).count();
        let mut skip = undos.saturating_sub(MAX_SHOWN - (self.toasts.len() - undos));
        let shown = self.toasts.iter().enumerate().filter(|(_, t)| {
            let behind = t.undo.is_some() && skip > 0;
            skip -= usize::from(behind);
            !behind
        });
        shown.map(|(i, _)| i).collect()
    }

    /// The note goes, and with it the chance to undo.
    pub fn drop_toast(&mut self, i: usize) {
        if let Some(removal) = self.toasts.remove(i).undo {
            self.remove_now(&removal.ids, false);
        }
    }

    fn expire_toasts(&mut self, ctx: &egui::Context) {
        let dt = self
            .toast_at
            .map(|prev| (self.now - prev).max(0.0))
            .unwrap_or(0.0);
        self.toast_at = Some(self.now);
        if std::mem::take(&mut self.toast_hover) {
            // Under the pointer they stay, so "undo" never vanishes just before the click.
            for t in &mut self.toasts {
                if t.until.is_finite() {
                    t.until = (t.until + dt).max(self.now + 2.0);
                }
            }
        }
        while let Some(i) = self.toasts.iter().position(|t| t.until <= self.now) {
            self.drop_toast(i);
        }
        if let Some(next) = self.toasts.iter().map(|t| t.until).reduce(f64::min) {
            wake(ctx, next - self.now);
        }
    }

    // ------------------------------------------------------------ the mirror of the tasks

    pub fn task(&self, id: TaskId) -> Option<&TaskView> {
        self.index.get(&id).and_then(|i| self.tasks.get(*i))
    }

    /// Tasks that are on the list, whatever the filter.
    pub fn shown(&self) -> impl Iterator<Item = &TaskView> {
        self.tasks.iter().filter(|t| !self.hidden.contains(&t.id))
    }

    pub fn upsert(&mut self, task: TaskView) {
        match self.index.get(&task.id) {
            Some(&i) => self.tasks[i] = task,
            None => {
                self.index.insert(task.id, self.tasks.len());
                self.tasks.push(task);
            }
        }
        self.dirty_list = true;
    }

    pub fn replace_tasks(&mut self, tasks: Vec<TaskView>) {
        self.tasks = tasks;
        self.index = self
            .tasks
            .iter()
            .enumerate()
            .map(|(i, t)| (t.id, i))
            .collect();
        self.dirty_list = true;
    }

    fn forget(&mut self, id: TaskId) {
        self.hidden.remove(&id);
        if self.index.contains_key(&id) {
            let mut tasks = std::mem::take(&mut self.tasks);
            tasks.retain(|t| t.id != id);
            self.replace_tasks(tasks);
        }
    }

    fn refresh_visible(&mut self) {
        let (sort, reverse) = (self.sort, self.reverse);
        let old = std::mem::take(&mut self.visible);
        self.visible = model::arrange(&self.tasks, self.filter, &self.search, sort, reverse);
        if !self.hidden.is_empty() {
            let hidden = &self.hidden;
            self.visible.retain(|id| !hidden.contains(id));
        }
        self.dirty_list = false;
        self.selection.follow(&old, &self.visible);
    }

    pub fn show(&mut self, filter: Filter) {
        self.leave_settings();
        self.view = View::List;
        self.pull = None;
        if self.filter != filter {
            self.filter = filter;
            self.selection.clear();
            self.dirty_list = true;
        }
    }

    /// Reveal and select `id` in the main task list, widening filter/search if needed.
    pub fn reveal_task(&mut self, id: TaskId) -> bool {
        if self.hidden.contains(&id) {
            return false;
        }
        let Some(matches_filter) = self.task(id).map(|task| self.filter.matches(task)) else {
            return false;
        };
        self.leave_settings();
        self.view = View::List;
        self.pull = None;
        if !matches_filter {
            self.filter = Filter::All;
            self.dirty_list = true;
        }
        if !self.search.is_empty()
            && !model::arrange(
                &self.tasks,
                self.filter,
                &self.search,
                self.sort,
                self.reverse,
            )
            .contains(&id)
        {
            self.search.clear();
            self.dirty_list = true;
        }
        self.refresh_visible();
        self.selection.select_only(id);
        self.scroll_to = Some(id);
        self.keep_shown = true;
        true
    }

    /// Handle files dropped onto the main window.
    pub fn apply_dropped_files(&mut self, files: &[egui::DroppedFile]) {
        let adding_busy = self.new_panel.as_ref().is_some_and(|p| p.adding.is_some());
        if files.is_empty() || self.confirm_delete.is_some() || self.relink.is_some() || adding_busy
        {
            return;
        }
        let batch = crate::drop_in::classify_dropped_files(files);
        if let Some(raw) = batch.settings_json.as_deref() {
            self.import_settings_json(raw);
        }
        if let Some(pretty) = batch.link_rule.clone() {
            let panel_dirty = self
                .new_panel
                .as_ref()
                .is_some_and(|p| !p.links.trim().is_empty() || p.batch.is_some());
            if !panel_dirty {
                self.new_panel = None;
                self.open_plugins();
                self.plugins.open_rule_draft(pretty);
            }
        }
        if !batch.links.is_empty() {
            if let Some(p) = self.new_panel.as_mut() {
                if let Some(batch_dlg) = p.batch.as_mut() {
                    batch_dlg.append_links(&batch.links);
                } else {
                    if p.links.trim().is_empty() {
                        p.links = batch.links.join("\n");
                    } else {
                        let existing: std::collections::HashSet<String> = p
                            .links
                            .lines()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                            .collect();
                        let added: Vec<&str> = batch
                            .links
                            .iter()
                            .map(String::as_str)
                            .filter(|u| !existing.contains(*u))
                            .collect();
                        if !added.is_empty() {
                            if !p.links.ends_with('\n') {
                                p.links.push('\n');
                            }
                            p.links.push_str(&added.join("\n"));
                        }
                    }
                    p.link_changed();
                    p.failed = None;
                    p.probe_at = Some(self.now);
                    p.focus = true;
                }
            } else {
                self.open_new(&batch.links.join("\n"));
            }
        } else if !batch.has_actionable() {
            if batch.saw_torrent && !batch.saw_unsupported {
                self.toast(
                    self.lang.t(
                        "暂不支持种子文件，请使用 HTTP、HTTPS、FTP 或 m3u8 链接",
                        "Torrent files aren't supported. Use HTTP, HTTPS, FTP or m3u8 links",
                    ),
                    Tone::Yellow,
                );
            } else if batch.saw_unsupported {
                self.toast(
                    self.lang.t(
                        "可拖入 .url 快捷方式、链接文本或设置备份 .json",
                        "Drop a .url shortcut, a link list, or a settings .json file",
                    ),
                    Tone::Gray,
                );
            }
        }
    }

    // ------------------------------------------------------------ what the daemon says

    fn drain_incoming(&mut self, ctx: &egui::Context) {
        let mut events = Vec::new();
        if let Some(backend) = &self.backend {
            events.extend(backend.rx.try_iter());
        }
        for event in events {
            self.on_incoming(event, ctx);
        }
    }

    pub(crate) fn on_incoming(&mut self, event: Incoming, ctx: &egui::Context) {
        match event {
            Incoming::Connected => {
                self.connected = true;
                self.offline_reason = None;
                (self.bridge_at, self.around_at) = (0.0, 0.0);
                self.ask_for_updates();
                if self.small.is_none() {
                    self.request(Command::Plugins, Intent::Plugin);
                }
            }
            Incoming::Disconnected(reason) => {
                self.connected = false;
                self.priorities = None;
                self.offline_reason = Some(reason.text(self.lang));
                // Their answers will not come any more. Whether a save arrived is not known,
                // so it is repeated.
                if self.pending.values().any(|i| *i == Intent::Settings) {
                    self.form.due = Some(self.now);
                }
                self.pending.clear();
                (self.form.known, self.form.heard) = (false, None);
                if let Some(p) = &mut self.new_panel {
                    p.probe_seq = None;
                    p.probed.clear();
                    if let Some(batch) = &mut p.batch {
                        batch.forget_sizes();
                    }
                }
                self.adding_cut_off();
                self.plugins.scripts.on_error(None);
                if let Some(r) = &mut self.relink {
                    (r.busy, r.waiting) = (false, false);
                }
                if let Some(s) = &mut self.small {
                    s.waiting = 0;
                }
                (self.bridge, self.around) = (None, None);
                self.around_seq = 0;
            }
            Incoming::Tasks { tasks } => {
                // What a lost connection kept from being removed shows up again.
                let held: BTreeSet<TaskId> = self
                    .toasts
                    .iter()
                    .filter_map(|t| t.undo.as_ref())
                    .flat_map(|u| u.ids.iter().copied())
                    .chain(self.pending.values().filter_map(|i| match i {
                        Intent::Remove(id) => Some(*id),
                        _ => None,
                    }))
                    .collect();
                self.hidden.retain(|id| held.contains(id));
                if let Some(s) = &mut self.small
                    && let Some(task) = tasks.iter().find(|t| t.id == s.id)
                {
                    s.apply(task);
                }
                self.replace_tasks(tasks);
            }
            Incoming::Task { task } => self.on_task(*task),
            Incoming::Removed { id } => {
                if let Some(s) = &mut self.small
                    && s.id == id
                {
                    s.closing = true;
                }
                if self.relink.as_ref().is_some_and(|r| r.id == id) {
                    self.relink = None;
                }
                self.forget(id);
            }
            Incoming::Settings { settings } => self.on_settings(settings, false),
            Incoming::Probe { seq, result } => {
                self.on_probe(seq, result.map_err(|e| e.ui_text(self.lang)))
            }
            Incoming::Reply { seq, result } => self.on_reply(seq, result, ctx),
            // The worker reads the whole list again by itself.
            Incoming::Lagged => {}
            Incoming::QueuePriorities(entries) => {
                self.priorities = entries.map(crate::priority_ui::project);
            }
        }
    }

    fn on_task(&mut self, task: TaskView) {
        if let Some(s) = &mut self.small
            && s.id == task.id
        {
            let waiting = matches!(task.state, TaskState::AwaitingConfirm);
            s.apply(&task);
            if matches!(self.mode, Mode::Confirm(_)) && !waiting && s.waiting == 0 {
                // Answered somewhere else.
                s.closing = true;
            }
        }
        // The browser has handed over the link the dialog was waiting for.
        if let Some(r) = &self.relink
            && r.id == task.id
            && r.waiting
            && !model::can_resume(&task.state)
        {
            self.relink = None;
            self.toast(self.lang.link_replaced(), Tone::Green);
        }
        self.upsert(task);
    }

    /// The answer to a save, or news of a change made elsewhere. Neither may take back what
    /// the user has set here since.
    fn on_settings(&mut self, settings: Settings, answer: bool) {
        let on_the_way = self.pending.values().filter(|i| **i == Intent::Settings);
        let on_the_way = on_the_way.count();
        let form = &mut self.form;
        form.known = true;
        let done = form.sent.len().saturating_sub(on_the_way);
        let done = answer.then(|| form.sent.drain(..done).next_back());
        if on_the_way > 0 {
            // The save on its way replaces this, unless it is refused.
            if answer {
                form.base = settings.clone();
            }
            form.heard = Some(settings);
            return;
        }
        form.heard = None;
        if let Some(sent) = done.flatten() {
            form.base = sent;
        }
        if !form.sent.is_empty() || form.due.is_some() || form.unsaved || form.proxy_bad() {
            form.rebase(&settings);
        } else if form.result(&settings) == settings {
            // As it was typed, which may be another way to write the same.
            form.base = settings.clone();
        } else {
            form.renew(&settings);
        }
        self.lang = Lang::pick(&settings.language, crate::win::system_lang_zh());
        self.settings = settings;
        self.nothing_to_save();
    }

    /// What the service has once it has said yes to the oldest save without an answer. The
    /// news of it may still be on its way, and may bring changes made elsewhere.
    fn just_saved(&self) -> Settings {
        let form = &self.form;
        let on_the_way = self.pending.values().filter(|i| **i == Intent::Settings);
        let last = form.sent.len().checked_sub(on_the_way.count() + 1);
        let Some(sent) = last.and_then(|i| form.sent.get(i)) else {
            return self.settings.clone();
        };
        let had = form.heard.as_ref().unwrap_or(&form.base);
        had.with(sent, &form.touched)
            .unwrap_or_else(|_| sent.clone())
    }

    /// The service did not take the settings: the window goes by the old ones, while the
    /// page keeps the new ones for the next try.
    fn settings_refused(&mut self) {
        self.form.unsaved = true;
        if !self.pending.values().any(|i| *i == Intent::Settings) {
            let has = self.form.heard.take();
            let has = has.unwrap_or_else(|| self.form.base.clone());
            self.form.rebase(&has);
            self.settings = has;
            self.lang = Lang::pick(&self.settings.language, crate::win::system_lang_zh());
        }
    }

    /// Set back to what the service has: then there is no save to try again either.
    fn nothing_to_save(&mut self) {
        let saving = self.pending.values().any(|i| *i == Intent::Settings);
        if !saving && self.form.due.is_none() && self.form.result(&self.settings) == self.settings {
            self.form.unsaved = false;
        }
    }

    fn probing(&self, seq: u64) -> bool {
        self.new_panel
            .as_ref()
            .is_some_and(|p| p.probe_seq == Some(seq))
    }

    fn on_probe(&mut self, seq: u64, result: Result<ProbeInfo, String>) {
        self.pending.remove(&seq);
        let size = match &result {
            Ok(ProbeInfo { total, .. }) => total.map_or(ProbeResult::Unknown, ProbeResult::Size),
            Err(_) => ProbeResult::Failed,
        };
        if let Some(batch) = self.new_panel.as_mut().and_then(|p| p.batch.as_mut())
            && batch.on_size(seq, size)
        {
            return;
        }
        let Some(p) = self.new_panel.as_mut().filter(|p| p.probe_seq == Some(seq)) else {
            return;
        };
        p.probe_seq = None;
        match result {
            Ok(info) => {
                if !p.name_edited {
                    p.file_name = info.file_name.clone();
                }
                // The quality stays open unless the user picks one: its id may be gone by
                // the time the download starts, and the best one is taken anyway.
                p.probe = Some(info);
            }
            Err(e) => p.probe_error = Some(e),
        }
    }

    fn on_reply(&mut self, seq: u64, result: Result<Reply, ReplyError>, ctx: &egui::Context) {
        let Some(intent) = self.pending.remove(&seq) else {
            return;
        };
        if intent == Intent::Add && self.is_adding(seq) {
            let refusal = result.as_ref().err().map(|e| e.ui_text(self.lang));
            if let Ok(reply) = result {
                if !matches!(self.filter, Filter::All | Filter::Active) {
                    self.show(Filter::All);
                }
                self.on_answer(seq, reply, intent, ctx);
            }
            return self.on_added(seq, refusal);
        }
        match result {
            result if matches!(intent, Intent::Resolve) => self.on_resolved(seq, result),
            Err(_) if intent == Intent::Size => self.on_probe(seq, Err(String::new())),
            Err(e) if self.probing(seq) => {
                // A site that turns us away may only want a sign-in, so offer the fields.
                let refused = e.kind == ErrorKind::LinkExpired;
                let reason = if refused {
                    self.lang.err_refused().to_string()
                } else {
                    model::failure_text(self.lang, &e.to_error())
                };
                if let Some(p) = &mut self.new_panel {
                    p.more |= refused;
                }
                self.on_probe(seq, Err(reason));
            }
            Ok(reply) => self.on_answer(seq, reply, intent, ctx),
            Err(e) => self.on_refusal(e, intent),
        }
    }

    fn on_answer(&mut self, seq: u64, reply: Reply, intent: Intent, ctx: &egui::Context) {
        match (intent, reply) {
            (Intent::SmallStep, reply) => {
                if let Some(s) = &mut self.small {
                    s.waiting = s.waiting.saturating_sub(1);
                }
                if let Reply::Task { task } = reply {
                    self.on_task(*task);
                }
            }
            (Intent::Small, _) => {
                if let Some(s) = &mut self.small {
                    s.waiting = s.waiting.saturating_sub(1);
                    if s.waiting == 0 && s.error.is_none() {
                        if std::mem::take(&mut s.follow) {
                            let id = s.id;
                            self.follow_progress(id, ctx);
                        } else {
                            s.closing = true;
                        }
                    }
                }
                ctx.request_repaint();
            }
            (Intent::Relink(id), _) => {
                if self.relink.as_ref().is_some_and(|r| r.id == id) {
                    self.relink = None;
                }
                self.toast(self.lang.link_replaced(), Tone::Green);
            }
            (
                Intent::AwaitLink(id),
                Reply::AwaitingLink {
                    page: Some(page), ..
                },
            ) => {
                let asks = self
                    .relink
                    .as_ref()
                    .is_some_and(|r| r.id == id && r.waiting);
                if asks {
                    crate::win::open_page(&page);
                }
            }
            (Intent::Bridge, Reply::Bridge { status }) => self.bridge = Some(status),
            (intent, Reply::Surroundings { found }) => {
                if intent == Intent::Surroundings && seq < self.around_seq {
                    return;
                }
                self.around_seq = self.around_seq.max(seq);
                // Keep in-flight optimistic updates from being reverted by an older poll.
                let newer_startup = self.pending.values().any(|i| *i == Intent::Startup);
                let newer_after = self.pending.values().any(|i| *i == Intent::After);
                let mut next = found;
                if let Some(prev) = &self.around {
                    if intent != Intent::Startup && newer_startup {
                        next.startup = prev.startup;
                    }
                    if intent != Intent::After && newer_after {
                        next.after = prev.after;
                    }
                }
                if let Intent::UnpackExtension {
                    copy_path,
                    reveal_folder,
                    is_update,
                } = intent
                {
                    if copy_path && let Some(dir) = &next.extension_dir {
                        ctx.copy_text(dir.display().to_string());
                        crate::widgets::flash_copied(ctx, "ext-path", self.now);
                    }
                    if reveal_folder && let Some(dir) = next.extension_dir.clone() {
                        self.open_extension_folder(dir);
                    }
                    let note = if is_update {
                        let ver = next.extension_version.as_deref().unwrap_or(APP_VERSION);
                        self.lang.extension_updated(ver)
                    } else {
                        self.lang.extension_unpacked_toast().to_string()
                    };
                    self.toast(note, Tone::Green);
                }
                let action = next.after.action;
                self.around = Some(next);
                if self.mode == Mode::AfterAll && !self.demo {
                    self.after_seen = true;
                    if action == AfterAction::None
                        && let Some(s) = &mut self.small
                    {
                        s.closing = true;
                    }
                }
            }
            (Intent::Plugin, reply) => {
                if self.plugins.on_reply(reply) {
                    self.toast(self.lang.t("插件已安装", "Plugin installed"), Tone::Green);
                }
            }
            (Intent::Allow, reply) => {
                self.plugins.on_reply(reply);
                if let Some(p) = &mut self.new_panel {
                    p.probed.clear();
                    p.probe_at = Some(self.now);
                }
            }
            (_, Reply::Update { status }) => self.on_update(status),
            (_, Reply::Task { task }) => {
                let (id, added) = (task.id, intent == Intent::Add);
                self.on_task(*task);
                if added && (self.filter == Filter::All || self.visible.is_empty()) {
                    self.selection.select_only(id);
                    self.scroll_to = Some(id);
                }
            }
            (Intent::Settings, Reply::Ok) => {
                self.form.unsaved = false;
                self.form.saved_at = Some(self.now);
                self.on_settings(self.just_saved(), true);
            }
            (Intent::SpeedLimit, Reply::Ok) => {}
            (intent, Reply::Settings { settings }) => {
                if intent == Intent::Settings {
                    self.form.unsaved = false;
                    self.form.saved_at = Some(self.now);
                }
                self.on_settings(settings, intent == Intent::Settings);
            }
            _ => {}
        }
    }

    fn on_refusal(&mut self, e: ReplyError, intent: Intent) {
        let reason = e.ui_text(self.lang);
        let what = match intent {
            Intent::Load => {
                if let Some(s) = &mut self.small {
                    s.gone = e.kind == ErrorKind::NotFound;
                    s.error = (!s.gone).then_some(reason);
                }
                return;
            }
            Intent::Small | Intent::SmallStep => {
                if let Some(s) = &mut self.small {
                    s.waiting = s.waiting.saturating_sub(1);
                    s.error = Some(self.lang.because(s.failing, &reason));
                }
                return;
            }
            Intent::Plugin if self.plugins.scripts.adding() => {
                return self.plugins.scripts.on_error(Some(reason));
            }
            Intent::Relink(id) | Intent::AwaitLink(id)
                if self.relink.as_ref().is_some_and(|r| r.id == id) =>
            {
                let r = self.relink.as_mut().unwrap();
                (r.busy, r.waiting) = (false, false);
                r.error = Some(reason);
                return;
            }
            Intent::Remove(id) => {
                self.hidden.remove(&id);
                self.dirty_list = true;
                if e.kind == ErrorKind::NotFound {
                    return self.forget(id);
                }
                self.lang.err_remove()
            }
            Intent::Relink(_) | Intent::AwaitLink(_) => self.lang.err_relink(),
            Intent::Add => self.lang.err_add(),
            Intent::Settings => {
                self.settings_refused();
                self.lang.err_save()
            }
            Intent::SpeedLimit => {
                if self.connected && !self.demo {
                    self.request(Command::GetSettings, Intent::Other);
                }
                self.lang.err_save()
            }
            Intent::Tune => self.lang.err_tune(),
            Intent::Startup => {
                self.around_at = 0.0;
                self.lang.err_startup()
            }
            Intent::UnpackExtension { .. } => {
                self.around_at = 0.0;
                self.lang.err_unpack_ext()
            }
            Intent::After => {
                self.around_at = 0.0;
                if let Some(s) = &mut self.small {
                    s.error = Some(reason);
                    return;
                }
                if self.connected && !self.demo {
                    self.request(Command::Surroundings, Intent::Surroundings);
                }
                self.lang.err_after()
            }
            Intent::Bridge
            | Intent::Surroundings
            | Intent::Update
            | Intent::Resolve
            | Intent::Size => return,
            Intent::Plugin | Intent::Allow => "",
            Intent::Other => "",
            // It ended or failed just before: there is nothing left to pause or go on with.
            Intent::Hold if e.kind == ErrorKind::InvalidInput => return,
            Intent::Hold => "",
        };
        let text = if what.is_empty() {
            reason
        } else {
            self.lang.because(what, &reason)
        };
        self.toast(text, Tone::Red);
    }

    // ------------------------------------------------------------ actions

    pub fn priority_tier(&self, id: TaskId) -> Option<sluice_core::protocol::QueueTier> {
        crate::priority_ui::tier(self.priorities.as_ref(), id, &self.task(id)?.state)
    }

    pub fn act(&mut self, ctx: &egui::Context, act: Act) {
        match act {
            Act::Priority(mut ids, prioritized) => {
                ids.retain(|id| self.priority_tier(*id).is_some());
                if !ids.is_empty() {
                    self.request(
                        Command::SetQueuePriority { ids, prioritized },
                        Intent::Other,
                    );
                }
            }
            Act::Open(id) => self.open(id),
            Act::OpenFolder(id) => {
                if let Some(t) = self.task(id) {
                    #[cfg(test)]
                    {
                        let _ = t;
                        self.opened_folders.push(id);
                    }
                    #[cfg(not(test))]
                    {
                        let file = t.dir.join(&t.file_name);
                        if file.exists() {
                            crate::win::show_in_folder(&file);
                        } else {
                            crate::win::shell_open(&t.dir);
                        }
                    }
                }
            }
            Act::CopyLinks(ids) => {
                // In the order they are listed.
                let listed = self.visible.iter().filter(|id| ids.contains(id));
                let urls: Vec<&str> = listed
                    .filter_map(|id| Some(self.task(*id)?.url.as_str()))
                    .collect();
                if !urls.is_empty() {
                    ctx.copy_text(urls.join("\n"));
                    self.toast(self.lang.links_copied(urls.len()), Tone::Gray);
                }
            }
            Act::ProxySettings => {
                self.open_settings();
                self.section = crate::settings::NETWORK;
            }
            Act::Relink(id) => self.ask_link(id),
            Act::Again(ids) => {
                for id in ids {
                    self.request(Command::Again { id }, Intent::Add);
                }
            }
            Act::Pause(ids) => self.pause_or_resume(&ids, Op::Pause),
            Act::Resume(ids) => self.pause_or_resume(&ids, Op::Resume),
            Act::Remove(ids) => self.remove(ids),
            Act::RemoveFiles(ids) => self.confirm_delete = Some(ids),
        }
    }

    fn ask_link(&mut self, id: TaskId) {
        self.relink = Some(RelinkDialog {
            id,
            link: String::new(),
            invalid: false,
            busy: false,
            waiting: false,
            error: None,
            focus: true,
        });
    }

    fn pause_or_resume(&mut self, ids: &[TaskId], op: Op) {
        for &id in ids {
            let Some((state, waits)) = self.task(id).map(|t| (t.state.clone(), t.retry.is_some()))
            else {
                continue;
            };
            let (fits, command, after) = match op {
                Op::Pause => (
                    model::can_pause(&state),
                    Command::Pause { id },
                    TaskState::Paused,
                ),
                // Everything as the browser gave it, like the question's own button.
                Op::Resume if state == TaskState::AwaitingConfirm => (
                    true,
                    Command::Confirm {
                        id,
                        dir: None,
                        file_name: None,
                        connections: None,
                        variant: None,
                    },
                    TaskState::Queued,
                ),
                Op::Resume => (
                    waits || model::can_resume(&state),
                    Command::Resume { id },
                    TaskState::Queued,
                ),
            };
            if fits {
                self.request(command, Intent::Other);
                if self.demo {
                    self.demo_state(id, after);
                }
            }
        }
    }

    fn demo_state(&mut self, id: TaskId, state: TaskState) {
        if let Some(mut t) = self.task(id).cloned() {
            (t.state, t.bytes_per_sec, t.eta_secs, t.retry) = (state, 0, None, None);
            self.upsert(t);
        }
    }

    pub fn every(&self, fits: fn(&TaskState) -> bool) -> Vec<TaskId> {
        self.shown()
            .filter(|t| fits(&t.state))
            .map(|t| t.id)
            .collect()
    }

    /// Opens a finished file; a stopped task goes on, one with a dead link gets a new one.
    pub fn queue_drag(&mut self, ids: impl IntoIterator<Item = TaskId>) {
        let paths: Vec<PathBuf> = ids
            .into_iter()
            .filter_map(|id| self.task(id))
            .filter(|t| t.state == TaskState::Done)
            .map(|t| t.dir.join(&t.file_name))
            .collect();
        if !paths.is_empty() {
            self.pending_drag = paths;
        }
    }

    fn flush_pending_drag(&mut self, ctx: &egui::Context) {
        if let Some(err) = crate::drag_out::take_last_error() {
            let msg = match err {
                crate::drag_out::DragError::WrongApartment => self.lang.t(
                    "无法拖出文件：COM 线程模式不兼容",
                    "Could not drag file: incompatible COM apartment",
                ),
                _ => self.lang.t("无法拖出文件", "Could not drag file"),
            };
            self.toast(msg, Tone::Red);
        }
        let paths = std::mem::take(&mut self.pending_drag);
        if paths.is_empty() {
            return;
        }
        self.pull = None;
        ctx.stop_dragging();
        if !crate::win::has_hwnd() {
            #[cfg(test)]
            self.dragged_files.push(paths);
            return;
        }
        let existing: Vec<PathBuf> = paths.into_iter().filter(|p| p.is_file()).collect();
        if existing.is_empty() {
            self.toast(
                self.lang.t(
                    "找不到文件，可能已被移动或删除",
                    "File not found; it may have been moved or deleted",
                ),
                Tone::Red,
            );
            crate::win::post_lbutton_up();
            ctx.request_repaint();
            return;
        }
        crate::drag_out::schedule_drag(existing, ctx.clone());
    }

    pub fn open(&mut self, id: TaskId) {
        let Some(t) = self.task(id) else {
            return;
        };
        use model::RecoveryStep::{FetchNewLink, SignIn};
        if matches!(model::next_step(&t.state), Some(SignIn | FetchNewLink)) {
            self.ask_link(id);
        } else if t.state == TaskState::Done {
            let file = t.dir.join(&t.file_name);
            if !file.exists() || !crate::win::shell_open(&file) {
                self.toast(self.lang.err_open(), Tone::Red);
            }
        } else if model::can_start(&t.state) {
            self.pause_or_resume(&[id], Op::Resume);
        } else {
            self.details_open = true;
        }
    }

    /// Off the list now; really removed when the note with "undo" goes.
    pub fn remove(&mut self, ids: Vec<TaskId>) {
        if ids.is_empty() {
            return;
        }
        let resume: Vec<TaskId> = ids
            .iter()
            .copied()
            .filter(|id| self.task(*id).is_some_and(|t| model::can_pause(&t.state)))
            .collect();
        for &id in &resume {
            self.request(Command::Pause { id }, Intent::Hold);
            if self.demo {
                self.demo_state(id, TaskState::Paused);
            }
        }
        // All that was chosen goes: the keys and the details go on with the next one.
        let all = self.selection.ids().all(|id| ids.contains(&id));
        let from = self.selection.focus().or(self.selection.primary());
        let next = from
            .filter(|_| all)
            .and_then(|id| model::neighbour(&self.visible, id, |id| !ids.contains(&id)));
        self.pull = None;
        self.hidden.extend(&ids);
        self.refresh_visible();
        if let Some(id) = next.filter(|id| self.visible.contains(id)) {
            self.selection.select_only(id);
            self.scroll_to = Some(id);
        }
        let text = self.lang.removed(ids.len());
        self.note(text, Tone::Gray, Some(Removal { ids, resume }));
    }

    pub fn undo(&mut self, i: usize) {
        if let Some(removal) = self.toasts.remove(i).undo {
            for id in &removal.ids {
                self.hidden.remove(id);
            }
            for &id in &removal.resume {
                // Whether the pause was heard of yet does not matter: they stay in order.
                if self.task(id).is_none_or(|t| t.state.is_finished()) {
                    continue;
                }
                self.request(Command::Resume { id }, Intent::Hold);
                if self.demo {
                    self.demo_state(id, TaskState::Queued);
                }
            }
            self.pull = None;
            self.refresh_visible();
            let back = removal.ids.into_iter();
            let back: BTreeSet<TaskId> = back.filter(|id| self.visible.contains(id)).collect();
            if !back.is_empty() {
                self.selection.select_all(&self.visible);
                self.selection.narrow(back);
                self.scroll_to = self.selection.primary();
            }
        }
    }

    /// Takes back the newest removal that is still on offer.
    fn undo_last(&mut self) {
        if let Some(i) = self.toasts.iter().rposition(|t| t.undo.is_some()) {
            self.undo(i);
        }
    }

    pub fn remove_now(&mut self, ids: &[TaskId], delete_file: bool) {
        self.hidden.extend(ids);
        self.dirty_list = true;
        for &id in ids {
            self.request(Command::Remove { id, delete_file }, Intent::Remove(id));
        }
        if self.demo {
            ids.iter().for_each(|id| self.forget(*id));
        }
    }

    pub fn open_new(&mut self, text: &str) {
        let links = text.trim().to_string();
        if links.is_empty() && !self.demo {
            self.clipboard = Clipboard::Wanted;
        }
        self.new_panel = Some(NewPanel {
            probe_at: Some(self.now),
            focus: true,
            links,
            connections: self.settings.connections,
            ..Default::default()
        });
    }

    /// Puts copied links into the empty dialog, selected so that typing replaces them.
    /// Nothing else that was copied, and no link that is in the list already.
    fn offer_links(&mut self, ctx: &egui::Context, copied: &str) {
        let Some(p) = self.new_panel.as_mut().filter(|p| p.links.is_empty()) else {
            return;
        };
        let Some(links) = model::links_in(copied).filter(|l| l.len() <= 100) else {
            return;
        };
        if self.tasks.iter().any(|t| links.contains(&t.url)) {
            return;
        }
        p.links = links.join("\n");
        p.probe_at = Some(self.now);
        let id = egui::Id::new(crate::dialogs::LINK_ID);
        let end = egui::text::CCursor::new(p.links.chars().count());
        let mut state = egui::text_edit::TextEditState::load(ctx, id).unwrap_or_default();
        let all = egui::text::CCursorRange::two(egui::text::CCursor::default(), end);
        state.cursor.set_char_range(Some(all));
        state.store(ctx, id);
    }

    /// Asks the server about the link once typing has paused.
    fn tick_probe(&mut self, ctx: &egui::Context) {
        let Some(p) = &mut self.new_panel else {
            return;
        };
        if let Some(folder) = p.folder.poll() {
            p.dir = Some(folder);
        }
        if p.batch.is_some() {
            return self.tick_sizes();
        }
        let Some(at) = p.probe_at else {
            return;
        };
        if at > self.now {
            return wake(ctx, at - self.now);
        }
        p.probe_at = None;
        let request = match model::links_in(&p.links).as_deref() {
            Some([one]) => p.request(one),
            _ => return,
        };
        if request.url == p.probed {
            return;
        }
        p.probed = request.url.clone();
        (p.probe, p.probe_error, p.variant) = (None, None, None);
        let skip = std::mem::take(&mut p.plugin).skip;
        p.plugin.skip = skip.filter(|link| *link == p.links);
        if !p.name_edited {
            p.file_name.clear();
        }
        let ask_plugin = p.plugin.skip.is_none() && self.plugins.scripts.any_enabled();
        let seq = if ask_plugin {
            let url = p.links.trim().to_string();
            self.request(Command::Resolve { url }, Intent::Resolve)
        } else {
            self.request(Command::Probe { request }, Intent::Other)
        };
        self.new_panel.as_mut().unwrap().probe_seq = Some(seq);
        if self.demo && ask_plugin {
            let url = self.new_panel.as_ref().map(|p| p.links.clone());
            let url = url.unwrap_or_default();
            let answer = crate::demo::demo_answer(&Command::Resolve { url });
            self.on_resolved(seq, Ok(answer));
        } else if self.demo {
            self.on_probe(
                seq,
                Ok(crate::demo::demo_probe("lecture-08-networking.mp4")),
            );
        }
    }

    /// Asks how large the links of the batch dialog are.
    fn tick_sizes(&mut self) {
        let Some(p) = self.new_panel.as_mut().filter(|_| self.connected) else {
            return;
        };
        let wanted = p.batch.as_mut().map(|b| b.wanted()).unwrap_or_default();
        for (number, link) in wanted {
            let Some(request) = self.new_panel.as_ref().map(|p| p.request(&link)) else {
                return;
            };
            let seq = self.request(Command::Probe { request }, Intent::Size);
            if let Some(batch) = self.new_panel.as_mut().and_then(|p| p.batch.as_mut()) {
                batch.asked(seq, number);
            }
            if self.demo {
                let mut info = crate::demo::demo_probe("");
                info.total = Some(number as u64 * 37_000_000);
                self.on_probe(seq, Ok(info));
            }
        }
    }

    fn on_resolved(&mut self, seq: u64, result: Result<Reply, ReplyError>) {
        if !self.probing(seq) {
            return;
        }
        let lang = self.lang;
        let Some(p) = &mut self.new_panel else {
            return;
        };
        p.probe_seq = None;
        match result {
            Ok(Reply::Resolved { found: Some(found) }) => {
                if let [one] = found.files.as_slice()
                    && !p.name_edited
                {
                    p.file_name = one.name.clone();
                }
                p.plugin.picked = vec![true; found.files.len()];
                p.plugin.found = Some(found);
                return;
            }
            Ok(Reply::NeedsSites { id, plugin, sites }) => {
                p.plugin.needs = Some((id, plugin, sites));
                return;
            }
            Ok(_) => {}
            Err(e) => p.plugin.error = Some(e.ui_text(lang)),
        }
        // No plugin, or one that gave up: the link itself.
        let request = p.request(p.links.trim());
        let seq = self.request(Command::Probe { request }, Intent::Other);
        if let Some(p) = &mut self.new_panel {
            p.probe_seq = Some(seq);
        }
    }

    /// Sends what the plugin page and the plugin part of the dialog ask for.
    fn tick_plugins(&mut self) {
        self.plugins.scripts.poll();
        for command in std::mem::take(&mut self.plugins.scripts.ask) {
            if self.demo {
                self.plugins.on_reply(crate::demo::demo_answer(&command));
            } else {
                self.request(command, Intent::Plugin);
            }
        }
        let Some(p) = &mut self.new_panel else {
            return;
        };
        match std::mem::take(&mut p.plugin.answer) {
            Some(true) => {
                if let Some((id, _, sites)) = p.plugin.needs.take() {
                    let change = PluginChange::Allow { sites };
                    self.request(Command::ChangePlugin { id, change }, Intent::Allow);
                }
            }
            Some(false) => {
                p.plugin.skip = Some(p.links.clone());
                p.probed.clear();
                p.probe_at = Some(self.now);
            }
            None => {}
        }
    }

    fn is_adding(&self, seq: u64) -> bool {
        let adding = self.new_panel.as_ref().and_then(|p| p.adding.as_ref());
        adding.is_some_and(|a| a.left.contains_key(&seq))
    }

    /// The answer to one of the downloads the dialog waits for.
    fn on_added(&mut self, seq: u64, refusal: Option<String>) {
        let Some(adding) = self.new_panel.as_mut().and_then(|p| p.adding.as_mut()) else {
            return;
        };
        let Some(which) = adding.left.remove(&seq) else {
            return;
        };
        match refusal {
            Some(why) => {
                adding.failed.insert(which);
                adding.why.get_or_insert(why);
            }
            None => {
                adding.added.insert(which);
            }
        }
        if adding.left.is_empty() {
            self.end_adding(false);
        }
    }

    /// Whether the rest arrived is not known, so it stays in the dialog, and that is said.
    fn adding_cut_off(&mut self) {
        let Some(adding) = self.new_panel.as_mut().and_then(|p| p.adding.as_mut()) else {
            return;
        };
        let left: Vec<usize> = adding.left.drain().map(|(_, which)| which).collect();
        adding.failed.extend(left);
        self.end_adding(true);
    }

    /// Everything is answered. The dialog closes, or goes on with what was not added.
    fn end_adding(&mut self, cut_off: bool) {
        let lang = self.lang;
        let Some(p) = &mut self.new_panel else {
            return;
        };
        let Some(done) = p.adding.take() else {
            return;
        };
        let (added, failed) = (done.added.len(), done.failed.len());
        if failed == 0 {
            self.new_panel = None;
        } else {
            let why = done.why.unwrap_or_default();
            p.failed = Some(match (cut_off, failed) {
                (true, _) => lang.err_add_unsure().into(),
                (_, 1) if added == 0 => lang.because(lang.err_add(), &why),
                _ => lang.because(&lang.not_added(failed), &why),
            });
            if added > 0 {
                if let Some(batch) = &mut p.batch {
                    batch.drop_rows(&done.added);
                } else if p.plugin.found.is_some() && done.links.len() == 1 {
                    for which in &done.added {
                        p.plugin.picked[*which] = false;
                    }
                } else {
                    let left = done.failed.iter().filter_map(|i| done.links.get(*i));
                    p.links = left.cloned().collect::<Vec<_>>().join("\n");
                    p.link_changed();
                    p.probe_at = Some(self.now);
                }
            }
            p.focus = true;
        }
        if added > 0 {
            let note = match (added, done.paused) {
                (1, true) => lang.added_later().into(),
                (1, false) => lang.added().into(),
                (n, _) => lang.added_many(n),
            };
            self.toast(note, Tone::Green);
        }
    }

    /// Adds what the dialog describes. It closes once the service has it.
    pub fn submit_new(&mut self, paused: bool) {
        let Some(p) = &self.new_panel else {
            return;
        };
        let Some(links) = model::links_in(&p.links) else {
            return;
        };
        let one = links.len() == 1;
        let name = p.file_name.trim();
        if one && let Some(found) = &p.plugin.found {
            let chosen = p.plugin.tasks(found, p.dir.as_deref(), &self.default_dir());
            let alone = found.files.len() == 1;
            let tasks = chosen.into_iter().map(|(which, mut task)| {
                if alone && !name.is_empty() {
                    task.file_name = Some(name.to_string());
                }
                task.connections =
                    (p.connections != self.settings.connections).then_some(p.connections);
                task.speed_limit = (p.speed_limit > 0).then_some(p.speed_limit);
                task.paused = paused;
                (which, task)
            });
            let tasks: Vec<_> = tasks.collect();
            return self.add_tasks(tasks, links, paused);
        }
        let tasks: Vec<_> = links
            .iter()
            .enumerate()
            .map(|(which, link)| {
                let mut task = NewTask::new(p.request(link));
                task.dir = p.dir.clone();
                task.file_name = (one && !name.is_empty()).then(|| name.to_string());
                task.variant = p.variant.clone().filter(|_| one);
                task.connections =
                    (p.connections != self.settings.connections).then_some(p.connections);
                task.speed_limit = (p.speed_limit > 0).then_some(p.speed_limit);
                task.paused = paused;
                (which, task)
            })
            .collect();
        self.add_tasks(tasks, links, paused);
    }

    /// Adds what was chosen in the batch dialog.
    pub fn submit_batch(&mut self, paused: bool) {
        let tasks = self.new_panel.as_ref().map(NewPanel::batch_tasks);
        let own = self.settings.connections;
        let tasks = tasks
            .unwrap_or_default()
            .into_iter()
            .map(|(row, mut task)| {
                task.connections = task.connections.filter(|n| *n != own);
                task.paused = paused;
                (row, task)
            });
        let tasks: Vec<_> = tasks.collect();
        self.add_tasks(tasks, Vec::new(), paused);
    }

    fn add_tasks(&mut self, tasks: Vec<(usize, NewTask)>, links: Vec<String>, paused: bool) {
        let waits = self.new_panel.as_ref().is_some_and(|p| p.adding.is_some());
        if tasks.is_empty() || waits {
            return;
        }
        let mut adding = Adding {
            links,
            paused,
            since: self.now,
            ..Default::default()
        };
        for (which, task) in tasks {
            if self.backend.is_some() {
                let seq = self.request(Command::Add { task }, Intent::Add);
                adding.left.insert(seq, which);
            } else {
                adding.added.insert(which);
            }
        }
        let over = adding.left.is_empty();
        if let Some(p) = &mut self.new_panel {
            (p.adding, p.failed) = (Some(adding), None);
        }
        if over {
            self.end_adding(false);
        }
    }

    pub fn submit_relink(&mut self) {
        let Some(r) = self.relink.as_mut().filter(|r| !r.busy) else {
            return;
        };
        let link = r.link.trim().to_string();
        r.invalid = !model::looks_like_url(&link);
        if r.invalid {
            return;
        }
        (r.busy, r.error) = (!self.demo, None);
        let id = r.id;
        let request = RequestSpec::new(link);
        self.request(Command::Relink { id, request }, Intent::Relink(id));
    }

    /// Starts or stops waiting for a link from the browser.
    pub fn await_link(&mut self, on: bool) {
        if let Some(r) = &mut self.relink {
            (r.waiting, r.error) = (on, None);
            let id = r.id;
            self.request(Command::AwaitLink { id, on }, Intent::AwaitLink(id));
        }
    }

    pub fn close_relink(&mut self) {
        if self.relink.as_ref().is_some_and(|r| r.waiting) {
            self.await_link(false);
        }
        self.relink = None;
    }

    fn tick_tuning(&mut self, ctx: &egui::Context) {
        let Some(t) = &self.tuning else {
            return;
        };
        if t.due > self.now {
            return wake(ctx, t.due - self.now);
        }
        let t = self.tuning.take().unwrap();
        if let Some(mut task) = self.task(t.id).cloned() {
            (task.connections, task.speed_limit) = (t.connections, t.speed_limit);
            self.upsert(task);
        }
        self.request(
            Command::Tune {
                id: t.id,
                speed_limit: Some(t.speed_limit),
                connections: Some(t.connections),
            },
            Intent::Tune,
        );
    }

    // ------------------------------------------------------------ settings

    pub fn open_plugins(&mut self) {
        self.leave_settings();
        self.pull = None;
        self.view = View::Plugins;
    }

    pub fn open_settings(&mut self) {
        if self.view != View::Settings {
            self.pull = None;
            self.view = View::Settings;
            if self.form.due.is_none() && !self.form.unsaved {
                self.form.renew(&self.settings.clone());
            }
            (self.bridge_at, self.around_at) = (0.0, 0.0);
        }
    }

    pub fn set_startup(&mut self, on: bool) {
        if let Some(around) = &mut self.around {
            around.startup = if on { Startup::On } else { Startup::Off };
        }
        self.request(Command::SetStartup { on }, Intent::Startup);
    }

    pub fn set_after_action(&mut self, action: AfterAction) {
        if let Some(around) = &mut self.around {
            around.after = AfterStatus {
                action,
                countdown_secs: None,
            };
        }
        if self.demo {
            return;
        }
        self.request(Command::SetAfterAction { action }, Intent::After);
    }

    /// Our extension has never called. `false` also while that is not known.
    pub fn extension_missing(&self) -> bool {
        self.around.as_ref().is_some_and(|around| !around.extension)
    }

    pub fn unpacking_extension(&self) -> bool {
        self.pending
            .values()
            .any(|i| matches!(i, Intent::UnpackExtension { .. }))
    }

    pub fn unpack_extension(
        &mut self,
        ctx: &egui::Context,
        copy_path: bool,
        reveal_folder: bool,
        is_update: bool,
    ) {
        if self.unpacking_extension() {
            return;
        }
        if self.demo {
            let around = self.around.get_or_insert_with(Surroundings::default);
            let dir = around
                .extension_dir
                .get_or_insert_with(|| {
                    r"C:\Users\Demo\AppData\Local\Programs\Sluice\extension".into()
                })
                .clone();
            around.extension_version = Some(APP_VERSION.into());
            if copy_path {
                ctx.copy_text(dir.display().to_string());
                crate::widgets::flash_copied(ctx, "ext-path", self.now);
            }
            if reveal_folder {
                self.open_extension_folder(dir);
            }
            let note = if is_update {
                self.lang.extension_updated(APP_VERSION)
            } else {
                self.lang.extension_unpacked_toast().to_string()
            };
            self.toast(note, Tone::Green);
            return;
        }
        self.request(
            Command::UnpackExtension,
            Intent::UnpackExtension {
                copy_path,
                reveal_folder,
                is_update,
            },
        );
    }

    pub fn open_extension_folder(&mut self, dir: PathBuf) {
        #[cfg(test)]
        {
            self.opened_paths.push(dir);
        }
        #[cfg(not(test))]
        if !self.demo {
            crate::win::show_in_folder(&dir);
        }
    }

    fn leave_settings(&mut self) {
        if self.form.due.is_some() {
            self.save_settings();
        }
    }

    pub fn save_settings(&mut self) {
        if !self.form.known {
            return;
        }
        self.form.due = None;
        let settings = self.form.result(&self.settings);
        if settings == self.settings {
            return self.nothing_to_save();
        }
        if !self.pending.values().any(|i| *i == Intent::Settings) {
            self.form.touched.clear();
        }
        let changed = settings.differing(&self.settings);
        self.form.touched.extend(changed);
        self.form.touched.sort();
        self.form.touched.dedup();
        let only = Some(self.form.touched.clone());
        self.settings = settings.clone();
        self.form.sent.push(settings.clone());
        self.lang = Lang::pick(&settings.language, crate::win::system_lang_zh());
        self.request(Command::SetSettings { settings, only }, Intent::Settings);
        // The port opens or closes a moment after the change.
        self.bridge_at = self.now + 0.5;
    }

    pub(crate) fn export_settings_to(&mut self, path: &std::path::Path) {
        let source = self.form.result(&self.settings);
        let (json, note) = match sluice_core::portable::export_json(&source) {
            Ok(exported) => exported,
            Err(err) => {
                let text = self
                    .lang
                    .because(self.lang.err_export_settings(), &err.message);
                self.toast(text, Tone::Red);
                return;
            }
        };
        if let Err(err) = std::fs::write(path, json.as_bytes()) {
            let text = self
                .lang
                .because(self.lang.err_export_settings(), &err.to_string());
            self.toast(text, Tone::Red);
            return;
        }
        let msg = if note.stripped_proxy_auth {
            self.lang.settings_exported_no_auth()
        } else {
            self.lang.settings_exported()
        };
        self.toast(msg, Tone::Gray);
    }

    pub fn speed_limit_toggle_state(&self) -> (bool, u64) {
        const DEFAULT_LIMIT: u64 = 1024 * 1024;
        let on = self.settings.speed_limit > 0;
        let bytes = [self.settings.speed_limit, self.settings.last_limit]
            .into_iter()
            .find(|v| *v > 0)
            .unwrap_or(DEFAULT_LIMIT);
        (on, bytes)
    }

    pub fn toggle_speed_limit(&mut self) {
        let (on, limit_bytes) = self.speed_limit_toggle_state();
        let next = if on { 0 } else { limit_bytes };
        let mut settings = self.settings.clone();
        if on {
            settings.last_limit = self.settings.speed_limit;
            self.form.draft.last_limit = settings.last_limit;
            self.form.base.last_limit = settings.last_limit;
        }
        settings.speed_limit = next;
        self.form.draft.speed_limit = next;
        self.form.base.speed_limit = next;
        self.settings = settings.clone();
        self.request(
            Command::SetSettings {
                settings,
                only: Some(vec!["speed_limit".into()]),
            },
            Intent::SpeedLimit,
        );
    }

    pub(crate) fn import_settings_from(&mut self, path: &std::path::Path) {
        let Some((buf, truncated)) =
            crate::drop_in::read_bounded(path, crate::drop_in::MAX_JSON_BYTES)
        else {
            let text = self.lang.err_import_settings().to_string();
            self.toast(text, Tone::Red);
            return;
        };
        if truncated {
            let text = self.lang.because(
                self.lang.err_import_settings(),
                self.lang.t("文件过大", "File is too large"),
            );
            self.toast(text, Tone::Red);
            return;
        }
        let Some(raw) = crate::drop_in::decode_bytes(&buf) else {
            let text = self.lang.err_import_settings().to_string();
            self.toast(text, Tone::Red);
            return;
        };
        self.import_settings_json(&raw);
    }

    pub(crate) fn import_settings_json(&mut self, raw: &str) {
        let raw = raw.strip_prefix('\u{feff}').unwrap_or(raw);
        let normalized = serde_json::from_str::<serde_json::Value>(raw)
            .ok()
            .and_then(|v| {
                let obj = v.as_object()?;
                (obj.get("schema").and_then(serde_json::Value::as_str) == Some("sluice.settings")
                    && !obj.contains_key("app"))
                .then(|| {
                    obj.get("settings")
                        .and_then(|s| serde_json::to_string(s).ok())
                })
                .flatten()
            });
        let payload = normalized.as_deref().unwrap_or(raw);
        let (settings, note) = match sluice_core::portable::import_json(payload) {
            Ok(imported) => imported,
            Err(err) => {
                let text = self
                    .lang
                    .because(self.lang.err_import_settings(), &err.message);
                self.toast(text, Tone::Red);
                return;
            }
        };
        let prev_base = if self.form.sent.is_empty() {
            self.settings.clone()
        } else {
            self.form.base.clone()
        };
        let mut prev_sent = std::mem::take(&mut self.form.sent);
        let mut prev_touched = if self.pending.values().any(|i| *i == Intent::Settings) {
            std::mem::take(&mut self.form.touched)
        } else {
            Vec::new()
        };
        self.form.renew(&settings);
        self.form.base = prev_base;
        self.form.due = None;
        self.form.unsaved = false;
        let changed = settings.differing(&self.settings);
        prev_touched.extend(changed);
        prev_touched.sort();
        prev_touched.dedup();
        self.form.touched = prev_touched;
        prev_sent.push(settings.clone());
        self.form.sent = prev_sent;
        self.settings = settings.clone();
        self.lang = Lang::pick(&settings.language, crate::win::system_lang_zh());
        self.request(
            Command::SetSettings {
                settings,
                only: None,
            },
            Intent::Settings,
        );
        self.bridge_at = self.now + 0.5;
        let (msg, tone) = match (note.reset_missing_dir, note.clamped_values) {
            (true, true) => (self.lang.settings_imported_reset_clamped(), Tone::Yellow),
            (true, false) => (self.lang.settings_imported_reset(), Tone::Yellow),
            (false, true) => (self.lang.settings_imported_clamped(), Tone::Yellow),
            (false, false) => (self.lang.settings_imported(), Tone::Gray),
        };
        self.toast(msg, tone);
    }

    fn tick_settings(&mut self, ctx: &egui::Context) {
        // The folder may be picked while another page is open.
        if let Some(folder) = self.form.folder.poll() {
            self.form.draft.download_dir = folder;
            self.form.due = Some(self.now);
        }
        if let Some(path) = self.form.export_pick.poll() {
            self.export_settings_to(&path);
        }
        if let Some(path) = self.form.import_pick.poll() {
            self.import_settings_from(&path);
        }
        // Without the service it waits, and goes out as soon as there is one again.
        if let Some(due) = self.form.due.filter(|_| self.form.known) {
            if due <= self.now {
                self.save_settings();
            } else {
                wake(ctx, due - self.now);
            }
        }
        let hinted = self.view == View::List && self.tasks.is_empty() && self.extension_missing();
        let unknown = self.around.is_none() && self.small.is_none();
        let after_active = self
            .around
            .as_ref()
            .is_some_and(|a| a.after.action != AfterAction::None);
        let after_counting = self
            .around
            .as_ref()
            .is_some_and(|a| a.after.countdown_secs.is_some());
        if (self.view == View::Settings || hinted || unknown || after_active)
            && self.connected
            && !self.demo
            && (ctx.input(|i| i.focused) || after_counting)
        {
            if self.around_at <= self.now && !self.unpacking_extension() {
                let wait = if after_counting { 1.0 } else { 5.0 };
                self.around_at = self.now + wait;
                self.request(Command::Surroundings, Intent::Surroundings);
            }
            wake(ctx, self.around_at - self.now);
        }
        if self.view != View::Settings {
            return;
        }
        if self.connected && !self.demo && ctx.input(|i| i.focused) {
            if self.bridge_at <= self.now {
                self.bridge_at = self.now + 5.0;
                self.request(Command::BridgeStatus, Intent::Bridge);
            }
            wake(ctx, self.bridge_at - self.now);
        }
    }

    pub fn default_dir(&self) -> PathBuf {
        if self.settings.download_dir.as_os_str().is_empty() {
            crate::win::default_download_dir()
        } else {
            self.settings.download_dir.clone()
        }
    }

    pub fn start_daemon(&mut self) {
        if let Some(b) = &self.backend {
            b.send(WorkerMsg::StartDaemon);
            self.offline_reason = None;
        }
    }

    /// A fresh worker, so that a stuck attempt starts over at once.
    pub fn reconnect(&mut self, ctx: &egui::Context) {
        let backend = crate::backend::start();
        backend.attach_ctx(ctx.clone());
        self.backend = Some(backend);
        self.offline_reason = None;
        self.connected = false;
        self.load_small();
    }

    // ------------------------------------------------------------ keyboard

    pub fn handle_keys(&mut self, ctx: &egui::Context) {
        let was = self.pull.is_some().then(|| self.selection.clone());
        self.keys(ctx);
        // A key chose something else: the box would take it back in the next frame.
        if was.is_some_and(|was| was != self.selection) {
            self.pull = None;
        }
    }

    fn keys(&mut self, ctx: &egui::Context) {
        let focused = ctx.memory(|m| m.focused());
        let search = egui::Id::new(SEARCH_ID);
        let typing = focused == Some(search) || ctx.text_edit_focused();
        let left_field = std::mem::replace(&mut self.typing, typing) && !typing;
        let dialog =
            self.new_panel.is_some() || self.relink.is_some() || self.confirm_delete.is_some();
        if dialog || egui::Popup::is_any_open(ctx) {
            return;
        }
        let hit = |m: Modifiers, k: Key| ctx.input_mut(|i| i.consume_key(m, k));
        let pages = [Key::Num1, Key::Num2, Key::Num3, Key::Num4];
        for (key, filter) in pages.into_iter().zip(Filter::STATES) {
            if hit(Modifiers::COMMAND, key) {
                self.show(filter);
            }
        }
        if hit(Modifiers::COMMAND, Key::Num5) {
            self.open_settings();
        }
        if hit(Modifiers::COMMAND, Key::Comma) {
            self.open_settings();
        }
        if hit(Modifiers::COMMAND, Key::Num6) {
            self.open_plugins();
        }
        if hit(Modifiers::COMMAND, Key::N) {
            self.open_new("");
            return;
        }
        if hit(Modifiers::COMMAND, Key::F) {
            if self.view == View::Plugins {
                self.plugins.focus_search(ctx);
                return;
            }
            self.show(self.filter);
            ctx.memory_mut(|m| m.request_focus(search));
            self.typing = true;
            return;
        }
        // egui has taken the focus from the field already; that is all Esc does there.
        if left_field && hit(Modifiers::NONE, Key::Escape) {
            return;
        }
        if typing {
            let on = [Key::ArrowDown, Key::Enter];
            let found = !self.visible.is_empty() && focused == Some(search);
            if found && on.into_iter().any(|k| hit(Modifiers::NONE, k)) {
                self.scroll_to = self.selection.reach(&self.visible, 0, false);
                self.keep_shown = true;
                self.focus_row(ctx);
            }
            return;
        }
        if hit(Modifiers::COMMAND, Key::Z) {
            self.undo_last();
        }
        // A button with the focus keeps the keys that press it and that move on from it.
        let in_list = focused.is_some() && focused == self.row_focus;
        let on_button = focused.is_some() && !in_list;
        if self.view != View::List {
            if hit(Modifiers::NONE, Key::Escape) {
                if self.view == View::Plugins && self.plugins.cancel_subview() {
                    return;
                }
                self.show(self.filter);
            }
            return;
        }
        let pasted = ctx.input(|i| {
            i.events.iter().find_map(|e| match e {
                egui::Event::Paste(text) => Some(text.clone()),
                _ => None,
            })
        });
        if let Some(text) = pasted.filter(|t| !t.trim().is_empty()) {
            self.open_new(&text);
            return;
        }
        // A key held down must not go through the list doing the same to every task.
        ctx.input_mut(|i| {
            i.events.retain(|e| {
                let held = matches!(
                    e,
                    egui::Event::Key {
                        key: Key::Delete | Key::Space | Key::Enter,
                        repeat: true,
                        ..
                    }
                );
                !held
            })
        });
        let chosen: Vec<TaskId> = self.selection.ids().collect();
        if ctx.input(|i| i.events.contains(&egui::Event::Copy)) {
            self.act(ctx, Act::CopyLinks(chosen.clone()));
        }
        if self.priorities.is_some() {
            if hit(Modifiers::COMMAND | Modifiers::SHIFT, Key::ArrowUp) {
                self.prioritize(ctx, &chosen, true);
            } else if hit(Modifiers::COMMAND | Modifiers::SHIFT, Key::ArrowDown) {
                self.prioritize(ctx, &chosen, false);
            }
        }
        // With nothing chosen they are left for the row with the focus: they choose it.
        if !on_button && !chosen.is_empty() && hit(Modifiers::NONE, Key::Space) {
            let states: Vec<(TaskId, TaskState)> = chosen
                .iter()
                .filter_map(|id| Some((*id, self.task(*id)?.state.clone())))
                .collect();
            let states: Vec<_> = states.iter().map(|(id, s)| (*id, s)).collect();
            for (id, op) in model::space_ops(&states) {
                self.pause_or_resume(&[id], op);
            }
        }
        if hit(Modifiers::SHIFT, Key::Delete) && !chosen.is_empty() {
            self.confirm_delete = Some(chosen);
        } else if hit(Modifiers::NONE, Key::Delete) {
            self.remove(chosen);
        }
        if let Some(id) = self.selection.primary().filter(|_| !on_button) {
            if hit(Modifiers::COMMAND, Key::Enter) {
                self.act(ctx, Act::OpenFolder(id));
            } else if hit(Modifiers::NONE, Key::Enter) {
                self.open(id);
            }
        }
        if let Some(id) = self.selection.focus().or(self.selection.primary())
            && hit(Modifiers::SHIFT, Key::F10)
        {
            (self.menu_at, self.scroll_to) = (Some((id, 0)), Some(id));
        }
        if hit(Modifiers::COMMAND, Key::A) {
            self.selection.select_all(&self.visible);
        }
        let page = self.page.max(1) as isize;
        // Shift first: a plain arrow also matches with Shift held.
        for (mods, extend) in [(Modifiers::SHIFT, true), (Modifiers::NONE, false)] {
            let moves = [
                (Key::ArrowDown, 1),
                (Key::ArrowUp, -1),
                (Key::PageDown, page),
                (Key::PageUp, -page),
            ];
            for (key, by) in moves {
                if !on_button && hit(mods, key) {
                    let to = self.selection.step(&self.visible, by, extend);
                    self.scroll_to = to.or(self.scroll_to);
                }
            }
            for (key, at) in [(Key::Home, 0), (Key::End, self.visible.len().max(1) - 1)] {
                if !on_button && hit(mods, key) {
                    let to = self.selection.reach(&self.visible, at, extend);
                    self.scroll_to = to.or(self.scroll_to);
                }
            }
        }
        self.keep_shown |= self.scroll_to.is_some();
        if in_list {
            self.focus_row(ctx);
        }
        if hit(Modifiers::NONE, Key::Escape) {
            if let Some(pull) = self.pull.take() {
                self.selection = pull.before;
                let visible = &self.visible;
                self.selection.follow(visible, visible);
            } else if !self.selection.is_empty() {
                self.selection.clear();
            } else if !self.search.is_empty() {
                self.search.clear();
                self.dirty_list = true;
            } else {
                self.show(Filter::All);
            }
        }
    }
}

impl App {
    /// The row that is being scrolled to gets the keyboard.
    fn focus_row(&self, ctx: &egui::Context) {
        let Some(id) = self.scroll_to else { return };
        ctx.memory_mut(|m| {
            m.request_focus(crate::views::row_id(id));
            // The arrow is used up: a row that got the focus just now does not hold it yet.
            m.move_focus(egui::FocusDirection::None);
        });
    }

    /// The shortcut says why when it does nothing; the menu only offers what works.
    fn prioritize(&mut self, ctx: &egui::Context, ids: &[TaskId], first: bool) {
        if !ids.is_empty() && ids.iter().all(|id| self.priority_tier(*id).is_none()) {
            let text = crate::priority_ui::label(self.lang, "priority.only_queued");
            return self.toast(text, Tone::Gray);
        }
        self.act(ctx, Act::Priority(ids.to_vec(), first));
    }
}

/// One repaint when something is due, instead of looking all the time.
pub fn wake(ctx: &egui::Context, secs: f64) {
    if secs.is_finite() {
        ctx.request_repaint_after(Duration::from_secs_f64(secs.max(0.01)));
    }
}

impl eframe::App for App {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        if crate::theme::is_glass() {
            [0.0; 4]
        } else {
            crate::theme::bg().to_normalized_gamma_f32()
        }
    }

    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        if self.clipboard == Clipboard::Asked {
            self.clipboard = Clipboard::Left;
            let paste = |e: &egui::Event| matches!(e, egui::Event::Paste(_));
            if let Some(at) = raw.events.iter().position(paste)
                && let egui::Event::Paste(copied) = raw.events.remove(at)
            {
                self.offer_links(ctx, &copied);
            }
        }
        if let (Some(p), Some(s)) = (self.play.as_mut(), self.shots.as_mut()) {
            p.feed(ctx, raw, s);
        }
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.now = ctx.input(|i| i.time);
        if self.clipboard == Clipboard::Wanted {
            // The answer is a paste in the next frame.
            self.clipboard = Clipboard::Asked;
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste);
            ctx.request_repaint();
        }
        self.drain_incoming(ctx);
        if self.dirty_list {
            self.refresh_visible();
        }
        if self.mode == Mode::Main {
            if let Some(id) = crate::win::take_focused_task() {
                self.pending_focus = Some(id);
            }
            if let Some(id) = self.pending_focus
                && self.reveal_task(id)
            {
                self.pending_focus = None;
            }
            let dropped = ctx.input_mut(|i| std::mem::take(&mut i.raw.dropped_files));
            if !dropped.is_empty() {
                self.apply_dropped_files(&dropped);
            }
            self.handle_keys(ctx);
            self.tick_plugins();
            self.tick_probe(ctx);
            self.tick_settings(ctx);
            self.tick_update(ctx);
            self.tick_tuning(ctx);
            if self.dirty_list {
                self.refresh_visible();
            }
        }
        self.expire_toasts(ctx);
        if let Some(play) = &self.play
            && !play.finished()
        {
            ctx.request_repaint_after(play.due_in().max(Duration::from_millis(10)));
        }
        if let (Some(play), Some(shots)) = (self.play.as_mut(), self.shots.as_ref()) {
            play.after_frame(shots);
        }
        if self.tour.is_some() {
            self.tour_step(ctx);
        }
        if self.mode == Mode::AfterAll && self.connected && !self.demo {
            if self.around_at <= self.now {
                self.around_at = self.now + 1.0;
                self.request(Command::Surroundings, Intent::Surroundings);
            }
            wake(ctx, self.around_at - self.now);
        }
        self.settle_small(ctx);
        if self.small.as_ref().is_some_and(|s| s.closing) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let dark = ui.visuals().dark_mode;
        crate::theme::set_dark(dark);
        if self.title_dark != Some(dark) {
            self.title_dark = Some(dark);
            if !self.demo {
                crate::win::set_dark_titlebar(dark);
            }
        }
        match self.mode {
            Mode::Main => self.main_ui(ui),
            Mode::Confirm(_) => self.confirm_ui(ui),
            Mode::Progress(_) => self.progress_ui(ui),
            Mode::Done(_) => self.done_ui(ui),
            Mode::AfterAll => self.after_all_ui(ui),
        }
        self.flush_pending_drag(ui.ctx());
    }

    /// What was only waiting for an undo or for typing to pause is done now.
    fn on_exit(&mut self) {
        if self.keeps_place {
            let (area, maximized) = crate::win::area_to_keep();
            let saved = Saved {
                area,
                maximized,
                sort: self.sort,
                reverse: self.reverse,
                categories: self.categories,
                details_closed: !self.details_open,
            };
            saved.save();
        }
        if self.demo || self.offline_reason.is_some() {
            return;
        }
        if self.connected {
            if self.view == View::Settings {
                self.leave_settings();
            }
            while !self.toasts.is_empty() {
                self.drop_toast(0);
            }
        }
        let last = |i: &Intent| {
            matches!(
                i,
                Intent::Remove(_)
                    | Intent::Settings
                    | Intent::SpeedLimit
                    | Intent::After
                    | Intent::Small
            )
        };
        let until = std::time::Instant::now() + Duration::from_secs(2);
        while self.pending.values().any(last) {
            let left = until.saturating_duration_since(std::time::Instant::now());
            let Some(Ok(event)) = self.backend.as_ref().map(|b| b.rx.recv_timeout(left)) else {
                return;
            };
            match event {
                Incoming::Reply { seq, .. } => {
                    self.pending.remove(&seq);
                }
                Incoming::Disconnected(_) => return,
                _ => {}
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The main window with these tasks and no service, and what it asks of one.
    pub(crate) fn main_window(tasks: Vec<TaskView>) -> (egui::Context, App, Receiver<WorkerMsg>) {
        let ctx = egui::Context::default();
        let options = Options {
            play: Some(String::new()),
            lang: Some("zh-CN".into()),
            ..Default::default()
        };
        let mut app = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()), options);
        let (backend, asked) = crate::backend::silent();
        (app.backend, app.demo) = (Some(backend), false);
        app.replace_tasks(tasks);
        app.refresh_visible();
        (ctx, app, asked)
    }

    pub(crate) fn commands(asked: &Receiver<WorkerMsg>) -> Vec<Command> {
        let sent = asked.try_iter().filter_map(|msg| match msg {
            WorkerMsg::Request(request) => Some(request.command),
            WorkerMsg::StartDaemon => None,
        });
        sent.collect()
    }

    pub(crate) fn press(key: Key) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }
    }

    #[test]
    fn a_task_that_waits_for_an_answer_starts_from_the_main_window() {
        let confirmed = |commands: Vec<Command>| -> Vec<u64> {
            let id = |c: &Command| match c {
                Command::Confirm { id, .. } => id.0,
                other => panic!("{other:?}"),
            };
            commands.iter().map(id).collect()
        };
        let dir = r"C:\Downloads";
        let asks = |id| crate::demo::demo_confirm_task(TaskId(id), dir);
        let (ctx, mut app, asked) = main_window(vec![asks(1), asks(2)]);
        for key in [Key::Space, Key::Enter] {
            app.selection.select_only(TaskId(1));
            ctx.input_mut(|i| i.events = vec![press(key)]);
            app.handle_keys(&ctx);
            assert_eq!(confirmed(commands(&asked)), [1], "{key:?}");
        }
        app.act(&ctx, Act::Resume(vec![TaskId(1), TaskId(2)]));
        assert_eq!(confirmed(commands(&asked)), [1, 2]);
        // "Resume all" does not answer questions nobody looked at.
        assert!(app.every(model::can_resume).is_empty());
    }

    #[test]
    fn the_list_goes_by_page_and_to_its_ends_and_copies_links() {
        let mut tasks = crate::demo::demo_many("temp");
        tasks.truncate(30);
        let (ctx, mut app, _asked) = main_window(tasks);
        app.page = 8;
        let mut keys = |events| {
            let input = egui::RawInput {
                events,
                ..Default::default()
            };
            let mut at = None;
            let out = ctx.run_ui(input, |ui| {
                app.handle_keys(ui.ctx());
                let focus = app.selection.focus();
                at = app.visible.iter().position(|id| Some(*id) == focus);
            });
            let copied = out.platform_output.commands.iter().find_map(|c| match c {
                egui::OutputCommand::CopyText(text) => Some(text.lines().count()),
                _ => None,
            });
            (at, app.selection.len(), copied)
        };
        assert_eq!(keys(vec![press(Key::End)]).0, Some(29));
        assert_eq!(keys(vec![press(Key::PageUp)]).0, Some(21));
        assert_eq!(keys(vec![press(Key::Home)]).0, Some(0));
        let mut far = press(Key::PageDown);
        if let egui::Event::Key { modifiers, .. } = &mut far {
            *modifiers = Modifiers::SHIFT;
        }
        assert_eq!(keys(vec![far]), (Some(8), 9, None));
        assert_eq!(keys(vec![egui::Event::Copy]).2, Some(9));
    }

    #[test]
    fn the_list_keys_work_while_a_row_has_the_focus() {
        let mut tasks = crate::demo::demo_many("temp");
        tasks.truncate(6);
        let (ctx, mut app, _asked) = main_window(tasks);
        let mut keys = |events: Vec<egui::Event>| {
            let input = egui::RawInput {
                events,
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |ui| {
                app.handle_keys(ui.ctx());
                app.main_ui(ui);
            });
            let at = |id| app.visible.iter().position(|x| *x == id);
            let focused = ctx.memory(|m| m.focused());
            let row = app
                .visible
                .iter()
                .position(|id| Some(crate::views::row_id(*id)) == focused);
            (row, app.selection.ids().filter_map(at).collect::<Vec<_>>())
        };
        keys(vec![]);
        let mut row = None;
        for _ in 0..40 {
            row = keys(vec![press(Key::Tab)]).0;
            if row.is_some() {
                break;
            }
        }
        assert_eq!(row, Some(0), "Tab reaches the list");
        assert_eq!(keys(vec![press(Key::Space)]).1, [0], "it is chosen");
        assert_eq!(keys(vec![press(Key::ArrowDown)]), (Some(1), vec![1]));
        assert_eq!(keys(vec![press(Key::ArrowDown)]), (Some(2), vec![2]));
        assert_eq!(keys(vec![press(Key::End)]), (Some(5), vec![5]));
        assert_eq!(keys(vec![press(Key::ArrowUp)]), (Some(4), vec![4]));
        // One stop for the list: the next is not another row.
        let (row, chosen) = keys(vec![press(Key::Tab)]);
        assert_eq!((row, chosen), (None, vec![4]));
    }

    #[test]
    fn a_copied_link_is_offered_and_nothing_else_is() {
        let known = crate::demo::demo_done_task(TaskId(1), "temp");
        let old = known.url.clone();
        for (copied, offered) in [
            ("https://a.test/b.zip", "https://a.test/b.zip"),
            ("my secret note", ""),
            (old.as_str(), ""),
        ] {
            let (ctx, mut app, _asked) = main_window(vec![known.clone()]);
            app.play = None;
            app.open_new("");
            assert!(app.clipboard == Clipboard::Wanted);
            app.clipboard = Clipboard::Asked;
            let paste = egui::Event::Paste(copied.into());
            let mut raw = egui::RawInput {
                events: vec![paste.clone()],
                ..Default::default()
            };
            eframe::App::raw_input_hook(&mut app, &ctx, &mut raw);
            assert!(raw.events.is_empty(), "the field must not get it too");
            assert_eq!(app.new_panel.as_ref().unwrap().links, offered);
            // What is pasted later is the user's own doing.
            raw.events.push(paste);
            eframe::App::raw_input_hook(&mut app, &ctx, &mut raw);
            assert_eq!(raw.events.len(), 1);
        }
    }

    #[test]
    fn a_quality_is_sent_only_when_it_was_picked() {
        let (_, mut app, asked) = main_window(vec![]);
        for picked in [None, Some("v2".to_string())] {
            app.open_new("https://a.test/master.m3u8");
            let p = app.new_panel.as_mut().unwrap();
            p.probe_seq = Some(1);
            app.on_probe(1, Ok(crate::demo::demo_probe("a.mp4")));
            let p = app.new_panel.as_mut().unwrap();
            if picked.is_some() {
                p.variant = picked.clone();
            }
            app.submit_new(false);
            let sent = commands(&asked);
            let [Command::Add { task }] = sent.as_slice() else {
                panic!("{sent:?}");
            };
            assert_eq!(task.variant, picked);
        }
    }

    #[test]
    fn the_sign_in_and_page_of_the_dialog_reach_the_request() {
        let panel = NewPanel {
            user: "me ".into(),
            password: "x y".into(),
            referer: "https://a.test/page".into(),
            ..Default::default()
        };
        let request = panel.request("https://a.test/f");
        assert_eq!(request.url, "https://me:x%20y@a.test/f");
        assert_eq!(request.page_url(), Some("https://a.test/page"));
        let plain = NewPanel::default().request("https://a.test/f");
        assert_eq!(plain, RequestSpec::new("https://a.test/f"));
    }

    #[test]
    fn an_unfinished_proxy_keeps_the_old_one() {
        let old = Settings {
            proxy: ProxySetting::System,
            ..Default::default()
        };
        let mut form = SettingsForm::new(&old);
        form.draft.proxy = ProxySetting::Manual { url: String::new() };
        form.proxy.address = "127.0.0.1".into();
        assert!(form.proxy_bad());
        assert_eq!(form.result(&old).proxy, ProxySetting::System);
        form.proxy.address = "127.0.0.1:8080".into();
        form.skip = ".EXE， msi;;zip".into();
        let new = form.result(&old);
        let url = "http://127.0.0.1:8080".to_string();
        assert_eq!(new.proxy, ProxySetting::Manual { url });
        assert_eq!(new.capture_skip_ext, ["exe", "msi", "zip"]);
    }

    #[test]
    fn dropped_files_populate_new_panel_settings_rule_draft_and_toasts() {
        use std::sync::Arc;

        let (_, mut app, asked) = main_window(vec![]);
        app.lang = Lang::En;

        // 1. Multiple .url shortcuts open NewPanel with combined deduplicated links.
        app.apply_dropped_files(&[
            egui::DroppedFile {
                name: "a.url".into(),
                bytes: Some(Arc::from(
                    b"[InternetShortcut]\r\nURL=https://a.test/one.zip\r\n".as_slice(),
                )),
                ..Default::default()
            },
            egui::DroppedFile {
                name: "b.url".into(),
                bytes: Some(Arc::from(
                    b"[InternetShortcut]\nurl=https://a.test/two.zip\n".as_slice(),
                )),
                ..Default::default()
            },
        ]);
        assert_eq!(
            app.new_panel.as_ref().unwrap().links,
            "https://a.test/one.zip\nhttps://a.test/two.zip"
        );

        // 2. Dropping a .txt link list while NewPanel is open appends new links cleanly.
        app.apply_dropped_files(&[egui::DroppedFile {
            name: "more.txt".into(),
            bytes: Some(Arc::from(
                b"https://a.test/two.zip\nhttps://a.test/three.mp4\n".as_slice(),
            )),
            ..Default::default()
        }]);
        assert_eq!(
            app.new_panel.as_ref().unwrap().links,
            "https://a.test/one.zip\nhttps://a.test/two.zip\nhttps://a.test/three.mp4"
        );
        app.new_panel = None;

        // 3. Dropping a sluice.settings or PortableSettings JSON imports settings and dispatches SetSettings.
        commands(&asked);
        app.apply_dropped_files(&[egui::DroppedFile {
            name: "schema-settings.json".into(),
            bytes: Some(Arc::from(
                br#"{"schema":"sluice.settings","settings":{"connections":9}}"#.as_slice(),
            )),
            ..Default::default()
        }]);
        assert_eq!(app.settings.connections, 9);
        assert_eq!(app.form.draft.connections, 9);

        let exported_source = Settings {
            connections: 12,
            ..Default::default()
        };
        let (exported_json, _) = sluice_core::portable::export_json(&exported_source).unwrap();
        commands(&asked);
        app.apply_dropped_files(&[egui::DroppedFile {
            name: "sluice-settings.json".into(),
            bytes: Some(Arc::from(exported_json.into_bytes())),
            ..Default::default()
        }]);
        assert_eq!(app.settings.connections, 12);
        assert_eq!(app.form.draft.connections, 12);
        assert!(commands(&asked).iter().any(
            |c| matches!(c, Command::SetSettings { settings, .. } if settings.connections == 12)
        ));

        // 4. Dropping a link-rule JSON switches to Plugins view in draft mode without auto-installing.
        app.view = View::List;
        let rule_bytes = br#"{"id":"my-rule","from":"https://github.com/x/y/blob/","to":"https://raw.githubusercontent.com/x/y/"}"#;
        app.apply_dropped_files(&[egui::DroppedFile {
            name: "rule.json".into(),
            bytes: Some(Arc::from(rule_bytes.as_slice())),
            ..Default::default()
        }]);
        assert_eq!(app.view, View::Plugins);
        let mut probe_panel = NewPanel {
            links: "https://github.com/x/y/blob/main/README.md".into(),
            ..Default::default()
        };
        let probe_ctx = egui::Context::default();
        let _ = probe_ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(
                !app.plugins.suggest(ui, &mut probe_panel, Lang::En),
                "dropped rule must never auto-install without explicit user approval"
            );
        });

        // 5. Dropping only a .torrent shows a calm yellow toast; unknown local file shows gray toast.
        for (lang, expected_word) in [(Lang::En, "Torrent"), (Lang::Zh, "种子文件")] {
            app.lang = lang;
            app.toasts.clear();
            app.apply_dropped_files(&[egui::DroppedFile {
                name: "linux.torrent".into(),
                ..Default::default()
            }]);
            assert_eq!(app.toasts.len(), 1);
            assert_eq!(app.toasts[0].tone, Tone::Yellow);
            assert!(
                app.toasts[0].text.contains(expected_word),
                "got: {}",
                app.toasts[0].text
            );
        }

        app.toasts.clear();
        app.apply_dropped_files(&[egui::DroppedFile {
            name: "archive.iso".into(),
            ..Default::default()
        }]);
        assert_eq!(app.toasts.len(), 1);
        assert_eq!(app.toasts[0].tone, Tone::Gray);
    }

    #[test]
    fn reveal_task_switches_view_widens_filter_clears_search_and_selects() {
        let tasks = crate::demo::demo_tasks("temp");
        let running_id = tasks
            .iter()
            .find(|t| t.state == TaskState::Running)
            .unwrap()
            .id;
        let (ctx, mut app, _asked) = main_window(tasks.clone());
        app.open_settings();
        app.filter = Filter::Done;
        app.search = "definitely-no-such-file".into();
        app.dirty_list = true;
        app.refresh_visible();
        assert!(!app.visible.contains(&running_id));

        assert!(app.reveal_task(running_id));
        assert_eq!(app.view, View::List);
        assert_eq!(app.filter, Filter::All);
        assert!(app.search.is_empty());
        assert!(app.visible.contains(&running_id));
        assert_eq!(app.selection.primary(), Some(running_id));
        assert_eq!(app.scroll_to, Some(running_id));
        assert!(app.keep_shown);

        // Cold-start pending_focus waits until Incoming::Tasks arrives.
        let (_, mut cold, _) = main_window(vec![]);
        cold.pending_focus = Some(running_id);
        let mut frame = eframe::Frame::_new_kittest();
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            eframe::App::logic(&mut cold, ui.ctx(), &mut frame);
        });
        assert_eq!(cold.pending_focus, Some(running_id));
        cold.on_incoming(Incoming::Tasks { tasks }, &ctx);
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            eframe::App::logic(&mut cold, ui.ctx(), &mut frame);
        });
        assert_eq!(cold.pending_focus, None);
        assert_eq!(cold.selection.primary(), Some(running_id));
    }

    #[test]
    fn toggle_speed_limit_preserves_last_limit_and_sends_only_speed_limit() {
        let (_, mut app, asked) = main_window(vec![]);
        assert_eq!(app.speed_limit_toggle_state(), (false, 1024 * 1024));

        // First toggle turns on default 1 MB/s.
        app.toggle_speed_limit();
        assert_eq!(app.settings.speed_limit, 1024 * 1024);
        assert_eq!(app.form.draft.speed_limit, 1024 * 1024);
        let sent = commands(&asked);
        assert!(matches!(
            sent.as_slice(),
            [Command::SetSettings { settings, only: Some(only) }]
                if settings.speed_limit == 1024 * 1024 && only == &["speed_limit"]
        ));

        // Custom limit 2.5 MB/s turned off remembers 2.5 MB/s for the next toggle on.
        app.settings.speed_limit = 2560 * 1024;
        app.form.draft.speed_limit = 2560 * 1024;
        app.toggle_speed_limit();
        assert_eq!(app.settings.speed_limit, 0);
        assert_eq!(app.settings.last_limit, 2560 * 1024);
        assert_eq!(app.speed_limit_toggle_state(), (false, 2560 * 1024));
        app.toggle_speed_limit();
        assert_eq!(app.settings.speed_limit, 2560 * 1024);

        // Unsaved SettingsForm edits survive a quick speed-limit toggle + Reply::Ok without false "Saved".
        let (ctx, mut app, _asked) = main_window(vec![]);
        app.open_settings();
        app.form.draft.connections = 16;
        app.form.unsaved = true;
        app.form.saved_at = None;
        app.toggle_speed_limit();
        let (&seq, &intent) = app.pending.iter().next().unwrap();
        assert_eq!(intent, Intent::SpeedLimit);
        app.on_incoming(
            Incoming::Reply {
                seq,
                result: Ok(Reply::Ok),
            },
            &ctx,
        );
        assert!(app.form.unsaved, "unsaved form state must stay intact");
        assert_eq!(app.form.saved_at, None, "must not flash false Saved");
        assert_eq!(app.form.draft.connections, 16);
    }

    #[test]
    fn drop_in_appends_to_open_batch_dialog_guards_inflight_add_and_handles_disk_bom() {
        let (_, mut app, asked) = main_window(vec![]);
        app.open_new("https://a.test/1.zip\nhttps://a.test/2.zip");
        {
            let p = app.new_panel.as_mut().unwrap();
            p.batch = Some(crate::batch::Dialog::preview_of(&p.links));
        }
        app.apply_dropped_files(&[egui::DroppedFile {
            name: "more.url".into(),
            bytes: Some(std::sync::Arc::from(
                b"[InternetShortcut]\r\nURL=https://a.test/3.zip\r\n".as_slice(),
            )),
            ..Default::default()
        }]);
        let chosen = app
            .new_panel
            .as_ref()
            .unwrap()
            .batch
            .as_ref()
            .unwrap()
            .chosen();
        assert_eq!(chosen.len(), 3);

        // While `adding` is in flight, drops are ignored and never clobber `adding`.
        app.submit_batch(false);
        assert!(app.new_panel.as_ref().unwrap().adding.is_some());
        let pending_before = app.pending.len();
        app.apply_dropped_files(&[egui::DroppedFile {
            name: "extra.url".into(),
            bytes: Some(std::sync::Arc::from(
                b"[InternetShortcut]\nURL=https://a.test/4.zip\n".as_slice(),
            )),
            ..Default::default()
        }]);
        assert!(app.new_panel.as_ref().unwrap().adding.is_some());
        assert_eq!(app.pending.len(), pending_before);
        app.new_panel = None;

        // Disk-backed UTF-8 BOM settings JSON imports cleanly in a single bounded read.
        let dir = std::env::temp_dir().join(format!("sluice-bom-drop-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sluice-settings.json");
        let custom = Settings {
            connections: 14,
            ..Default::default()
        };
        let (exported, _) = sluice_core::portable::export_json(&custom).unwrap();
        let mut with_bom = vec![0xEF, 0xBB, 0xBF];
        with_bom.extend_from_slice(exported.as_bytes());
        std::fs::write(&path, with_bom).unwrap();
        commands(&asked);
        app.apply_dropped_files(&[egui::DroppedFile {
            path: Some(path),
            ..Default::default()
        }]);
        assert_eq!(app.settings.connections, 14);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ctrl_enter_opens_containing_folder_for_selected_task() {
        let tasks = crate::demo::demo_tasks("temp");
        let id = tasks[0].id;
        let (ctx, mut app, _asked) = main_window(tasks);
        app.selection.select_only(id);
        let ev = egui::Event::Key {
            key: Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::COMMAND,
        };
        ctx.input_mut(|i| i.events = vec![ev]);
        app.handle_keys(&ctx);
        assert_eq!(app.opened_folders, vec![id]);
    }
}

#[cfg(test)]
#[path = "feel_tests.rs"]
mod feel_tests;

#[cfg(test)]
#[path = "page_tests.rs"]
mod page_tests;

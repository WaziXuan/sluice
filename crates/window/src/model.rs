//! Pure task-list logic: filtering, ordering, selection, state wording and errors.
//! Everything here is independent of egui so it can be tested directly.

use std::collections::BTreeSet;

use sluice_core::error::PIECES_MISSING;
use sluice_core::{Category, Error, ErrorKind, TaskId, TaskState, TaskView};

use crate::i18n::Lang;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Filter {
    All,
    Active,
    Done,
    Failed,
    Kind(Category),
}

impl Filter {
    pub const STATES: [Self; 4] = [Self::All, Self::Active, Self::Done, Self::Failed];

    pub fn matches(self, view: &TaskView) -> bool {
        match self {
            Filter::All => true,
            Filter::Active => !view.state.is_finished(),
            Filter::Done => matches!(view.state, TaskState::Done),
            Filter::Failed => matches!(view.state, TaskState::Failed { .. }),
            Filter::Kind(category) => category_of(view) == category,
        }
    }

    pub fn label(self, lang: Lang) -> &'static str {
        match self {
            Filter::All => lang.all(),
            Filter::Active => lang.active(),
            Filter::Done => lang.done(),
            Filter::Failed => lang.failed(),
            Filter::Kind(category) => match category {
                Category::Video => lang.video(),
                Category::Audio => lang.audio(),
                Category::Image => lang.image(),
                Category::Document => lang.document(),
                Category::Archive => lang.archive(),
                Category::Program => lang.program(),
                Category::Other => lang.other(),
            },
        }
    }
}

pub fn category_of(view: &TaskView) -> Category {
    Category::of(&view.file_name, view.kind)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Sort {
    #[default]
    Added,
    Name,
    Size,
    Status,
}

impl Sort {
    pub const ALL: [Self; 4] = [Self::Added, Self::Name, Self::Size, Self::Status];

    pub fn label(self, lang: Lang) -> &'static str {
        match self {
            Sort::Added => lang.sort_added(),
            Sort::Name => lang.sort_name(),
            Sort::Size => lang.sort_size(),
            Sort::Status => lang.sort_status(),
        }
    }
}

/// Every word of the search occurs in the name or the address.
fn found(view: &TaskView, words: &[String]) -> bool {
    if words.is_empty() {
        return true;
    }
    let text = format!("{} {}", view.file_name, view.url).to_lowercase();
    words.iter().all(|word| text.contains(word))
}

/// A name as people order names: "file 2" before "file 10".
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Part {
    /// How many digits without leading zeros, then the digits.
    Number(usize, String),
    Text(String),
}

fn natural(name: &str) -> Vec<Part> {
    let name = name.to_lowercase();
    let digits = |c: &char| c.is_ascii_digit();
    let mut parts = Vec::new();
    let mut rest = name.as_str();
    while let Some(first) = rest.chars().next() {
        let number = digits(&first);
        let end = rest.find(|c| digits(&c) != number).unwrap_or(rest.len());
        let (part, tail) = rest.split_at(end);
        parts.push(if number {
            let part = part.trim_start_matches('0');
            Part::Number(part.len(), part.into())
        } else {
            Part::Text(part.into())
        });
        rest = tail;
    }
    parts
}

/// The tasks shown, in order; equal ones newest first. `reverse`: the other way round.
pub fn arrange(
    tasks: &[TaskView],
    filter: Filter,
    search: &str,
    sort: Sort,
    reverse: bool,
) -> Vec<TaskId> {
    let words: Vec<String> = search
        .to_lowercase()
        .split_whitespace()
        .map(str::to_string)
        .collect();
    let mut out: Vec<&TaskView> = tasks
        .iter()
        .filter(|t| filter.matches(t) && found(t, &words))
        .collect();
    // Sorting keeps equal ones as they are, so that reversing before and after it turns
    // round everything but them.
    let newest = |out: &mut Vec<&TaskView>| {
        out.sort_by_key(|t| std::cmp::Reverse((t.created_unix, t.id)));
        if reverse {
            out.reverse();
        }
    };
    newest(&mut out);
    match sort {
        Sort::Added => {}
        Sort::Name => out.sort_by_cached_key(|t| natural(&t.file_name)),
        Sort::Size => out.sort_by_key(|t| std::cmp::Reverse(t.total.unwrap_or(t.done))),
        Sort::Status => out.sort_by_key(|t| status_of(&t.state) as u8),
    }
    if reverse && sort != Sort::Added {
        out.reverse();
    }
    out.iter().map(|t| t.id).collect()
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Mods {
    pub ctrl: bool,
    pub shift: bool,
}

/// Multi-selection of task ids with an anchor for Shift+click ranges.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    ids: BTreeSet<TaskId>,
    anchor: Option<TaskId>,
    /// The row reached last: where the arrow keys go on from.
    focus: Option<TaskId>,
    /// The chosen row went away by itself: the one now in its place, not chosen.
    place: Option<TaskId>,
}

impl Selection {
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    pub fn contains(&self, id: TaskId) -> bool {
        self.ids.contains(&id)
    }

    pub fn ids(&self) -> impl Iterator<Item = TaskId> + '_ {
        self.ids.iter().copied()
    }

    pub fn clear(&mut self) {
        *self = Selection::default();
    }

    pub fn select_only(&mut self, id: TaskId) {
        self.ids.clear();
        self.ids.insert(id);
        (self.anchor, self.focus, self.place) = (Some(id), Some(id), None);
    }

    /// A click on a row: Shift = range from the anchor, Ctrl = toggle, otherwise only this one.
    pub fn click(&mut self, id: TaskId, visible: &[TaskId], mods: Mods) {
        self.place = None;
        if mods.shift
            && let Some(anchor) = self.anchor
            && let (Some(a), Some(b)) = (
                visible.iter().position(|x| *x == anchor),
                visible.iter().position(|x| *x == id),
            )
        {
            let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
            self.ids = visible[lo..=hi].iter().copied().collect();
            self.focus = Some(id);
            return;
        }
        if mods.ctrl {
            if !self.ids.remove(&id) {
                self.ids.insert(id);
            }
            (self.anchor, self.focus) = (Some(id), Some(id));
            return;
        }
        self.select_only(id);
    }

    /// What a box pulled over the list selects: the rows it touches. With Ctrl they are
    /// switched over, with Shift added to `before`; otherwise they replace it. `down` says
    /// whether the box was pulled downwards, so a later Shift+click goes on from its start.
    pub fn pull(
        &mut self,
        before: &Selection,
        touched: &[TaskId],
        visible: &[TaskId],
        down: bool,
        mods: Mods,
    ) {
        let touched_ids: BTreeSet<TaskId> = touched.iter().copied().collect();
        let kept = || before.ids.iter().copied().filter(|id| visible.contains(id));
        self.ids = if mods.ctrl {
            let kept: BTreeSet<TaskId> = kept().collect();
            kept.symmetric_difference(&touched_ids).copied().collect()
        } else if mods.shift {
            kept().chain(touched_ids).collect()
        } else {
            touched_ids
        };
        let (first, last) = (touched.first().copied(), touched.last().copied());
        let (start, end) = if down { (first, last) } else { (last, first) };
        let old = |id: Option<TaskId>| id.filter(|id| visible.contains(id));
        self.anchor = start.or_else(|| old(before.anchor));
        self.focus = end.or_else(|| old(before.focus));
        self.place = None;
    }

    /// An arrow key: the next row alone, or with Shift everything from the anchor to it.
    /// Returns the row to bring into view.
    pub fn step(&mut self, visible: &[TaskId], by: isize, extend: bool) -> Option<TaskId> {
        let last = visible.len().checked_sub(1)?;
        if let Some(id) = self.place
            && let Some(at) = visible.iter().position(|x| *x == id)
        {
            return self.reach(visible, at, extend);
        }
        let from = self.focus.or(self.primary());
        let at = from.and_then(|id| visible.iter().position(|x| *x == id));
        let to = at.map_or(0, |i| i.saturating_add_signed(by).min(last));
        self.reach(visible, to, extend)
    }

    /// The row at this place alone, or with Shift everything from the anchor to it.
    pub fn reach(&mut self, visible: &[TaskId], at: usize, extend: bool) -> Option<TaskId> {
        let to = *visible.get(at)?;
        let mods = Mods {
            ctrl: false,
            shift: extend,
        };
        self.click(to, visible, mods);
        Some(to)
    }

    /// Keep only these of the selected tasks.
    pub fn narrow(&mut self, ids: BTreeSet<TaskId>) {
        self.retain(&ids);
    }

    pub fn focus(&self) -> Option<TaskId> {
        self.focus.filter(|id| self.ids.contains(id))
    }

    pub fn select_all(&mut self, visible: &[TaskId]) {
        self.ids = visible.iter().copied().collect();
        self.anchor = visible.first().copied();
        self.focus = visible.last().copied();
        self.place = None;
    }

    /// The list went from `old` to `new`: what left it is no longer selected. When that was
    /// all, the keys still go on from the same place.
    pub fn follow(&mut self, old: &[TaskId], new: &[TaskId]) {
        let existing: BTreeSet<TaskId> = new.iter().copied().collect();
        let at = self.focus.or(self.primary()).or(self.place);
        self.retain(&existing);
        self.place = at
            .filter(|_| self.focus.is_none() && self.ids.is_empty())
            .and_then(|id| neighbour(old, id, |id| existing.contains(&id)));
    }

    /// Drop ids that no longer exist (or are hidden by the filter).
    pub fn retain(&mut self, existing: &BTreeSet<TaskId>) {
        self.ids.retain(|id| existing.contains(id));
        if self.anchor.is_some_and(|a| !existing.contains(&a)) {
            self.anchor = self.ids.iter().next().copied();
        }
        if self.focus.is_some_and(|f| !existing.contains(&f)) {
            self.focus = self.anchor;
        }
    }

    /// The task whose details are shown: the anchor when it is still selected.
    pub fn primary(&self) -> Option<TaskId> {
        self.anchor
            .filter(|a| self.ids.contains(a))
            .or_else(|| self.ids.iter().next().copied())
    }
}

/// This row or the next one that stays; the one before it when none comes after.
pub fn neighbour(list: &[TaskId], id: TaskId, stays: impl Fn(TaskId) -> bool) -> Option<TaskId> {
    let at = list.iter().position(|x| *x == id)?;
    let (before, after) = list.split_at(at);
    let mut near = after.iter().chain(before.iter().rev()).copied();
    near.find(|id| stays(*id))
}

/// The rows between two heights in the list, measured from the top of its first row.
pub fn rows_between(a: f32, b: f32, row: f32, count: usize) -> std::ops::Range<usize> {
    let (top, bottom) = (a.min(b), a.max(b));
    if bottom < 0.0 {
        return 0..0;
    }
    let first = ((top.max(0.0) / row) as usize).min(count);
    let end = ((bottom / row) as usize).saturating_add(1).min(count);
    first..end
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    Awaiting,
    Running,
    Merging,
    Probing,
    Queued,
    Paused,
    Failed,
    Done,
}

pub fn status_of(state: &TaskState) -> Status {
    match state {
        TaskState::AwaitingConfirm => Status::Awaiting,
        TaskState::Queued => Status::Queued,
        TaskState::Probing => Status::Probing,
        TaskState::Running => Status::Running,
        TaskState::Merging => Status::Merging,
        TaskState::Paused => Status::Paused,
        TaskState::Done => Status::Done,
        TaskState::Failed { .. } => Status::Failed,
    }
}

impl Status {
    pub fn label(self, lang: Lang) -> &'static str {
        match self {
            Status::Awaiting => lang.t("等待确认", "Waiting for you"),
            Status::Queued => lang.t("排队中", "Queued"),
            Status::Probing => lang.t("正在获取信息", "Getting details"),
            Status::Running => lang.t("下载中", "Downloading"),
            Status::Merging => lang.t("正在合并", "Finishing"),
            Status::Paused => lang.t("已暂停", "Paused"),
            Status::Done => lang.t("已完成", "Completed"),
            Status::Failed => lang.t("失败", "Failed"),
        }
    }
}

/// The selected tasks by how they stand, in a fixed order, without the empty groups.
/// Everything that is on its way counts as downloading, as in the sidebar.
pub fn groups<'a>(
    tasks: impl IntoIterator<Item = (TaskId, &'a TaskState)>,
) -> Vec<(Status, BTreeSet<TaskId>)> {
    let order = [
        Status::Running,
        Status::Awaiting,
        Status::Paused,
        Status::Failed,
        Status::Done,
    ];
    let mut groups: Vec<_> = order.map(|s| (s, BTreeSet::new())).into();
    for (id, state) in tasks {
        let status = match status_of(state) {
            Status::Queued | Status::Probing | Status::Merging => Status::Running,
            status => status,
        };
        if let Some((_, ids)) = groups.iter_mut().find(|(s, _)| *s == status) {
            ids.insert(id);
        }
    }
    groups.retain(|(_, ids)| !ids.is_empty());
    groups
}

pub fn can_pause(state: &TaskState) -> bool {
    matches!(
        state,
        TaskState::Queued | TaskState::Probing | TaskState::Running | TaskState::Merging
    )
}

pub fn can_resume(state: &TaskState) -> bool {
    matches!(state, TaskState::Paused | TaskState::Failed { .. })
}

/// Also what waits for the user's answer: starting it is the answer.
pub fn can_start(state: &TaskState) -> bool {
    can_resume(state) || *state == TaskState::AwaitingConfirm
}

/// Why a task waits for the network and how long still.
pub fn retry_text(lang: Lang, t: &TaskView, now_unix: u64) -> Option<String> {
    let retry = t.retry.as_ref()?;
    let why = failure_text(lang, &retry.error);
    let why = why.trim_end_matches('.');
    let secs = retry.at_unix.saturating_sub(now_unix);
    Some(match lang {
        Lang::Zh => format!("{why} · {secs} 秒后自动重试"),
        Lang::En => format!("{why} · trying again in {secs} s"),
    })
}

/// What helps a failed task on, as one button.
pub fn next_step(state: &TaskState) -> Option<RecoveryStep> {
    match state {
        TaskState::Failed { error } => Some(recovery_hint(Lang::En, error).primary),
        _ => None,
    }
}

/// True when trying the same link again would only fail again.
pub fn needs_relink(state: &TaskState) -> bool {
    use RecoveryStep::*;
    matches!(next_step(state), Some(SignIn | FetchNewLink | SaveAsNew))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RecoveryStep {
    Retry,
    SignIn,
    FetchNewLink,
    SaveAsNew,
    OpenFolder,
    OpenProxySettings,
    ExplainLimits,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RecoveryHint {
    pub primary: RecoveryStep,
    pub message: String,
    pub allows_change_dir: bool,
}

/// Maps a task error to a safe, redacted next-step hint for the desktop UI.
/// Never exposes raw backend messages, URLs, query strings or tokens.
pub fn recovery_hint(lang: Lang, err: &Error) -> RecoveryHint {
    let base = failure_text(lang, err);
    let lower = err.message.to_ascii_lowercase();
    let is_proxy = err.message.starts_with("无法连接代理")
        || err.message.contains("FTP 不能经过代理")
        || err.message.contains("代理")
        || lower.contains("proxy");
    if is_proxy {
        return RecoveryHint {
            primary: RecoveryStep::OpenProxySettings,
            message: base,
            allows_change_dir: false,
        };
    }
    let primary = match err.kind {
        ErrorKind::DiskFull => RecoveryStep::OpenFolder,
        ErrorKind::Io
            if lower.contains("being used by another process")
                || lower.contains("sharing violation")
                || err.message.contains("占用") =>
        {
            RecoveryStep::OpenFolder
        }
        ErrorKind::RemoteChanged => RecoveryStep::SaveAsNew,
        ErrorKind::Protected => RecoveryStep::ExplainLimits,
        ErrorKind::LinkExpired => {
            let status = err
                .message
                .strip_prefix("无法下载：HTTP ")
                .and_then(|s| s.get(..3));
            if status == Some("410") {
                RecoveryStep::FetchNewLink
            } else {
                RecoveryStep::SignIn
            }
        }
        // The rest of the video is there, so only the missing pieces are asked for again.
        ErrorKind::NotFound if err.message.starts_with(PIECES_MISSING) => RecoveryStep::Retry,
        ErrorKind::NotFound => RecoveryStep::FetchNewLink,
        _ => RecoveryStep::Retry,
    };
    RecoveryHint {
        primary,
        message: base,
        allows_change_dir: false,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Op {
    Pause,
    Resume,
}

/// Space key: pause everything that can be paused if anything can; otherwise start.
pub fn space_ops(selected: &[(TaskId, &TaskState)]) -> Vec<(TaskId, Op)> {
    let any_pause = selected.iter().any(|(_, s)| can_pause(s));
    selected
        .iter()
        .filter_map(|(id, s)| {
            if any_pause {
                can_pause(s).then_some((*id, Op::Pause))
            } else {
                can_start(s).then_some((*id, Op::Resume))
            }
        })
        .collect()
}

/// ffmpeg is needed and not there. The engine says so in words of its own; this is the one
/// place that knows them.
fn ffmpeg_missing(err: &Error) -> bool {
    err.is_needs_ffmpeg()
        || err.message.contains("需要 ffmpeg")
        || err.message.contains("无法启动 ffmpeg")
}

/// Why a task failed. Unlike an answer of the service, "not found" is about its file.
pub fn failure_text(lang: Lang, err: &Error) -> String {
    if let Some(count) = err.message.strip_prefix(PIECES_MISSING) {
        return match lang {
            Lang::Zh => err.message.clone(),
            Lang::En => {
                let number = |c: &char| c.is_ascii_digit();
                let count: String = count.chars().take_while(number).collect();
                format!("Couldn't download all of it: the server lacks {count} pieces")
            }
        };
    }
    let gone = err.kind == ErrorKind::NotFound && err.status.is_none();
    let err = if gone {
        &err.clone().with_status(404)
    } else {
        err
    };
    error_text(lang, err)
}

/// User-facing error sentence, after the window's own wording rules (Chinese starts with 无法).
pub fn error_text(lang: Lang, err: &Error) -> String {
    let (zh, en) = match err.kind {
        _ if ffmpeg_missing(err) => (
            "无法完成：需要 ffmpeg，请安装后重试",
            "Couldn't finish: this needs ffmpeg. Install it, then try again.",
        ),
        ErrorKind::Internal if err.message.contains("ffmpeg") => (
            "无法完成：ffmpeg 处理不了这个文件",
            "Couldn't finish: ffmpeg can't handle this file",
        ),
        ErrorKind::Network | ErrorKind::Timeout if err.message.starts_with("无法连接代理") => {
            (
                "无法连接代理：请确认代理程序已启动",
                "Couldn't reach the proxy. Check that it is running.",
            )
        }
        ErrorKind::InvalidInput if err.message.contains("FTP 不能经过代理") => (
            "无法下载：FTP 不能经过代理，而设置不允许直连",
            "Couldn't download: FTP can't use a proxy, and settings don't allow going direct",
        ),
        ErrorKind::Network => ("无法连接：网络出错", "Couldn't connect: network error"),
        ErrorKind::Timeout => ("无法连接：等待超时", "Couldn't connect: timed out"),
        // Older daemons and non-HTTP sources share this kind. Only surface known
        // status codes, never a raw backend message that might include a URL.
        ErrorKind::LinkExpired => match err
            .message
            .strip_prefix("无法下载：HTTP ")
            .and_then(|s| s.get(..3))
        {
            Some("401") => (
                "无法下载：HTTP 401，需要登录或重新验证身份",
                "Couldn't download (HTTP 401). Sign in again.",
            ),
            Some("403") => (
                "无法下载：HTTP 403，服务器拒绝访问，请检查权限或换用其他镜像",
                "Couldn't download (HTTP 403). Check access or try another mirror.",
            ),
            Some("410") => (
                "无法下载：HTTP 410，资源已移除，请更换链接",
                "Couldn't download (HTTP 410). The resource is gone. Paste a new link.",
            ),
            _ => (
                "无法下载：请检查登录状态或更换链接",
                "Couldn't download. Check your sign-in or paste a new link.",
            ),
        },
        ErrorKind::NotFound if err.status.is_some() => (
            "服务器上没有这个文件，请换一个新链接",
            "The file is no longer on the server. Paste a new link.",
        ),
        ErrorKind::HttpStatus if err.status == Some(429) => (
            "服务器说请求太多",
            "The server says there are too many requests",
        ),
        ErrorKind::HttpStatus if err.server_trouble() => {
            ("服务器暂时出错", "The server has a problem right now")
        }
        ErrorKind::HttpStatus => (
            "无法下载：服务器返回了错误",
            "Couldn't download: the server returned an error",
        ),
        ErrorKind::RemoteChanged => (
            "无法继续：服务器上的文件已经变了",
            "Couldn't continue: the file on the server changed",
        ),
        ErrorKind::DiskFull => ("无法保存：磁盘空间不足", "Couldn't save: the disk is full"),
        ErrorKind::Io => ("无法读写文件", "Couldn't read or write the file"),
        ErrorKind::Protected => (
            "无法下载：不支持这种加密或受保护的内容",
            "Couldn't download: this encryption or protection isn't supported",
        ),
        ErrorKind::InvalidInput => (
            "无法下载：链接或设置无效",
            "Couldn't download: the link or setting is invalid",
        ),
        ErrorKind::NotFound => ("无法找到任务", "Couldn't find the task"),
        ErrorKind::Cancelled => ("已取消", "Cancelled"),
        ErrorKind::Internal => ("无法完成：内部错误", "Couldn't finish: internal error"),
    };
    lang.t(zh, en).to_string()
}

/// Checked before anything is sent to the daemon.
pub fn looks_like_url(input: &str) -> bool {
    let s = input.trim();
    let rest = ["https://", "http://", "ftp://"].iter().find_map(|scheme| {
        s.get(..scheme.len())
            .filter(|head| head.eq_ignore_ascii_case(scheme))
            .map(|head| &s[head.len()..])
    });
    rest.is_some_and(|r| !r.is_empty() && !r.starts_with('/') && !r.contains(char::is_whitespace))
}

/// The links in a pasted text, each once; `None` when something else is in it too.
pub fn links_in(text: &str) -> Option<Vec<String>> {
    let mut links: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for word in text.split_whitespace() {
        if !looks_like_url(word) {
            return None;
        }
        if seen.insert(word) {
            links.push(word.to_string());
        }
    }
    (!links.is_empty()).then_some(links)
}

/// Puts a sign-in into an address as `user:password@`; special characters are escaped.
pub fn with_sign_in(url: &str, user: &str, password: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://").filter(|_| !user.is_empty()) else {
        return url.to_string();
    };
    let host_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let start = rest[..host_end].rfind('@').map_or(0, |at| at + 1);
    let password = if password.is_empty() {
        String::new()
    } else {
        format!(":{}", escape(password))
    };
    format!("{scheme}://{}{password}@{}", escape(user), &rest[start..])
}

fn escape(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn unescape(text: &str) -> String {
    let bytes = text.as_bytes();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < bytes.len() {
        let hex = (bytes[i] == b'%')
            .then(|| text.get(i + 1..i + 3))
            .flatten()
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(hex.unwrap_or(bytes[i]));
        i += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A proxy as the settings page edits it: address, user name and password.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProxyForm {
    pub address: String,
    pub user: String,
    pub password: String,
}

impl ProxyForm {
    pub fn parse(url: &str) -> Self {
        let (scheme, rest) = url.split_once("://").unwrap_or(("http", url));
        let (sign_in, host) = rest.rsplit_once('@').unwrap_or(("", rest));
        let (user, password) = sign_in.split_once(':').unwrap_or((sign_in, ""));
        ProxyForm {
            address: if scheme == "http" || host.is_empty() {
                host.to_string()
            } else {
                format!("{scheme}://{host}")
            },
            user: unescape(user),
            password: unescape(password),
        }
    }

    /// The whole address, or `None` while it isn't one. Without a scheme it is an HTTP proxy.
    pub fn url(&self) -> Option<String> {
        let address = self.address.trim().trim_end_matches('/');
        let (scheme, host) = match address.split_once("://") {
            Some((scheme, host)) => (scheme.to_ascii_lowercase(), host),
            None => ("http".to_string(), address),
        };
        let (name, port) = host.rsplit_once(':')?;
        let fine = ["http", "https", "socks5", "socks5h"].contains(&scheme.as_str())
            && !name.is_empty()
            && !name.contains(|c: char| c.is_whitespace() || "/@?#".contains(c))
            && port.parse::<u16>().is_ok_and(|p| p > 0);
        fine.then(|| with_sign_in(&format!("{scheme}://{host}"), &self.user, &self.password))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sluice_core::TaskKind;
    use std::path::PathBuf;

    fn task(id: u64, created: u64, state: TaskState) -> TaskView {
        TaskView {
            id: TaskId(id),
            kind: TaskKind::Http,
            url: format!("https://example.test/file{id}"),
            dir: PathBuf::from(r"C:\Downloads"),
            file_name: format!("file{id}.bin"),
            state,
            total: Some(100),
            done: 0,
            pieces_done: None,
            bytes_per_sec: 0,
            eta_secs: None,
            connections: 4,
            speed_limit: 0,
            resumable: true,
            pieces: Vec::new(),
            variants: Vec::new(),
            created_unix: created,
            finished_unix: None,
            retry: None,
        }
    }

    fn sample() -> Vec<TaskView> {
        vec![
            task(1, 100, TaskState::Running),
            task(2, 300, TaskState::Done),
            task(
                3,
                200,
                TaskState::Failed {
                    error: Error::new(ErrorKind::LinkExpired, "expired"),
                },
            ),
            task(4, 400, TaskState::Paused),
            task(5, 500, TaskState::AwaitingConfirm),
            task(
                6,
                600,
                TaskState::Failed {
                    error: Error::new(ErrorKind::Network, "gone"),
                },
            ),
        ]
    }

    fn ids(tasks: &[TaskView], filter: Filter, search: &str, sort: Sort) -> Vec<u64> {
        arrange(tasks, filter, search, sort, false)
            .iter()
            .map(|id| id.0)
            .collect()
    }

    #[test]
    fn a_task_waiting_for_the_network_says_why_and_how_long() {
        let mut t = task(1, 1, TaskState::Queued);
        assert_eq!(retry_text(Lang::Zh, &t, 100), None);
        t.retry = Some(sluice_core::WaitingRetry {
            at_unix: 115,
            error: Error::new(ErrorKind::Network, "https://a.test/?k=SECRET"),
        });
        assert_eq!(
            retry_text(Lang::Zh, &t, 100).unwrap(),
            "无法连接：网络出错 · 15 秒后自动重试"
        );
        assert_eq!(
            retry_text(Lang::En, &t, 200).unwrap(),
            "Couldn't connect: network error · trying again in 0 s"
        );
    }

    #[test]
    fn names_are_ordered_as_people_do_and_every_order_can_be_reversed() {
        let names = [
            "file 10.zip",
            "File 2.zip",
            "a.zip",
            "file 2.zip",
            "file 002b",
        ];
        let tasks: Vec<_> = (1..)
            .zip(names)
            .map(|(id, name)| {
                let mut t = task(id, id, TaskState::Paused);
                (t.file_name, t.total) = (name.into(), Some(id / 2));
                t
            })
            .collect();
        let show = |sort, reverse| -> Vec<u64> {
            let ids = arrange(&tasks, Filter::All, "", sort, reverse);
            ids.iter().map(|id| id.0).collect()
        };
        // Equal ones stay newest first in both directions.
        assert_eq!(show(Sort::Name, false), [3, 4, 2, 5, 1]);
        assert_eq!(show(Sort::Name, true), [1, 5, 4, 2, 3]);
        assert_eq!(show(Sort::Size, false), [5, 4, 3, 2, 1]);
        assert_eq!(show(Sort::Size, true), [1, 3, 2, 5, 4]);
        assert_eq!(show(Sort::Added, true), [1, 2, 3, 4, 5]);
    }

    #[test]
    fn filters_show_the_newest_first() {
        let tasks = sample();
        let show = |filter| ids(&tasks, filter, "", Sort::Added);
        assert_eq!(show(Filter::All), vec![6, 5, 4, 2, 3, 1]);
        assert_eq!(show(Filter::Active), vec![5, 4, 1]);
        assert_eq!(show(Filter::Done), vec![2]);
        assert_eq!(show(Filter::Failed), vec![6, 3]);
    }

    #[test]
    fn kinds_follow_the_extension() {
        let mut tasks = sample();
        tasks[0].file_name = "a.MKV".into();
        tasks[1].kind = TaskKind::Hls;
        let show = |category| ids(&tasks, Filter::Kind(category), "", Sort::Added);
        assert_eq!(show(Category::Video), vec![2, 1]);
        assert_eq!(show(Category::Audio), Vec::<u64>::new());
        assert_eq!(show(Category::Other), vec![6, 5, 4, 3]);
    }

    #[test]
    fn search_needs_every_word_in_name_or_address() {
        let mut tasks = sample();
        tasks[0].file_name = "Lecture 07 网络.mp4".into();
        let find = |s| ids(&tasks, Filter::All, s, Sort::Added);
        assert_eq!(find("lecture 网络"), vec![1]);
        assert_eq!(find("lecture missing"), Vec::<u64>::new());
        assert_eq!(find("example.test/FILE2"), vec![2]);
        assert_eq!(find("  ").len(), 6);
    }

    #[test]
    fn sorting_keeps_equal_ones_newest_first() {
        let mut tasks = sample();
        tasks[3].file_name = "AAA.bin".into();
        tasks[1].total = Some(900);
        tasks[0].total = None;
        assert_eq!(ids(&tasks, Filter::All, "", Sort::Name)[0], 4);
        let by_size = ids(&tasks, Filter::All, "", Sort::Size);
        assert_eq!(by_size, vec![2, 6, 5, 4, 3, 1]);
        let by_status = ids(&tasks, Filter::All, "", Sort::Status);
        assert_eq!(by_status, vec![5, 1, 4, 6, 3, 2]);
    }

    #[test]
    fn plain_click_selects_one() {
        let mut s = Selection::default();
        s.click(
            TaskId(2),
            &[TaskId(1), TaskId(2), TaskId(3)],
            Mods::default(),
        );
        assert!(s.contains(TaskId(2)));
        assert_eq!(s.len(), 1);
        s.click(
            TaskId(3),
            &[TaskId(1), TaskId(2), TaskId(3)],
            Mods::default(),
        );
        assert_eq!(s.ids().collect::<Vec<_>>(), vec![TaskId(3)]);
    }

    #[test]
    fn ctrl_click_toggles() {
        let visible = [TaskId(1), TaskId(2), TaskId(3)];
        let mut s = Selection::default();
        s.click(TaskId(1), &visible, Mods::default());
        s.click(
            TaskId(3),
            &visible,
            Mods {
                ctrl: true,
                shift: false,
            },
        );
        assert_eq!(s.ids().collect::<Vec<_>>(), vec![TaskId(1), TaskId(3)]);
        s.click(
            TaskId(1),
            &visible,
            Mods {
                ctrl: true,
                shift: false,
            },
        );
        assert_eq!(s.ids().collect::<Vec<_>>(), vec![TaskId(3)]);
    }

    #[test]
    fn shift_click_selects_range_from_anchor() {
        let visible = [TaskId(1), TaskId(2), TaskId(3), TaskId(4)];
        let mut s = Selection::default();
        s.click(TaskId(2), &visible, Mods::default());
        s.click(
            TaskId(4),
            &visible,
            Mods {
                ctrl: false,
                shift: true,
            },
        );
        assert_eq!(
            s.ids().collect::<Vec<_>>(),
            vec![TaskId(2), TaskId(3), TaskId(4)]
        );
        // Anchor stays at 2, so a second Shift+click goes back up.
        s.click(
            TaskId(1),
            &visible,
            Mods {
                ctrl: false,
                shift: true,
            },
        );
        assert_eq!(s.ids().collect::<Vec<_>>(), vec![TaskId(1), TaskId(2)]);
        assert_eq!(s.primary(), Some(TaskId(2)));
    }

    #[test]
    fn shift_without_anchor_selects_one() {
        let visible = [TaskId(1), TaskId(2)];
        let mut s = Selection::default();
        s.click(
            TaskId(2),
            &visible,
            Mods {
                ctrl: false,
                shift: true,
            },
        );
        assert_eq!(s.ids().collect::<Vec<_>>(), vec![TaskId(2)]);
    }

    #[test]
    fn select_all_and_retain() {
        let visible = [TaskId(1), TaskId(2), TaskId(3)];
        let mut s = Selection::default();
        s.select_all(&visible);
        assert_eq!(s.len(), 3);
        let existing: BTreeSet<TaskId> = [TaskId(1), TaskId(3)].into_iter().collect();
        s.retain(&existing);
        assert_eq!(s.ids().collect::<Vec<_>>(), vec![TaskId(1), TaskId(3)]);
        // Anchor 1 is still there.
        assert_eq!(s.primary(), Some(TaskId(1)));
        s.retain(&[TaskId(3)].into_iter().collect());
        assert_eq!(s.ids().collect::<Vec<_>>(), vec![TaskId(3)]);
        assert_eq!(s.primary(), Some(TaskId(3)));
    }

    #[test]
    fn a_box_touches_the_rows_between_its_edges() {
        assert_eq!(rows_between(10.0, 130.0, 56.0, 5), 0..3);
        assert_eq!(rows_between(130.0, 10.0, 56.0, 5), 0..3);
        assert_eq!(rows_between(60.0, 60.0, 56.0, 5), 1..2);
        assert_eq!(rows_between(-40.0, 20.0, 56.0, 5), 0..1);
        assert_eq!(rows_between(-40.0, -1.0, 56.0, 5), 0..0);
        assert!(rows_between(300.0, 900.0, 56.0, 5).is_empty());
        assert_eq!(rows_between(230.0, 9000.0, 56.0, 5), 4..5);
        assert!(rows_between(0.0, 100.0, 56.0, 0).is_empty());
    }

    #[test]
    fn a_box_replaces_adds_or_switches() {
        let visible = [TaskId(1), TaskId(2), TaskId(3), TaskId(4)];
        let mut before = Selection::default();
        before.select_only(TaskId(1));
        let (ctrl, shift) = (
            Mods {
                ctrl: true,
                shift: false,
            },
            Mods {
                ctrl: false,
                shift: true,
            },
        );
        let pulled = |touched: &[TaskId], down, mods| {
            let mut s = before.clone();
            s.pull(&before, touched, &visible, down, mods);
            (s.ids().map(|id| id.0).collect::<Vec<_>>(), s.primary())
        };
        let none = Mods::default();
        assert_eq!(
            pulled(&visible[1..3], true, none),
            (vec![2, 3], Some(TaskId(2)))
        );
        assert_eq!(
            pulled(&visible[1..3], false, none),
            (vec![2, 3], Some(TaskId(3)))
        );
        assert_eq!(pulled(&[], true, none), (vec![], None));
        assert_eq!(pulled(&visible[2..], true, shift).0, vec![1, 3, 4]);
        assert_eq!(pulled(&visible[..2], true, ctrl).0, vec![2]);
        // Pulled back to nothing: what was selected before is back.
        assert_eq!(pulled(&[], true, ctrl), (vec![1], Some(TaskId(1))));
    }

    #[test]
    fn a_box_forgets_tasks_that_left_the_list() {
        let mut before = Selection::default();
        before.select_only(TaskId(9));
        let mut s = before.clone();
        let shift = Mods {
            ctrl: false,
            shift: true,
        };
        s.pull(&before, &[TaskId(1)], &[TaskId(1), TaskId(2)], true, shift);
        assert_eq!(s.ids().collect::<Vec<_>>(), vec![TaskId(1)]);
    }

    #[test]
    fn arrows_go_on_from_the_row_reached_last() {
        let visible = [TaskId(5), TaskId(4), TaskId(3), TaskId(2), TaskId(1)];
        let chosen = |s: &Selection| s.ids().map(|id| id.0).collect::<Vec<_>>();
        let mut s = Selection::default();
        assert_eq!(s.step(&visible, 1, false), Some(TaskId(5)));
        assert_eq!(s.step(&visible, 1, false), Some(TaskId(4)));
        s.step(&visible, 1, true);
        assert_eq!(s.step(&visible, 1, true), Some(TaskId(2)));
        assert_eq!(chosen(&s), [2, 3, 4]);
        assert_eq!(s.focus(), Some(TaskId(2)));
        s.step(&visible, -1, true);
        assert_eq!(chosen(&s), [3, 4]);
        s.step(&visible, -1, true);
        s.step(&visible, -1, true);
        s.step(&visible, -1, true);
        assert_eq!(
            chosen(&s),
            [4, 5],
            "turns around at the anchor, stops at the end"
        );
        s.step(&visible, 1, false);
        assert_eq!(chosen(&s), [4]);
        assert_eq!(Selection::default().step(&[], 1, true), None);
    }

    #[test]
    fn groups_count_the_selected_by_state() {
        let failed = TaskState::Failed {
            error: Error::new(ErrorKind::Network, "x"),
        };
        let got = groups([
            (TaskId(1), &TaskState::Done),
            (TaskId(2), &TaskState::Queued),
            (TaskId(3), &failed),
            (TaskId(4), &TaskState::Running),
            (TaskId(5), &TaskState::Done),
        ]);
        let ids = |ids: &[u64]| ids.iter().map(|id| TaskId(*id)).collect::<BTreeSet<_>>();
        assert_eq!(
            got,
            [
                (Status::Running, ids(&[2, 4])),
                (Status::Failed, ids(&[3])),
                (Status::Done, ids(&[1, 5])),
            ]
        );
    }

    #[test]
    fn space_pauses_when_anything_can_pause() {
        let running = TaskState::Running;
        let paused = TaskState::Paused;
        let done = TaskState::Done;
        let ops = space_ops(&[
            (TaskId(1), &running),
            (TaskId(2), &paused),
            (TaskId(3), &done),
        ]);
        assert_eq!(ops, vec![(TaskId(1), Op::Pause)]);

        let ops = space_ops(&[
            (TaskId(1), &paused),
            (
                TaskId(2),
                &TaskState::Failed {
                    error: Error::new(ErrorKind::Network, "x"),
                },
            ),
            (TaskId(3), &done),
        ]);
        assert_eq!(ops, vec![(TaskId(1), Op::Resume), (TaskId(2), Op::Resume)]);

        let ops = space_ops(&[(TaskId(1), &TaskState::AwaitingConfirm), (TaskId(2), &done)]);
        assert_eq!(ops, vec![(TaskId(1), Op::Resume)]);
        assert!(space_ops(&[(TaskId(2), &done)]).is_empty());
    }

    #[test]
    fn access_errors_keep_http_status_without_showing_server_text() {
        for status in [401, 403, 410] {
            let e = Error::new(
                ErrorKind::LinkExpired,
                format!("无法下载：HTTP {status} private-detail"),
            );
            for language in [Lang::Zh, Lang::En] {
                let label = error_text(language, &e);
                assert!(label.contains(&status.to_string()), "{label}");
                assert!(!label.contains("private-detail"));
                if status == 403 {
                    assert!(!label.contains("过期") && !label.contains("expired"));
                }
            }
        }
    }

    #[test]
    fn what_the_server_answered_decides_the_text() {
        let text = |kind, status| error_text(Lang::Zh, &Error::new(kind, "x").with_status(status));
        assert!(text(ErrorKind::NotFound, 404).contains("新链接"));
        assert!(text(ErrorKind::HttpStatus, 429).contains("请求太多"));
        assert!(text(ErrorKind::HttpStatus, 503).contains("暂时"));
        assert_eq!(
            text(ErrorKind::HttpStatus, 418),
            "无法下载：服务器返回了错误"
        );
    }

    #[test]
    fn every_failure_says_why_and_offers_the_next_step() {
        use RecoveryStep::*;
        let e = Error::new;
        let cases = [
            (
                e(ErrorKind::NotFound, "x").with_status(404),
                "服务器上没有",
                FetchNewLink,
            ),
            (e(ErrorKind::NotFound, "ftp"), "服务器上没有", FetchNewLink),
            (
                e(ErrorKind::HttpStatus, "x").with_status(429),
                "请求太多",
                Retry,
            ),
            (
                e(ErrorKind::HttpStatus, "x").with_status(503),
                "暂时出错",
                Retry,
            ),
            (e(ErrorKind::RemoteChanged, "x"), "已经变了", SaveAsNew),
            (e(ErrorKind::DiskFull, "x"), "磁盘空间", OpenFolder),
            (
                e(ErrorKind::Network, "无法连接代理：请确认代理程序已启动"),
                "代理",
                OpenProxySettings,
            ),
            (
                e(
                    ErrorKind::NotFound,
                    "无法下载完整：服务器缺少 3 个片段（共 90 个），其余的已经下载好",
                ),
                "缺少 3 个片段",
                Retry,
            ),
            (Error::needs_ffmpeg(), "需要 ffmpeg", Retry),
            // As crates/hls says it when ffmpeg does not start, and said it up to 0.3.1.
            (
                e(
                    ErrorKind::InvalidInput,
                    "无法合并：有独立音轨，需要 ffmpeg 才能合并",
                ),
                "需要 ffmpeg",
                Retry,
            ),
            (
                e(
                    ErrorKind::InvalidInput,
                    "无法处理声音：这需要 ffmpeg，但电脑上没有找到",
                ),
                "需要 ffmpeg",
                Retry,
            ),
            (
                e(ErrorKind::Internal, "无法启动 ffmpeg：x"),
                "需要 ffmpeg",
                Retry,
            ),
        ];
        for (error, says, step) in cases {
            assert!(failure_text(Lang::Zh, &error).contains(says), "{error}");
            assert!(failure_text(Lang::En, &error).is_ascii(), "{error}");
            assert_eq!(next_step(&TaskState::Failed { error }), Some(step));
        }
        // An answer of the service about an unknown task stays what it is.
        let unknown = e(ErrorKind::NotFound, "x");
        assert_eq!(error_text(Lang::Zh, &unknown), "无法找到任务");
        assert_eq!(next_step(&TaskState::Paused), None);
    }

    #[test]
    fn error_text_follows_wording_rules() {
        for kind in [
            ErrorKind::Network,
            ErrorKind::Timeout,
            ErrorKind::LinkExpired,
            ErrorKind::HttpStatus,
            ErrorKind::RemoteChanged,
            ErrorKind::DiskFull,
            ErrorKind::Io,
            ErrorKind::Protected,
            ErrorKind::InvalidInput,
            ErrorKind::NotFound,
            ErrorKind::Internal,
        ] {
            let e = Error::new(kind, "detail");
            let zh = error_text(Lang::Zh, &e);
            assert!(zh.starts_with("无法"), "{kind:?}: {zh}");
            assert!(!zh.contains('！') && !zh.contains('!'), "{zh}");
            let en = error_text(Lang::En, &e);
            assert!(en.starts_with("Couldn't"), "{kind:?}: {en}");
        }
        assert_eq!(
            error_text(Lang::Zh, &Error::new(ErrorKind::Cancelled, "x")),
            "已取消"
        );
    }

    #[test]
    fn status_labels_and_actions() {
        let expired = TaskState::Failed {
            error: Error::new(ErrorKind::LinkExpired, "expired"),
        };
        let other = TaskState::Failed {
            error: Error::new(ErrorKind::Network, "x"),
        };
        assert!(needs_relink(&expired));
        assert!(!needs_relink(&other));
        assert!(can_resume(&expired));
        assert!(!can_pause(&expired));
        assert!(can_pause(&TaskState::Queued));
        assert!(can_pause(&TaskState::Merging));
        assert!(!can_pause(&TaskState::Done));
        assert_eq!(status_of(&expired), Status::Failed);
        assert_eq!(Status::Failed.label(Lang::Zh), "失败");
        assert_eq!(Status::Awaiting.label(Lang::En), "Waiting for you");
        assert_eq!(Filter::Active.label(Lang::Zh), "未完成");
    }

    #[test]
    fn recovery_hint_covers_reasons_and_redacts_secrets() {
        let err_403 = Error::new(ErrorKind::LinkExpired, "无法下载：HTTP 403，服务器拒绝访问");
        let h403 = recovery_hint(Lang::Zh, &err_403);
        assert!(!h403.message.contains("过期"));
        assert!(h403.message.starts_with("无法"));
        let h403_en = recovery_hint(Lang::En, &err_403);
        assert!(!h403_en.message.to_ascii_lowercase().contains("expired"));

        let disk = recovery_hint(Lang::Zh, &Error::new(ErrorKind::DiskFull, "full"));
        assert_eq!(disk.primary, RecoveryStep::OpenFolder);
        assert!(!disk.message.contains("更换目录"));

        let dirty = Error::new(ErrorKind::Network, "https://a.test/f?token=TOPSECRET");
        assert!(
            !recovery_hint(Lang::Zh, &dirty)
                .message
                .contains("TOPSECRET")
        );
        assert!(
            !recovery_hint(Lang::En, &dirty)
                .message
                .contains("TOPSECRET")
        );

        let canary = Error::new(
            ErrorKind::Io,
            "failed: https://h/x?sig=SECRET&Authorization: Bearer abc at C:\\Users\\AliceSecret\\Downloads\\movie.part",
        );
        for lang in [Lang::Zh, Lang::En] {
            let msg = recovery_hint(lang, &canary).message;
            assert!(!msg.contains("SECRET"), "leaked SECRET in {msg}");
            assert!(!msg.contains("abc"), "leaked token in {msg}");
            assert!(!msg.contains("AliceSecret"), "leaked username in {msg}");
        }
    }

    #[test]
    fn url_check() {
        assert!(looks_like_url("https://example.test/a.bin"));
        assert!(looks_like_url("  HTTP://example.test/x "));
        assert!(!looks_like_url("example.test/a.bin"));
        assert!(looks_like_url("ftp://example.test/a"));
        assert!(!looks_like_url("javascript://example.test/a"));
        assert!(!looks_like_url("链接https://example.test/a"));
        assert!(!looks_like_url("https://"));
        assert!(!looks_like_url("https:///path"));
        assert!(!looks_like_url("https://example.test/a b"));
    }

    #[test]
    fn several_links_can_be_pasted() {
        let two = links_in("https://a.test/1\r\n  https://a.test/2\nhttps://a.test/1\n");
        assert_eq!(two.unwrap(), ["https://a.test/1", "https://a.test/2"]);
        assert_eq!(links_in("see https://a.test/1"), None);
        assert_eq!(links_in(" "), None);
    }

    #[test]
    fn a_sign_in_goes_into_the_address_escaped() {
        assert_eq!(
            with_sign_in("https://a.test:8080/x@y?q=1", "me@home", "p:/ä"),
            "https://me%40home:p%3A%2F%C3%A4@a.test:8080/x@y?q=1"
        );
        assert_eq!(
            with_sign_in("ftp://old:x@a.test", "me", ""),
            "ftp://me@a.test"
        );
        assert_eq!(with_sign_in("https://a.test/", "", "x"), "https://a.test/");
    }

    #[test]
    fn a_proxy_address_survives_the_form() {
        let form = ProxyForm {
            address: "127.0.0.1:2048".into(),
            user: "a b".into(),
            password: "%:@".into(),
        };
        let url = form.url().unwrap();
        assert_eq!(url, "http://a%20b:%25%3A%40@127.0.0.1:2048");
        assert_eq!(ProxyForm::parse(&url), form);
        let socks = ProxyForm::parse("socks5://127.0.0.1:1080");
        assert_eq!(socks.address, "socks5://127.0.0.1:1080");
        assert_eq!(socks.url().unwrap(), "socks5://127.0.0.1:1080");
        for bad in ["", "127.0.0.1", "ftp://a:1", "a:0", "a b:80", "http://:80"] {
            let form = ProxyForm {
                address: bad.into(),
                ..Default::default()
            };
            assert_eq!(form.url(), None, "{bad}");
        }
    }
}

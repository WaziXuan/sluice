//! Pure failure classification, secret redaction, SourceCheck seam and
//! in-memory safe relink sessions (Task 05).
//!
//! Live bindings expire or end at restart. The persistence seam stores only
//! task IDs and deadlines for cleanup.

use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use sluice_core::protocol::{Capture, Reply};
use sluice_core::{Error, ErrorKind, ProbeInfo, RequestSpec, Result, TaskId, TaskKind, TaskState};
use tokio::sync::oneshot;
use url::Url;

use crate::actor::{AWAIT_LINK, Actor, Task, not_found};
use crate::{capture, relink, runner, state::Transition};

static NEXT_SEQ: AtomicU64 = AtomicU64::new(1);

// ---------------------------------------------------------------------------
// Failure classification & recovery guidance
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureReason {
    Transient,
    AuthNeeded,
    ExpiredOrRemoved,
    VersionChanged,
    DiskOrLock,
    ProxyUnavailable,
    UnsupportedOrProtected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrimaryAction {
    RetryWithBackoff,
    SignInOnOrigin,
    FetchNewLink,
    SaveAsNewTask,
    OpenFolder,
    OpenProxySettings,
    ExplainLimits,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryAction {
    RetryNow,
    Pause,
    ReplaceLinkManual,
    PasteLink,
    Defer,
    KeepOriginal,
    OpenFolder,
    OpenProxySettings,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoveryPlan {
    pub reason: FailureReason,
    pub primary: PrimaryAction,
    pub fallbacks: Vec<RecoveryAction>,
    pub explanation_zh: String,
    pub explanation_en: String,
    pub claims_expired: bool,
    pub allows_change_dir: bool,
    pub respects_no_direct_policy: bool,
    pub allows_bypass_protection: bool,
}

fn has_http_status(message: &str, code: &str) -> bool {
    if let Some(rest) = message.strip_prefix("无法下载：HTTP ")
        && rest.starts_with(code)
    {
        return true;
    }
    message.contains(&format!("HTTP {code}"))
        || message.contains(&format!("返回 {code}"))
        || message.contains(&format!("返回了 {code}"))
}

fn is_proxy_error(err: &Error) -> bool {
    let lower = err.message.to_ascii_lowercase();
    err.message.starts_with("无法连接代理")
        || err.message.contains("FTP 不能经过代理")
        || err.message.contains("代理")
        || lower.contains("proxy")
}

fn is_lock_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("being used by another process")
        || lower.contains("sharing violation")
        || lower.contains("file is locked")
        || message.contains("占用")
}

fn is_login_page_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    message.contains("返回了网页")
        || message.contains("需要登录")
        || lower.contains("login page")
        || lower.contains("sign in")
}

/// Maps an engine/manager error into a trustworthy recovery plan.
/// Never embeds raw tokens, cookies, Authorization values or URL queries.
pub fn classify_error(err: &Error) -> RecoveryPlan {
    let _safe = sanitize_text(&err.message);

    // Proxy errors take precedence because Network/Timeout/InvalidInput can all carry them.
    if is_proxy_error(err) {
        return RecoveryPlan {
            reason: FailureReason::ProxyUnavailable,
            primary: PrimaryAction::OpenProxySettings,
            fallbacks: vec![RecoveryAction::OpenProxySettings, RecoveryAction::Pause],
            explanation_zh: "无法连接代理：请检查代理设置；若已禁止直连，不会绕过代理".into(),
            explanation_en: "Couldn't reach the proxy. Check proxy settings; direct fallback stays disabled when disallowed".into(),
            claims_expired: false,
            allows_change_dir: false,
            respects_no_direct_policy: true,
            allows_bypass_protection: false,
        };
    }

    match err.kind {
        ErrorKind::DiskFull => RecoveryPlan {
            reason: FailureReason::DiskOrLock,
            primary: PrimaryAction::OpenFolder,
            fallbacks: vec![RecoveryAction::OpenFolder, RecoveryAction::RetryNow],
            explanation_zh: "无法保存：磁盘空间不足，请打开下载目录清理空间后重试".into(),
            explanation_en: "Couldn't save: the disk is full. Open the folder, free space, then try again".into(),
            claims_expired: false,
            allows_change_dir: false,
            respects_no_direct_policy: true,
            allows_bypass_protection: false,
        },
        ErrorKind::Io if is_lock_error(&err.message) => RecoveryPlan {
            reason: FailureReason::DiskOrLock,
            primary: PrimaryAction::OpenFolder,
            fallbacks: vec![RecoveryAction::OpenFolder, RecoveryAction::RetryNow],
            explanation_zh: "无法写入文件：文件正被其他程序占用，请解除占用后重试".into(),
            explanation_en: "Couldn't write the file: it is used by another process. Close that program and try again".into(),
            claims_expired: false,
            allows_change_dir: false,
            respects_no_direct_policy: true,
            allows_bypass_protection: false,
        },
        ErrorKind::Io => RecoveryPlan {
            reason: FailureReason::DiskOrLock,
            primary: PrimaryAction::OpenFolder,
            fallbacks: vec![RecoveryAction::OpenFolder, RecoveryAction::RetryNow],
            explanation_zh: "无法读写文件：请检查下载目录权限与磁盘状态后重试".into(),
            explanation_en: "Couldn't read or write the file. Check folder access and disk state, then try again".into(),
            claims_expired: false,
            allows_change_dir: false,
            respects_no_direct_policy: true,
            allows_bypass_protection: false,
        },
        ErrorKind::RemoteChanged => RecoveryPlan {
            reason: FailureReason::VersionChanged,
            primary: PrimaryAction::SaveAsNewTask,
            fallbacks: vec![RecoveryAction::KeepOriginal, RecoveryAction::PasteLink],
            explanation_zh: "无法继续：服务器上的文件版本已变，建议另存为新任务并保留原进度".into(),
            explanation_en: "Couldn't continue: the server file version changed. Save as a new download and keep original progress".into(),
            claims_expired: false,
            allows_change_dir: false,
            respects_no_direct_policy: true,
            allows_bypass_protection: false,
        },
        ErrorKind::Protected => RecoveryPlan {
            reason: FailureReason::UnsupportedOrProtected,
            primary: PrimaryAction::ExplainLimits,
            fallbacks: vec![RecoveryAction::KeepOriginal],
            explanation_zh: "无法下载：内容受加密或保护限制，Sluice 不会绕过保护".into(),
            explanation_en: "Couldn't download: this content is protected and Sluice won't bypass protection".into(),
            claims_expired: false,
            allows_change_dir: false,
            respects_no_direct_policy: true,
            allows_bypass_protection: false,
        },
        ErrorKind::Internal if err.message.contains("ffmpeg") || err.message.contains("FFmpeg") => {
            RecoveryPlan {
                reason: FailureReason::UnsupportedOrProtected,
                primary: PrimaryAction::ExplainLimits,
                fallbacks: vec![RecoveryAction::KeepOriginal],
                explanation_zh: "无法合并：未找到 FFmpeg 或格式不受支持，已保留可复用的分段文件".into(),
                explanation_en: "Couldn't merge: FFmpeg is missing or the format isn't supported. Existing segment files are kept".into(),
                claims_expired: false,
                allows_change_dir: false,
                respects_no_direct_policy: true,
                allows_bypass_protection: false,
            }
        }
        ErrorKind::LinkExpired => {
            if has_http_status(&err.message, "410") {
                RecoveryPlan {
                    reason: FailureReason::ExpiredOrRemoved,
                    primary: PrimaryAction::FetchNewLink,
                    fallbacks: vec![RecoveryAction::PasteLink, RecoveryAction::Defer],
                    explanation_zh: "无法下载：HTTP 410，资源已过期或移除，请获取新链接或粘贴新地址".into(),
                    explanation_en: "Couldn't download (HTTP 410). The resource is expired or removed. Fetch or paste a new link".into(),
                    claims_expired: true,
                    allows_change_dir: false,
                    respects_no_direct_policy: true,
                    allows_bypass_protection: false,
                }
            } else if has_http_status(&err.message, "401") || is_login_page_error(&err.message) {
                RecoveryPlan {
                    reason: FailureReason::AuthNeeded,
                    primary: PrimaryAction::SignInOnOrigin,
                    fallbacks: vec![RecoveryAction::ReplaceLinkManual, RecoveryAction::PasteLink],
                    explanation_zh: "无法下载：需要登录或重新验证身份，请返回原站登录后重试或手动换链接".into(),
                    explanation_en: "Couldn't download: sign-in is required. Sign in on the origin site or replace the link manually".into(),
                    claims_expired: false,
                    allows_change_dir: false,
                    respects_no_direct_policy: true,
                    allows_bypass_protection: false,
                }
            } else if has_http_status(&err.message, "403") {
                // 403 alone NEVER claims the link expired.
                RecoveryPlan {
                    reason: FailureReason::AuthNeeded,
                    primary: PrimaryAction::SignInOnOrigin,
                    fallbacks: vec![RecoveryAction::ReplaceLinkManual, RecoveryAction::PasteLink],
                    explanation_zh: "无法下载：HTTP 403，服务器拒绝访问，请返回原站检查权限或手动换链接".into(),
                    explanation_en: "Couldn't download (HTTP 403). Access was refused; check sign-in on the origin site or replace the link manually".into(),
                    claims_expired: false,
                    allows_change_dir: false,
                    respects_no_direct_policy: true,
                    allows_bypass_protection: false,
                }
            } else {
                RecoveryPlan {
                    reason: FailureReason::AuthNeeded,
                    primary: PrimaryAction::SignInOnOrigin,
                    fallbacks: vec![RecoveryAction::ReplaceLinkManual, RecoveryAction::PasteLink],
                    explanation_zh: "无法下载：请返回原站检查登录状态，或手动更换链接".into(),
                    explanation_en: "Couldn't download. Check sign-in on the origin site or replace the link manually".into(),
                    claims_expired: false,
                    allows_change_dir: false,
                    respects_no_direct_policy: true,
                    allows_bypass_protection: false,
                }
            }
        }
        ErrorKind::NotFound => RecoveryPlan {
            reason: FailureReason::ExpiredOrRemoved,
            primary: PrimaryAction::FetchNewLink,
            fallbacks: vec![RecoveryAction::PasteLink, RecoveryAction::Defer],
            explanation_zh: "无法找到资源：文件可能已移除，请获取新链接或稍后处理".into(),
            explanation_en: "Couldn't find the resource. It may have been removed. Fetch a new link or handle it later".into(),
            claims_expired: true,
            allows_change_dir: false,
            respects_no_direct_policy: true,
            allows_bypass_protection: false,
        },
        ErrorKind::Network | ErrorKind::Timeout | ErrorKind::HttpStatus | ErrorKind::Cancelled => {
            RecoveryPlan {
                reason: FailureReason::Transient,
                primary: PrimaryAction::RetryWithBackoff,
                fallbacks: vec![RecoveryAction::RetryNow, RecoveryAction::Pause],
                explanation_zh: "无法连接：网络波动或服务端繁忙，可等待重试、立即重试或暂停".into(),
                explanation_en: "Couldn't connect: network trouble or server busy. Wait for retry, try again now, or pause".into(),
                claims_expired: false,
                allows_change_dir: false,
                respects_no_direct_policy: true,
                allows_bypass_protection: false,
            }
        }
        ErrorKind::InvalidInput | ErrorKind::Internal => RecoveryPlan {
            reason: FailureReason::UnsupportedOrProtected,
            primary: PrimaryAction::ExplainLimits,
            fallbacks: vec![RecoveryAction::KeepOriginal, RecoveryAction::PasteLink],
            explanation_zh: "无法继续：请求无效或当前格式不受支持，已保留原有信息".into(),
            explanation_en: "Couldn't continue: the request is invalid or unsupported. Existing details are kept".into(),
            claims_expired: false,
            allows_change_dir: false,
            respects_no_direct_policy: true,
            allows_bypass_protection: false,
        },
    }
}

// ---------------------------------------------------------------------------
// Redaction and URL safety
// ---------------------------------------------------------------------------

const MAX_SANITIZED_LEN: usize = 320;

/// Strips URL userinfo, query strings, fragments, Cookie/Authorization header
/// values, Bearer/Basic tokens and secret key-value pairs.
pub fn sanitize_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len().min(MAX_SANITIZED_LEN));
    for (idx, line) in input.split('\n').enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        out.push_str(&sanitize_line(line));
    }
    if out.chars().count() > MAX_SANITIZED_LEN {
        out.chars().take(MAX_SANITIZED_LEN).collect()
    } else {
        out
    }
}

fn sanitize_line(line: &str) -> String {
    let mut words = Vec::new();
    let mut skip_header_value = false;
    let mut skip_auth_scheme = false;
    for raw in line.split_whitespace() {
        let lower = raw.to_ascii_lowercase();
        if skip_header_value {
            // Keep scrubbing subsequent tokens belonging to Cookie / Authorization header values
            // until we hit something that looks like a new header name ending with ':'.
            if raw.ends_with(':') || is_header_prefix(&lower).is_some() {
                skip_header_value = false;
            } else {
                words.push("[redacted]".to_string());
                continue;
            }
        }
        if skip_auth_scheme {
            skip_auth_scheme = false;
            words.push("[redacted]".to_string());
            continue;
        }
        if let Some((hdr_len, has_inline_value)) = is_header_prefix(&lower) {
            skip_header_value = true;
            words.push(raw[..hdr_len].to_string());
            words.push("[redacted]".to_string());
            let _ = has_inline_value;
            continue;
        }
        if lower == "bearer" || lower == "basic" || lower == "digest" {
            skip_auth_scheme = true;
            words.push(raw.to_string());
            continue;
        }
        if let Some(clean_token) = redact_embedded_urls(raw) {
            words.push(clean_token);
            continue;
        }
        if is_user_path(raw) {
            words.push("[path]".to_string());
            continue;
        }
        if let Some(clean_kv) = redact_secret_kv(raw) {
            words.push(clean_kv);
            continue;
        }
        words.push(raw.to_string());
    }
    words.join(" ")
}

fn is_header_prefix(lower: &str) -> Option<(usize, bool)> {
    for name in ["cookie:", "set-cookie:", "authorization:"] {
        if lower.starts_with(name) {
            return Some((name.len(), lower.len() > name.len()));
        }
    }
    None
}

fn redact_embedded_urls(token: &str) -> Option<String> {
    let mut idx = 0;
    let mut changed = false;
    let mut out = String::with_capacity(token.len());
    while let Some(rel) = token[idx..].find("://") {
        let scheme_pos = idx + rel;
        let mut scheme_start = scheme_pos;
        while scheme_start > idx {
            let b = token.as_bytes()[scheme_start - 1];
            if b.is_ascii_alphanumeric() || b == b'+' || b == b'-' || b == b'.' {
                scheme_start -= 1;
            } else {
                break;
            }
        }
        let prefix = &token[scheme_start..scheme_pos];
        if prefix.is_empty() {
            out.push_str(&token[idx..scheme_pos + 3]);
            idx = scheme_pos + 3;
            continue;
        }
        let after_scheme = scheme_pos + 3;
        let mut url_end = token.len();
        for (off, ch) in token[after_scheme..].char_indices() {
            if matches!(ch, '"' | '\'' | ')' | ']' | '>' | ',' | ';') {
                url_end = after_scheme + off;
                break;
            }
        }
        let raw_url = &token[after_scheme..url_end];
        let host_end = raw_url.find(['/', '?', '#']).unwrap_or(raw_url.len());
        let authority = &raw_url[..host_end];
        let clean_authority = match authority.rsplit_once('@') {
            Some((_, host)) => host,
            None => authority,
        };
        let rest = &raw_url[host_end..];
        let path_end = rest.find(['?', '#']).unwrap_or(rest.len());
        let path = &rest[..path_end];
        out.push_str(&token[idx..scheme_start]);
        out.push_str(prefix);
        out.push_str("://");
        out.push_str(clean_authority);
        out.push_str(path);
        changed = true;
        idx = url_end;
    }
    if !changed {
        return None;
    }
    out.push_str(&token[idx..]);
    Some(out)
}

fn is_user_path(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    let has_win_drive = token.len() >= 3
        && token.as_bytes()[0].is_ascii_alphabetic()
        && token.as_bytes()[1] == b':'
        && (token.as_bytes()[2] == b'\\' || token.as_bytes()[2] == b'/');
    if has_win_drive && (lower.contains("\\users\\") || lower.contains("/users/")) {
        return true;
    }
    lower.starts_with("/users/") || lower.starts_with("/home/")
}

fn redact_secret_kv(raw: &str) -> Option<String> {
    let (k, v) = raw.split_once('=')?;
    if v.is_empty() {
        return None;
    }
    let key = k
        .trim_start_matches(['?', '&', '(', '"', '\'', '[', '{'])
        .to_ascii_lowercase();
    let is_secret = matches!(
        key.as_str(),
        "token"
            | "access_token"
            | "refresh_token"
            | "sig"
            | "signature"
            | "x-amz-signature"
            | "x-amz-credential"
            | "x-amz-security-token"
            | "key"
            | "password"
            | "pass"
            | "secret"
            | "auth"
            | "cookie"
    );
    if is_secret {
        Some(format!("{k}=[redacted]"))
    } else {
        None
    }
}

/// Extracts a sanitized `scheme://host[:port]` origin from an HTTP(S) URL.
pub fn sanitize_origin(raw: &str) -> Option<String> {
    let url = Url::parse(raw.trim()).ok()?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return None;
    }
    let host = url.host_str()?;
    Some(match url.port() {
        Some(port) => format!("{}://{host}:{port}", url.scheme()),
        None => format!("{}://{host}", url.scheme()),
    })
}

fn strip_url_path_only(raw: &str) -> Option<String> {
    let url = Url::parse(raw.trim()).ok()?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return None;
    }
    let host = url.host_str()?;
    let origin = match url.port() {
        Some(port) => format!("{}://{host}:{port}", url.scheme()),
        None => format!("{}://{host}", url.scheme()),
    };
    Some(format!("{origin}{}", url.path()))
}

/// Returns a safe page URL to open when returning to the origin site.
/// Never returns non-HTTP(S) schemes, userinfo, query strings, fragments,
/// or the download URL itself.
pub fn safe_return_page_url(page_url: Option<&str>, download_url: &str) -> Option<String> {
    let clean_page = strip_url_path_only(page_url?)?;
    if let Some(clean_dl) = strip_url_path_only(download_url)
        && clean_page == clean_dl
    {
        return None;
    }
    Some(clean_page)
}

// ---------------------------------------------------------------------------
// SourceCheck seam (replaced by Task 04's SourceIdentity after merge)
// ---------------------------------------------------------------------------

/// Strong ETag per RFC 9110: quoted (`"..."`), non-empty inner value, no inner quotes,
/// and not prefixed with `W/`/`w/`. Unquoted values are treated as weak.
pub fn is_strong_etag(etag: Option<&str>) -> bool {
    let Some(raw) = etag else {
        return false;
    };
    let trimmed = raw.trim();
    if trimmed.len() < 2 {
        return false;
    }
    if trimmed[..2].eq_ignore_ascii_case("w/") {
        return false;
    }
    if !(trimmed.starts_with('"') && trimmed.ends_with('"')) {
        return false;
    }
    let inner = &trimmed[1..trimmed.len() - 1];
    !inner.trim().is_empty() && !inner.contains('"')
}

fn is_html_content_type(ct: Option<&str>) -> bool {
    let Some(raw) = ct else {
        return false;
    };
    let base = raw
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    base == "text/html" || base == "application/xhtml+xml"
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredIdentity {
    pub kind: TaskKind,
    pub total: Option<u64>,
    pub content_type: Option<String>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub resumable: bool,
    pub hls_fingerprint: Option<String>,
    pub has_progress: bool,
    pub source_site: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProbedIdentity {
    pub kind: TaskKind,
    pub total: Option<u64>,
    pub content_type: Option<String>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub resumable: bool,
    pub hls_fingerprint: Option<String>,
    pub is_login_page: bool,
}

impl ProbedIdentity {
    pub fn from_probe(info: &ProbeInfo, hls_fingerprint: Option<String>) -> Self {
        Self {
            kind: info.kind,
            total: info.total,
            content_type: info.content_type.clone(),
            etag: info.etag.clone(),
            last_modified: info.last_modified.clone(),
            resumable: info.resumable,
            hls_fingerprint,
            is_login_page: is_html_content_type(info.content_type.as_deref()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EvidenceKind {
    StrongEtag,
    LastModifiedAndLength,
    HlsFingerprint,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VersionMismatchReason {
    KindChanged,
    TotalChanged,
    EtagChanged,
    LastModifiedChanged,
    LoginPage,
    RangeLost,
    HlsPlaylistChanged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnknownReason {
    MissingBaseline,
    MissingStrongValidator,
    WeakValidatorOnly,
    MissingHlsFingerprint,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckVerdict {
    SameVersion { evidence: Vec<EvidenceKind> },
    DifferentVersion { reason: VersionMismatchReason },
    Unknown { reason: UnknownReason },
}

/// Seam between Task 05 (recovery) and Task 04 (SourceIdentity).
///
/// Assumed Task 04 contract: compares the stored task baseline identity with
/// a freshly probed candidate identity and returns `SameVersion` only on
/// strong evidence; weak ETags, matching names, matching sizes alone, or
/// query-stripped URLs never yield `SameVersion`.
pub trait SourceCheck: Send + Sync {
    fn compare(&self, stored: &StoredIdentity, probed: &ProbedIdentity) -> CheckVerdict;
}

/// Relink source check backed by task 04's comparator
/// (`identity::compare_content_for_relink`). Login pages and lost Range support
/// are rejected here first, the version decision itself is 04's.
pub struct IdentitySourceCheck;

impl IdentitySourceCheck {
    fn identity(
        kind: TaskKind,
        total: Option<u64>,
        etag: Option<&String>,
        last_modified: Option<&String>,
        hls: Option<&String>,
    ) -> crate::identity::SourceIdentity {
        use crate::identity::{Digest, SourceIdentity};
        let empty = Digest::from_bytes(b"");
        SourceIdentity {
            kind,
            safe_url: String::new(),
            final_url_digest: empty,
            base_url_digest: empty,
            account_digest: None,
            post_digest: None,
            file_name_lower: None,
            total,
            etag: etag.cloned().filter(|e| !e.trim().is_empty()),
            last_modified: last_modified.cloned().filter(|e| !e.trim().is_empty()),
            variant: None,
            track: None,
            sound: None,
            playlist_digest: hls
                .filter(|h| !h.is_empty())
                .map(|h| Digest::from_bytes(h.as_bytes())),
        }
    }
}

impl SourceCheck for IdentitySourceCheck {
    fn compare(&self, stored: &StoredIdentity, probed: &ProbedIdentity) -> CheckVerdict {
        use crate::identity::{
            IdentityEvidence, UncertaintyReason as U, VersionMatch, compare_content_for_relink,
        };
        if probed.is_login_page && !is_html_content_type(stored.content_type.as_deref()) {
            return CheckVerdict::DifferentVersion {
                reason: VersionMismatchReason::LoginPage,
            };
        }
        if stored.kind == probed.kind
            && stored.kind != TaskKind::Hls
            && stored.resumable
            && !probed.resumable
        {
            return CheckVerdict::DifferentVersion {
                reason: VersionMismatchReason::RangeLost,
            };
        }
        let a = Self::identity(
            stored.kind,
            stored.total,
            stored.etag.as_ref(),
            stored.last_modified.as_ref(),
            stored.hls_fingerprint.as_ref(),
        );
        let b = Self::identity(
            probed.kind,
            probed.total,
            probed.etag.as_ref(),
            probed.last_modified.as_ref(),
            probed.hls_fingerprint.as_ref(),
        );
        let cmp = compare_content_for_relink(&a, &b);
        match cmp.verdict {
            VersionMatch::SameVersion => CheckVerdict::SameVersion {
                evidence: vec![match cmp.evidence {
                    IdentityEvidence::PlaylistDigest => EvidenceKind::HlsFingerprint,
                    IdentityEvidence::LastModifiedAndSize => EvidenceKind::LastModifiedAndLength,
                    _ => EvidenceKind::StrongEtag,
                }],
            },
            VersionMatch::DifferentVersion => CheckVerdict::DifferentVersion {
                reason: match cmp.reason {
                    Some(U::DifferentKind) => VersionMismatchReason::KindChanged,
                    Some(U::SizeMismatch) => VersionMismatchReason::TotalChanged,
                    Some(U::LastModifiedMismatch) => VersionMismatchReason::LastModifiedChanged,
                    Some(U::PlaylistMismatch | U::DifferentVariant | U::DifferentTrack) => {
                        VersionMismatchReason::HlsPlaylistChanged
                    }
                    _ => VersionMismatchReason::EtagChanged,
                },
            },
            VersionMatch::Unknown => CheckVerdict::Unknown {
                reason: match cmp.reason {
                    Some(U::WeakEtag) => UnknownReason::WeakValidatorOnly,
                    Some(U::MissingPlaylistIdentity) => UnknownReason::MissingHlsFingerprint,
                    _ => UnknownReason::MissingStrongValidator,
                },
            },
        }
    }
}

/// Default conservative implementation used until Task 04's real comparator is wired in.
pub struct ConservativeSourceCheck;

impl SourceCheck for ConservativeSourceCheck {
    fn compare(&self, stored: &StoredIdentity, probed: &ProbedIdentity) -> CheckVerdict {
        if probed.is_login_page && !is_html_content_type(stored.content_type.as_deref()) {
            return CheckVerdict::DifferentVersion {
                reason: VersionMismatchReason::LoginPage,
            };
        }
        if stored.kind != probed.kind {
            return CheckVerdict::DifferentVersion {
                reason: VersionMismatchReason::KindChanged,
            };
        }
        if stored.kind == TaskKind::Hls {
            return match (
                stored.hls_fingerprint.as_deref(),
                probed.hls_fingerprint.as_deref(),
            ) {
                (Some(a), Some(b)) if a == b && !a.is_empty() => CheckVerdict::SameVersion {
                    evidence: vec![EvidenceKind::HlsFingerprint],
                },
                (Some(_), Some(_)) => CheckVerdict::DifferentVersion {
                    reason: VersionMismatchReason::HlsPlaylistChanged,
                },
                _ => CheckVerdict::Unknown {
                    reason: UnknownReason::MissingHlsFingerprint,
                },
            };
        }
        if stored.resumable && !probed.resumable {
            return CheckVerdict::DifferentVersion {
                reason: VersionMismatchReason::RangeLost,
            };
        }
        if stored.total != probed.total {
            return CheckVerdict::DifferentVersion {
                reason: VersionMismatchReason::TotalChanged,
            };
        }
        let stored_etag_present = stored.etag.as_deref().is_some_and(|e| !e.trim().is_empty());
        let probed_etag_present = probed.etag.as_deref().is_some_and(|e| !e.trim().is_empty());
        if stored_etag_present || probed_etag_present {
            let stored_strong = is_strong_etag(stored.etag.as_deref());
            let probed_strong = is_strong_etag(probed.etag.as_deref());
            if stored_strong && probed_strong {
                if stored.etag.as_deref().map(str::trim) == probed.etag.as_deref().map(str::trim) {
                    return CheckVerdict::SameVersion {
                        evidence: vec![EvidenceKind::StrongEtag],
                    };
                }
                return CheckVerdict::DifferentVersion {
                    reason: VersionMismatchReason::EtagChanged,
                };
            }
            if !stored_strong && stored_etag_present || !probed_strong && probed_etag_present {
                return CheckVerdict::Unknown {
                    reason: UnknownReason::WeakValidatorOnly,
                };
            }
            return CheckVerdict::Unknown {
                reason: UnknownReason::MissingStrongValidator,
            };
        }
        if let (Some(a), Some(b)) = (
            stored
                .last_modified
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
            probed
                .last_modified
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        ) {
            if a != b {
                return CheckVerdict::DifferentVersion {
                    reason: VersionMismatchReason::LastModifiedChanged,
                };
            }
            if stored.total.is_some() {
                return CheckVerdict::SameVersion {
                    evidence: vec![EvidenceKind::LastModifiedAndLength],
                };
            }
        }
        if stored.last_modified.is_some() != probed.last_modified.is_some() {
            return CheckVerdict::Unknown {
                reason: UnknownReason::MissingStrongValidator,
            };
        }
        CheckVerdict::Unknown {
            reason: UnknownReason::MissingStrongValidator,
        }
    }
}

// ---------------------------------------------------------------------------
// In-memory safe relink sessions
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct SessionConfig {
    pub task_id: TaskId,
    pub task_rev: u64,
    pub task_state: TaskState,
    pub source_site: Option<String>,
    pub page_url: Option<String>,
    pub download_url: String,
    pub tab_id: Option<i64>,
    pub saved_bytes: u64,
    pub original_file_name: String,
    pub now_ms: u64,
    pub ttl_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionStatus {
    Waiting,
    Completed,
    Canceled,
    Expired,
    TaskRemoved,
    RevisionChanged,
    RestartLost,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelinkSession {
    pub session_ref: String,
    pub task_id: TaskId,
    pub task_rev: u64,
    pub source_site: Option<String>,
    pub safe_page_url: Option<String>,
    pub tab_id: Option<i64>,
    pub saved_bytes: u64,
    pub original_file_name: String,
    pub deadline_ms: u64,
    pub status: SessionStatus,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub session_ref: Option<String>,
    pub source_site: Option<String>,
    pub tab_id: Option<i64>,
    pub now_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CandidateMatch {
    Matched {
        session_ref: String,
        attempt_id: u64,
    },
    Unmatched {
        reason: &'static str,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RelinkOutcome {
    ContinuedFromSaved { saved_bytes: u64 },
    MustRedownload { reason: String },
    NotReplacedKeptProgress { reason: String, can_retry: bool },
}

pub const MAX_SESSIONS: usize = 64;
const TERMINAL_GRACE_MS: u64 = 60_000;

struct SessionEntry {
    session: RelinkSession,
    active_attempt: Option<u64>,
    started_ms: u64,
    last_seen_ms: u64,
    ended_ms: Option<u64>,
}

fn is_expired(now_ms: u64, entry: &SessionEntry) -> bool {
    let eff_now = now_ms.max(entry.last_seen_ms);
    now_ms < entry.started_ms || eff_now >= entry.session.deadline_ms
}

pub(crate) fn mint_session_ref() -> String {
    let seq = NEXT_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    let mut h1 = RandomState::new().build_hasher();
    h1.write_u64(seq);
    h1.write_u64(nanos);
    let mut h2 = RandomState::new().build_hasher();
    h2.write_u64(seq.wrapping_mul(0x9e37_79b9_7f4a_7c15));
    h2.write_u64(nanos.rotate_left(17));
    format!("sref_{:016x}{:016x}", h1.finish(), h2.finish())
}

fn can_start_relink(state: &TaskState) -> bool {
    matches!(state, TaskState::Paused | TaskState::Failed { .. })
}

#[derive(Default)]
pub struct RelinkStore {
    sessions: HashMap<String, SessionEntry>,
}

impl RelinkStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.sessions.len()
    }

    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty()
    }

    fn prune(&mut self, now_ms: u64) {
        for entry in self.sessions.values_mut() {
            if entry.session.status == SessionStatus::Waiting && is_expired(now_ms, entry) {
                entry.session.status = SessionStatus::Expired;
                entry.active_attempt = None;
                entry.ended_ms = Some(now_ms.max(entry.last_seen_ms));
            }
        }
        self.sessions.retain(|_, entry| {
            if entry.session.status == SessionStatus::Waiting {
                return true;
            }
            let ended = entry.ended_ms.unwrap_or(entry.last_seen_ms);
            now_ms.saturating_sub(ended) < TERMINAL_GRACE_MS
        });
        while self.sessions.len() >= MAX_SESSIONS {
            let victim = self
                .sessions
                .iter()
                .filter(|(_, e)| e.session.status != SessionStatus::Waiting)
                .min_by_key(|(_, e)| (e.ended_ms.unwrap_or(0), e.started_ms))
                .map(|(k, _)| k.clone());
            let Some(key) = victim else {
                break;
            };
            self.sessions.remove(&key);
        }
    }

    pub fn start(&mut self, cfg: SessionConfig) -> sluice_core::Result<RelinkSession> {
        if !can_start_relink(&cfg.task_state) {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "无法建立换链会话：只有暂停或失败的任务可以获取新链接",
            ));
        }
        if cfg.ttl_ms == 0 {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "无法建立换链会话：有效期无效",
            ));
        }
        // Supersede any existing waiting session for the same task so stale
        // candidates from an earlier session can never race or commit.
        for entry in self.sessions.values_mut() {
            if entry.session.task_id == cfg.task_id
                && entry.session.status == SessionStatus::Waiting
            {
                entry.session.status = SessionStatus::Canceled;
                entry.active_attempt = None;
                entry.ended_ms = Some(cfg.now_ms.max(entry.last_seen_ms));
            }
        }
        self.prune(cfg.now_ms);
        if self.sessions.len() >= MAX_SESSIONS {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "无法建立换链会话：等待中的会话已满，请先取消后再试",
            ));
        }
        let session_ref = mint_session_ref();
        let source_site = cfg.source_site.as_deref().and_then(sanitize_origin);
        let safe_page_url = safe_return_page_url(cfg.page_url.as_deref(), &cfg.download_url);
        let session = RelinkSession {
            session_ref: session_ref.clone(),
            task_id: cfg.task_id,
            task_rev: cfg.task_rev,
            source_site,
            safe_page_url,
            tab_id: cfg.tab_id,
            saved_bytes: cfg.saved_bytes,
            original_file_name: sanitize_text(&cfg.original_file_name),
            deadline_ms: cfg.now_ms.saturating_add(cfg.ttl_ms),
            status: SessionStatus::Waiting,
        };
        self.sessions.insert(
            session_ref,
            SessionEntry {
                session: session.clone(),
                active_attempt: None,
                started_ms: cfg.now_ms,
                last_seen_ms: cfg.now_ms,
                ended_ms: None,
            },
        );
        Ok(session)
    }

    pub fn get(&self, session_ref: &str) -> Option<&RelinkSession> {
        self.sessions.get(session_ref).map(|e| &e.session)
    }

    pub fn cancel(&mut self, session_ref: &str) -> bool {
        let Some(entry) = self.sessions.get_mut(session_ref) else {
            return false;
        };
        if entry.session.status != SessionStatus::Waiting {
            return false;
        }
        entry.session.status = SessionStatus::Canceled;
        entry.active_attempt = None;
        entry.ended_ms = Some(entry.last_seen_ms);
        true
    }

    pub fn on_task_removed(&mut self, task_id: TaskId) {
        for entry in self.sessions.values_mut() {
            if entry.session.task_id == task_id && entry.session.status == SessionStatus::Waiting {
                entry.session.status = SessionStatus::TaskRemoved;
                entry.active_attempt = None;
                entry.ended_ms = Some(entry.last_seen_ms);
            }
        }
    }

    pub fn on_revision_changed(&mut self, task_id: TaskId, new_rev: u64) {
        for entry in self.sessions.values_mut() {
            if entry.session.task_id == task_id
                && entry.session.status == SessionStatus::Waiting
                && entry.session.task_rev != new_rev
            {
                entry.session.status = SessionStatus::RevisionChanged;
                entry.active_attempt = None;
                entry.ended_ms = Some(entry.last_seen_ms);
            }
        }
    }

    /// Worker restart cannot recover reliable bindings in memory-only mode.
    pub fn on_restart(&mut self) {
        for entry in self.sessions.values_mut() {
            if entry.session.status == SessionStatus::Waiting {
                entry.session.status = SessionStatus::RestartLost;
                entry.active_attempt = None;
                entry.ended_ms = Some(entry.last_seen_ms);
            }
        }
    }

    /// Strictly matches a user-triggered candidate against an authorized waiting session.
    /// Unmatched candidates flow normally as independent downloads.
    pub fn match_candidate(&mut self, cand: &Candidate) -> CandidateMatch {
        let Some(sref) = cand.session_ref.as_deref() else {
            return CandidateMatch::Unmatched {
                reason: "missing_session_ref",
            };
        };
        let Some(entry) = self.sessions.get_mut(sref) else {
            return CandidateMatch::Unmatched {
                reason: "unknown_session",
            };
        };
        if entry.session.status != SessionStatus::Waiting {
            return CandidateMatch::Unmatched {
                reason: "session_not_waiting",
            };
        }
        if is_expired(cand.now_ms, entry) {
            entry.session.status = SessionStatus::Expired;
            entry.active_attempt = None;
            entry.ended_ms = Some(cand.now_ms.max(entry.last_seen_ms));
            return CandidateMatch::Unmatched {
                reason: "session_expired",
            };
        }
        entry.last_seen_ms = entry.last_seen_ms.max(cand.now_ms);
        if entry.active_attempt.is_some() {
            return CandidateMatch::Unmatched {
                reason: "attempt_in_flight",
            };
        }
        if let Some(expected_site) = entry.session.source_site.as_deref() {
            let cand_site = cand.source_site.as_deref().and_then(sanitize_origin);
            if cand_site.as_deref() != Some(expected_site) {
                return CandidateMatch::Unmatched {
                    reason: "origin_mismatch",
                };
            }
        }
        if let Some(expected_tab) = entry.session.tab_id
            && cand.tab_id != Some(expected_tab)
        {
            return CandidateMatch::Unmatched {
                reason: "tab_mismatch",
            };
        }
        let attempt_id = NEXT_SEQ.fetch_add(1, Ordering::Relaxed);
        entry.active_attempt = Some(attempt_id);
        CandidateMatch::Matched {
            session_ref: sref.to_string(),
            attempt_id,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn finish_probe(
        &mut self,
        session_ref: &str,
        attempt_id: u64,
        stored: &StoredIdentity,
        probed: sluice_core::Result<ProbedIdentity>,
        checker: &dyn SourceCheck,
        task_exists: bool,
        current_rev: u64,
        now_ms: u64,
    ) -> RelinkOutcome {
        let Some(entry) = self.sessions.get_mut(session_ref) else {
            return RelinkOutcome::NotReplacedKeptProgress {
                reason: "会话不存在".into(),
                can_retry: false,
            };
        };
        if entry.session.status != SessionStatus::Waiting {
            return RelinkOutcome::NotReplacedKeptProgress {
                reason: "会话已结束".into(),
                can_retry: false,
            };
        }
        if entry.active_attempt != Some(attempt_id) {
            return RelinkOutcome::NotReplacedKeptProgress {
                reason: "旧候选已被忽略".into(),
                can_retry: false,
            };
        }
        if is_expired(now_ms, entry) {
            entry.session.status = SessionStatus::Expired;
            entry.active_attempt = None;
            entry.ended_ms = Some(now_ms.max(entry.last_seen_ms));
            return RelinkOutcome::NotReplacedKeptProgress {
                reason: "等待已超时".into(),
                can_retry: false,
            };
        }
        entry.last_seen_ms = entry.last_seen_ms.max(now_ms);
        if !task_exists {
            entry.session.status = SessionStatus::TaskRemoved;
            entry.active_attempt = None;
            entry.ended_ms = Some(entry.last_seen_ms);
            return RelinkOutcome::NotReplacedKeptProgress {
                reason: "原任务已移除".into(),
                can_retry: false,
            };
        }
        if current_rev != entry.session.task_rev {
            entry.session.status = SessionStatus::RevisionChanged;
            entry.active_attempt = None;
            entry.ended_ms = Some(entry.last_seen_ms);
            return RelinkOutcome::NotReplacedKeptProgress {
                reason: "原任务状态已变更".into(),
                can_retry: false,
            };
        }
        entry.active_attempt = None;

        let probed = match probed {
            Ok(p) => p,
            Err(err) => {
                let plan = classify_error(&err);
                return RelinkOutcome::NotReplacedKeptProgress {
                    reason: plan.explanation_zh,
                    can_retry: true,
                };
            }
        };

        match checker.compare(stored, &probed) {
            CheckVerdict::SameVersion { .. } => {
                entry.session.status = SessionStatus::Completed;
                entry.ended_ms = Some(entry.last_seen_ms);
                RelinkOutcome::ContinuedFromSaved {
                    saved_bytes: entry.session.saved_bytes,
                }
            }
            CheckVerdict::DifferentVersion { reason } => {
                let msg = match reason {
                    VersionMismatchReason::KindChanged => "文件类型已变化，需要重新下载",
                    VersionMismatchReason::TotalChanged => "文件大小已变化，需要重新下载",
                    VersionMismatchReason::EtagChanged => "服务器文件版本已变化，需要重新下载",
                    VersionMismatchReason::LastModifiedChanged => {
                        "服务器修改时间已变化，需要重新下载"
                    }
                    VersionMismatchReason::LoginPage => {
                        "新链接返回了登录页，请先登录再试或重新下载"
                    }
                    VersionMismatchReason::RangeLost => "服务器不支持断点续传，需要重新下载",
                    VersionMismatchReason::HlsPlaylistChanged => {
                        "播放列表序列或分片已变化，需要重新下载"
                    }
                };
                RelinkOutcome::MustRedownload { reason: msg.into() }
            }
            CheckVerdict::Unknown { reason } => {
                if !stored.has_progress {
                    entry.session.status = SessionStatus::Completed;
                    entry.ended_ms = Some(entry.last_seen_ms);
                    RelinkOutcome::ContinuedFromSaved { saved_bytes: 0 }
                } else {
                    let msg = match reason {
                        UnknownReason::MissingBaseline => {
                            "缺少原文件校验信息，未更换，已保留原进度"
                        }
                        UnknownReason::MissingStrongValidator => {
                            "新链接缺少可靠校验信息，未更换，已保留原进度"
                        }
                        UnknownReason::WeakValidatorOnly => {
                            "服务器仅提供弱 ETag，未更换，已保留原进度"
                        }
                        UnknownReason::MissingHlsFingerprint => {
                            "缺少播放列表校验信息，未更换，已保留原进度"
                        }
                    };
                    RelinkOutcome::NotReplacedKeptProgress {
                        reason: msg.into(),
                        can_retry: true,
                    }
                }
            }
        }
    }
}

/// Restart bookkeeping contains no request, origin, session token or file name.
pub(crate) trait SessionPersist: Send {
    fn save(&mut self, id: TaskId, deadline_ms: u64) -> sluice_core::Result<()>;
    fn load(&self) -> sluice_core::Result<Vec<TaskId>>;
    fn remove(&mut self, id: TaskId) -> sluice_core::Result<()>;
}

impl SessionPersist for HashMap<TaskId, u64> {
    fn save(&mut self, id: TaskId, deadline_ms: u64) -> sluice_core::Result<()> {
        self.insert(id, deadline_ms);
        Ok(())
    }

    fn load(&self) -> sluice_core::Result<Vec<TaskId>> {
        Ok(self.keys().copied().collect())
    }

    fn remove(&mut self, id: TaskId) -> sluice_core::Result<()> {
        self.remove(&id);
        Ok(())
    }
}

/// Actor-owned authorization. Probe results retain the attempt they started
/// with, even if the user cancels or starts another waiting session.
pub(crate) struct RelinkHooks {
    sessions: RelinkStore,
    pending: HashMap<TaskId, (String, u64)>,
    pub(crate) persist: Box<dyn SessionPersist>,
    clock: (tokio::time::Instant, u64),
}

impl Default for RelinkHooks {
    fn default() -> Self {
        Self {
            sessions: RelinkStore::new(),
            pending: HashMap::new(),
            persist: Box::<HashMap<TaskId, u64>>::default(),
            clock: (tokio::time::Instant::now(), unix_ms()),
        }
    }
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_millis() as u64)
}

impl RelinkHooks {
    fn now_ms(&self) -> u64 {
        unix_ms().max(
            self.clock
                .1
                .saturating_add(self.clock.0.elapsed().as_millis() as u64),
        )
    }

    fn waiting(&self, id: TaskId) -> Option<&RelinkSession> {
        self.sessions
            .sessions
            .values()
            .map(|entry| &entry.session)
            .find(|session| session.task_id == id && session.status == SessionStatus::Waiting)
    }

    fn start(&mut self, task: &Task) -> sluice_core::Result<RelinkSession> {
        let page_url = task.record.request.page_url();
        let session = self.sessions.start(SessionConfig {
            task_id: task.id,
            task_rev: task.rev,
            task_state: task.state().clone(),
            source_site: page_url.and_then(sanitize_origin),
            page_url: page_url.map(str::to_owned),
            download_url: task.record.request.url.clone(),
            tab_id: None,
            saved_bytes: task.record.view.done,
            original_file_name: task.record.view.file_name.clone(),
            now_ms: self.now_ms(),
            ttl_ms: AWAIT_LINK.as_millis() as u64,
        })?;
        if let Err(error) = self.persist.save(task.id, session.deadline_ms) {
            self.sessions.cancel(&session.session_ref);
            return Err(error);
        }
        Ok(session)
    }

    fn cancel(&mut self, id: TaskId) -> sluice_core::Result<()> {
        if let Some(session) = self.waiting(id) {
            self.sessions.cancel(&session.session_ref.clone());
        }
        self.persist.remove(id)
    }

    pub(crate) fn on_task_removed(&mut self, id: TaskId) {
        self.sessions.on_task_removed(id);
        self.pending.remove(&id);
        let _ = self.persist.remove(id);
    }

    pub(crate) fn on_revision_changed(&mut self, id: TaskId, rev: u64) {
        if self
            .waiting(id)
            .is_some_and(|session| session.task_rev != rev)
        {
            self.sessions.on_revision_changed(id, rev);
            let _ = self.persist.remove(id);
        }
    }

    pub(crate) fn on_restart(&mut self) -> sluice_core::Result<()> {
        self.sessions.on_restart();
        self.pending.clear();
        for id in self.persist.load()? {
            self.persist.remove(id)?;
        }
        Ok(())
    }

    pub(crate) fn expire(&mut self) {
        let now = self.now_ms();
        for entry in self.sessions.sessions.values_mut() {
            if entry.session.status == SessionStatus::Waiting && is_expired(now, entry) {
                entry.session.status = SessionStatus::Expired;
                entry.active_attempt = None;
                entry.ended_ms = Some(now.max(entry.last_seen_ms));
                let _ = self.persist.remove(entry.session.task_id);
            }
        }
    }

    fn begin_manual(&mut self, task: &Task) -> sluice_core::Result<()> {
        self.expire();
        self.on_revision_changed(task.id, task.rev);
        let session = match self.waiting(task.id) {
            Some(session) => session.clone(),
            None => self.start(task)?,
        };
        // A trusted desktop command explicitly names the task. Browser Capture
        // has no comparable proof of intent and never enters this path.
        let candidate = Candidate {
            session_ref: Some(session.session_ref),
            source_site: session.source_site,
            tab_id: None,
            now_ms: self.now_ms(),
        };
        self.begin_candidate(task.id, &candidate)
    }

    fn begin_bound(&mut self, task: &Task, reference: &str) -> Result<()> {
        self.expire();
        self.on_revision_changed(task.id, task.rev);
        let session = self.waiting(task.id).ok_or_else(relink_outdated)?;
        let candidate = Candidate {
            session_ref: Some(reference.to_owned()),
            source_site: session.source_site.clone(),
            tab_id: None,
            now_ms: self.now_ms(),
        };
        self.begin_candidate(task.id, &candidate)
    }

    fn begin_candidate(&mut self, task_id: TaskId, candidate: &Candidate) -> Result<()> {
        let CandidateMatch::Matched {
            session_ref,
            attempt_id,
        } = self.sessions.match_candidate(candidate)
        else {
            return Err(relink_outdated());
        };
        self.pending.insert(task_id, (session_ref, attempt_id));
        Ok(())
    }

    fn finish(
        &mut self,
        task: &Task,
        stored: &StoredIdentity,
        probed: sluice_core::Result<ProbedIdentity>,
        hls_verified: bool,
    ) -> sluice_core::Result<()> {
        let Some((session_ref, attempt_id)) = self.pending.remove(&task.id) else {
            return Err(relink_outdated());
        };
        self.expire();
        let probe_error = probed.as_ref().err().map(|error| error.kind);
        let outcome = self.sessions.finish_probe(
            &session_ref,
            attempt_id,
            stored,
            probed,
            &RelinkSourceCheck { hls_verified },
            task.removing.is_none(),
            task.rev,
            self.now_ms(),
        );
        match outcome {
            RelinkOutcome::ContinuedFromSaved { .. } => self.persist.remove(task.id),
            RelinkOutcome::MustRedownload { reason } => Err(Error::new(
                ErrorKind::RemoteChanged,
                format!("无法更换链接：{reason}"),
            )),
            RelinkOutcome::NotReplacedKeptProgress { reason, can_retry } => {
                let kind = if can_retry {
                    probe_error.unwrap_or(ErrorKind::RemoteChanged)
                } else {
                    ErrorKind::InvalidInput
                };
                Err(Error::new(kind, format!("无法更换链接：{reason}")))
            }
        }
    }
}

fn relink_outdated() -> Error {
    Error::new(ErrorKind::InvalidInput, "无法更换链接：换链会话已失效")
}

impl Actor {
    pub(crate) fn handle_await_link(&mut self, id: TaskId, on: bool) -> Result<Reply> {
        if !on {
            self.relinks.cancel(id)?;
            return Ok(Reply::Ok);
        }
        let task = self.tasks.get(&id).ok_or_else(|| not_found(id))?;
        if task.removing.is_some() || self.shutting_down {
            return Err(relink_outdated());
        }
        let session = self.relinks.start(task)?;
        Ok(Reply::AwaitingLink {
            page: session.safe_page_url,
            session: Some(session.session_ref),
        })
    }

    pub(crate) fn start_bound_relink(
        &mut self,
        cap: Capture,
        reply: oneshot::Sender<Result<Reply>>,
    ) {
        let Some(reference) = cap.relink.as_deref() else {
            let _ = reply.send(Ok(Reply::Declined));
            return;
        };
        self.relinks.expire();
        let target = self.relinks.sessions.get(reference).filter(|session| {
            session.status == SessionStatus::Waiting
                && self.tasks.get(&session.task_id).is_some_and(|task| {
                    task.run_slot.is_none()
                        && !task.relink_pending
                        && task.rev == session.task_rev
                        && task.removing.is_none()
                        && same_resource(&task.record.request.url, &cap.request.url)
                        && relink::can_relink(task.state())
                })
                && site_matches_session(cap.site.as_deref(), session)
                && !matches!(
                    capture::decide_request(&cap, &self.settings).0,
                    capture::Decision::Decline
                )
        });
        if let Some(session) = target {
            self.start_relink(session.task_id, cap.request, Some(reference), reply);
        } else {
            let _ = reply.send(Ok(Reply::Declined));
        }
    }

    pub(crate) fn start_relink(
        &mut self,
        id: TaskId,
        request: RequestSpec,
        binding: Option<&str>,
        reply: oneshot::Sender<Result<Reply>>,
    ) {
        let mut request = self.with_user_agent(request);
        let prep = (|| {
            capture::checked_url(&request)?;
            let task = self.tasks.get_mut(&id).ok_or_else(|| not_found(id))?;
            // One new link cannot stand for two, and progress is kept for each.
            if task.record.request.sound_link().is_some() || request.sound_link().is_some() {
                return Err(Error::new(
                    ErrorKind::InvalidInput,
                    "无法更换链接：这个任务的视频和音频是两个链接，请重新添加",
                ));
            }
            request.sound = task.record.request.sound.clone();
            if !relink::can_relink(task.state()) {
                return Err(relink::refused());
            }
            if task.removing.is_some() || self.shutting_down {
                return Err(relink_outdated());
            }
            if task.run_slot.is_some() || task.relink_pending {
                return Err(Error::new(
                    ErrorKind::InvalidInput,
                    "无法更换链接：请等待之前的下载或链接检查停止",
                ));
            }
            match binding {
                Some(reference) => self.relinks.begin_bound(task, reference)?,
                None => self.relinks.begin_manual(task)?,
            }
            task.relink_pending = true;
            let old_probe = task.record.probe.clone();
            let kind = old_probe
                .as_ref()
                .map_or(task.record.view.kind, |probe| probe.kind);
            let checkpoint = runner::lock(&task.checkpoint).clone();
            let hls = (kind == TaskKind::Hls
                && (old_probe.is_some() || checkpoint.is_some() || task.record.view.done > 0))
                .then(|| runner::HlsRelink {
                    variant: task.record.variant.clone(),
                    checkpoint,
                });
            Ok((old_probe, kind, hls))
        })();
        match prep {
            Ok((old_probe, kind, hls)) => runner::spawn_relink_probe(
                self.tx.clone(),
                self.engines.clone(),
                kind,
                id,
                request,
                old_probe,
                hls,
                reply,
            ),
            Err(error) => {
                let _ = reply.send(Err(error));
            }
        }
    }

    pub(crate) fn on_relink_done(
        &mut self,
        id: TaskId,
        request: RequestSpec,
        old_probe: Option<ProbeInfo>,
        result: Result<runner::RelinkProbe>,
        reply: oneshot::Sender<Result<Reply>>,
    ) {
        let outcome = self.apply_checked_relink(id, request, old_probe.as_ref(), result);
        let accepted = outcome.is_ok();
        let _ = reply.send(outcome);
        if accepted {
            self.dispatch();
        }
    }

    fn apply_checked_relink(
        &mut self,
        id: TaskId,
        request: RequestSpec,
        old_probe: Option<&ProbeInfo>,
        result: Result<runner::RelinkProbe>,
    ) -> Result<Reply> {
        let task = self.tasks.get_mut(&id).ok_or_else(|| not_found(id))?;
        task.relink_pending = false;
        // A stopped HLS run may have written pieces before its first checkpoint.
        let may_have_hls_pieces = old_probe.is_some_and(|probe| probe.kind == TaskKind::Hls);
        let has_progress = may_have_hls_pieces
            || task.record.view.done > 0
            || task.record.checkpoint.is_some()
            || runner::lock(&task.checkpoint).is_some();
        let stored = StoredIdentity {
            kind: old_probe.map_or(task.record.view.kind, |probe| probe.kind),
            total: old_probe.and_then(|probe| probe.total),
            content_type: old_probe.and_then(|probe| probe.content_type.clone()),
            etag: old_probe.and_then(|probe| probe.etag.clone()),
            last_modified: old_probe.and_then(|probe| probe.last_modified.clone()),
            resumable: old_probe.is_some_and(|probe| probe.resumable),
            hls_fingerprint: None,
            has_progress,
            source_site: None,
        };
        let hls_verified = result
            .as_ref()
            .is_ok_and(|(probe, checkpoint)| probe.kind == TaskKind::Hls && checkpoint.is_some());
        let probed = result
            .as_ref()
            .map_err(Clone::clone)
            .and_then(|(probe, _)| {
                if !relink::relink_allowed(old_probe, probe, has_progress)
                    || (has_progress
                        && !hls_verified
                        && !can_reuse_checkpoint(task, &request, probe))
                {
                    return Err(Error::new(
                        ErrorKind::RemoteChanged,
                        "无法更换链接：无法确认原文件版本，已保留原进度",
                    ));
                }
                Ok(ProbedIdentity::from_probe(probe, None))
            });
        self.relinks.finish(task, &stored, probed, hls_verified)?;
        let (probe, checkpoint) = result?;

        // Stage the request and probe durably before queuing. A failed write
        // leaves the previous request and checkpoint available for a retry.
        let old_record = task.record.clone();
        task.record.request = request;
        task.record.probe = Some(probe.clone());
        let view = &mut task.record.view;
        view.url = task.record.request.safe_url();
        if task.auto_kind {
            view.kind = probe.kind;
        }
        view.total = probe.total;
        view.resumable = probe.resumable;
        view.variants = probe.variants;
        view.bytes_per_sec = 0;
        view.eta_secs = None;
        if view.connections == 0 {
            view.connections = self.settings.connections.clamp(1, 32);
        }
        let durable = self.persist_task_with_checkpoint(&self.tasks[&id], checkpoint.clone());
        if let Some(task) = self.tasks.get_mut(&id) {
            if durable.is_err() {
                task.record = old_record;
            } else {
                task.cached_probe = None;
                if let Some(checkpoint) = checkpoint {
                    *runner::lock(&task.checkpoint) = Some(checkpoint);
                }
            }
        }
        durable?;
        self.apply_transition(id, Transition::Relink)?;
        self.persist(id);
        self.reply_task(id)
    }
}

struct RelinkSourceCheck {
    hls_verified: bool,
}

impl SourceCheck for RelinkSourceCheck {
    fn compare(&self, stored: &StoredIdentity, probed: &ProbedIdentity) -> CheckVerdict {
        if self.hls_verified && stored.kind == TaskKind::Hls && probed.kind == TaskKind::Hls {
            return CheckVerdict::SameVersion {
                evidence: vec![EvidenceKind::HlsFingerprint],
            };
        }
        IdentitySourceCheck.compare(stored, probed)
    }
}

fn site_matches_session(host: Option<&str>, session: &RelinkSession) -> bool {
    use crate::site_policy::normalize_host;

    let expected = session
        .source_site
        .as_deref()
        .and_then(|origin| Url::parse(origin).ok())
        .and_then(|origin| origin.host_str().and_then(normalize_host));
    expected.is_some() && expected == host.and_then(normalize_host)
}

fn can_reuse_checkpoint(task: &Task, request: &RequestSpec, probe: &ProbeInfo) -> bool {
    // HLS requires a separate selected-playlist preflight.
    if probe.kind == TaskKind::Hls || !probe.resumable {
        return false;
    }
    // ETags and Last-Modified are validators for a particular resource. An
    // equal validator on an unrelated path or host is not version evidence.
    same_resource(&task.record.request.url, &request.url)
}

fn same_resource(old: &str, new: &str) -> bool {
    let resource = |raw: &str| {
        let mut url = Url::parse(raw.trim()).ok()?;
        url.set_query(None);
        url.set_fragment(None);
        Some(url)
    };
    let old = resource(old);
    old.is_some() && old == resource(new)
}

#[cfg(test)]
mod wiring_tests {
    use super::*;
    use sluice_core::protocol::{Capture, Command};
    use sluice_core::{CaptureMode, Settings};
    use std::sync::{Arc, Mutex};
    use tokio::sync::{broadcast, mpsc};

    fn actor(home: &std::path::Path, persist: Box<dyn SessionPersist>) -> Actor {
        let store = Arc::new(sluice_store::Store::open(home.to_owned()).unwrap());
        let settings = Settings {
            capture: CaptureMode::Ask,
            download_dir: home.join("downloads"),
            ..Settings::default()
        };
        let (tx, _) = mpsc::unbounded_channel();
        let (events, _) = broadcast::channel(4);
        let mut actor =
            Actor::new(store, Box::new(|_| Ok(Vec::new())), settings, tx, events).unwrap();
        actor.relinks.persist = persist;
        actor.load_stored().unwrap();
        actor
    }

    fn send(actor: &mut Actor, command: Command) -> oneshot::Receiver<Result<Reply>> {
        let (reply, result) = oneshot::channel();
        actor.handle_msg(crate::actor::Msg::Command {
            command: Box::new(command),
            reply,
        });
        result
    }

    async fn waiting(actor: &mut Actor) -> (TaskId, String) {
        let mut original = sluice_core::NewTask::new(RequestSpec::new("http://127.0.0.1/file"));
        original.paused = true;
        original
            .request
            .headers
            .push(("Referer".into(), "http://127.0.0.1/page".into()));
        let Reply::Task { task } = send(actor, Command::Add { task: original })
            .await
            .unwrap()
            .unwrap()
        else {
            panic!("expected paused task");
        };
        let id = task.id;
        let reply = send(actor, Command::AwaitLink { id, on: true })
            .await
            .unwrap()
            .unwrap();
        let wire = serde_json::to_value(reply).unwrap();
        let token = wire["session"].as_str().expect("wire session reference");
        (id, token.to_owned())
    }

    fn capture() -> Capture {
        serde_json::from_value(serde_json::json!({
            "request": { "url": "http://127.0.0.1/renewed" },
            "explicit": true
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn browser_relink_requires_a_bound_session_and_matching_host() {
        let home = tempfile::TempDir::new().unwrap();
        let mut actor = actor(home.path(), Box::<HashMap<TaskId, u64>>::default());
        let (id, session) = waiting(&mut actor).await;

        let old_wire = capture();
        let encoded = serde_json::to_value(&old_wire).unwrap();
        assert!(encoded.get("site").is_none() && encoded.get("relink").is_none());
        let Reply::Task { task } = send(&mut actor, Command::Capture { capture: old_wire })
            .await
            .unwrap()
            .unwrap()
        else {
            panic!("expected an independent capture");
        };
        assert_ne!(task.id, id);

        let mut wrong_host = capture();
        wrong_host.site = Some("localhost".into());
        wrong_host.relink = Some(session.clone());
        assert!(matches!(
            send(
                &mut actor,
                Command::Capture {
                    capture: wrong_host
                }
            )
            .await
            .unwrap()
            .unwrap(),
            Reply::Declined,
        ));

        let bound = bound_capture(session);
        let wire = serde_json::to_value(&bound).unwrap();
        assert!(wire.get("site").is_some() && wire.get("relink").is_some());
        let _in_flight = send(
            &mut actor,
            Command::Capture {
                capture: serde_json::from_value(wire).unwrap(),
            },
        );
        assert!(actor.tasks[&id].relink_pending);

        let (reply, outcome) = oneshot::channel();
        actor.handle_msg(crate::actor::Msg::RelinkDone {
            id,
            request: bound.request.clone(),
            old_probe: Box::new(None),
            result: Ok((
                ProbeInfo {
                    kind: TaskKind::Http,
                    file_name: "file".into(),
                    total: Some(1000),
                    resumable: true,
                    content_type: None,
                    etag: None,
                    last_modified: None,
                    variants: Vec::new(),
                },
                None,
            )),
            reply,
        });
        let Reply::Task { task } = outcome.await.unwrap().unwrap() else {
            panic!("expected the original task");
        };
        assert_eq!(task.id, id);
        assert_eq!(task.url, "http://127.0.0.1/file");
        assert!(matches!(
            send(&mut actor, Command::Capture { capture: bound })
                .await
                .unwrap()
                .unwrap(),
            Reply::Declined,
        ));
    }

    #[tokio::test]
    async fn capture_site_context_preserves_legacy_shape_and_applies_automatic_filters() {
        let home = tempfile::TempDir::new().unwrap();
        let mut actor = actor(home.path(), Box::<HashMap<TaskId, u64>>::default());
        let (tx, mut looks) = mpsc::unbounded_channel();
        actor.tx = tx;
        let mut legacy = capture();
        legacy.explicit = false;
        let command = Command::Capture {
            capture: legacy.clone(),
        };
        let reply = send(&mut actor, command);
        let Some(crate::actor::Msg::CaptureLooked { pending, .. }) = looks.recv().await else {
            panic!("the file is looked at first");
        };
        let info = Some(found());
        actor.handle_msg(crate::actor::Msg::CaptureLooked { pending, info });
        assert!(matches!(reply.await.unwrap().unwrap(), Reply::Task { .. }));

        let mut new = legacy;
        new.site = Some("127.0.0.1".into());
        assert!(matches!(
            send(
                &mut actor,
                Command::Capture {
                    capture: new.clone()
                }
            )
            .await
            .unwrap()
            .unwrap(),
            Reply::Declined
        ));
        new.size = Some(4 * 1024 * 1024);
        let command = Command::Capture {
            capture: new.clone(),
        };
        // The same link a moment later belongs to the first task: no second look.
        let mut reply = send(&mut actor, command);
        assert!(matches!(reply.try_recv(), Ok(Ok(Reply::Task { .. }))));
        assert!(looks.try_recv().is_err());
        new.site = Some("127.0.0.1/page".into());
        assert!(matches!(
            send(&mut actor, Command::Capture { capture: new })
                .await
                .unwrap()
                .unwrap(),
            Reply::Declined
        ));
    }

    fn found() -> ProbeInfo {
        ProbeInfo {
            kind: sluice_core::TaskKind::Http,
            file_name: "renewed.bin".into(),
            total: Some(4 * 1024 * 1024),
            resumable: true,
            content_type: None,
            etag: None,
            last_modified: None,
            variants: Vec::new(),
        }
    }

    fn bound_capture(session: String) -> Capture {
        let mut cap = capture();
        cap.request.url = ["http://127.0.0.1/file", "version=fixture"].join("?");
        cap.relink = Some(session);
        cap.site = Some("127.0.0.1".into());
        cap
    }

    #[tokio::test(start_paused = true)]
    async fn expired_binding_is_declined_before_an_actor_tick() {
        let home = tempfile::TempDir::new().unwrap();
        let mut actor = actor(home.path(), Box::<HashMap<TaskId, u64>>::default());
        let (id, token) = waiting(&mut actor).await;
        tokio::time::advance(std::time::Duration::from_secs(601)).await;
        let reply = send(
            &mut actor,
            Command::Capture {
                capture: bound_capture(token),
            },
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(reply, Reply::Declined);
        assert!(!actor.tasks[&id].relink_pending);
    }

    #[tokio::test]
    async fn forged_binding_cannot_claim_either_waiting_task() {
        let home = tempfile::TempDir::new().unwrap();
        let mut actor = actor(home.path(), Box::<HashMap<TaskId, u64>>::default());
        let (first, token) = waiting(&mut actor).await;
        let (other, _) = waiting(&mut actor).await;
        let forged = "sref_unknown".to_owned();
        let reply = send(
            &mut actor,
            Command::Capture {
                capture: bound_capture(forged),
            },
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(reply, Reply::Declined);
        assert!(!actor.tasks[&first].relink_pending);
        assert!(!actor.tasks[&other].relink_pending);

        let _first_reply = send(
            &mut actor,
            Command::Capture {
                capture: bound_capture(token.clone()),
            },
        );
        let second_tab = send(
            &mut actor,
            Command::Capture {
                capture: bound_capture(token),
            },
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(second_tab, Reply::Declined);
        assert!(actor.tasks[&first].relink_pending);
        assert!(!actor.tasks[&other].relink_pending);
        assert_eq!(actor.tasks.len(), 2);
    }

    #[tokio::test]
    async fn removal_and_revision_change_revoke_waiting_bindings() {
        let home = tempfile::TempDir::new().unwrap();
        let mut actor = actor(home.path(), Box::<HashMap<TaskId, u64>>::default());
        let (removed, removed_token) = waiting(&mut actor).await;
        let (revised, revised_token) = waiting(&mut actor).await;
        let _remove = send(
            &mut actor,
            Command::Remove {
                id: removed,
                delete_file: false,
            },
        );
        send(
            &mut actor,
            Command::Tune {
                id: revised,
                speed_limit: Some(100),
                connections: None,
            },
        )
        .await
        .unwrap()
        .unwrap();
        for token in [removed_token, revised_token] {
            let reply = send(
                &mut actor,
                Command::Capture {
                    capture: bound_capture(token),
                },
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(reply, Reply::Declined);
        }
        assert!(!actor.tasks[&revised].relink_pending);
    }

    #[derive(Clone, Default)]
    struct FakePersist(Arc<Mutex<HashMap<TaskId, u64>>>);

    impl SessionPersist for FakePersist {
        fn save(&mut self, id: TaskId, deadline: u64) -> Result<()> {
            self.0.lock().unwrap().save(id, deadline)
        }

        fn load(&self) -> Result<Vec<TaskId>> {
            self.0.lock().unwrap().load()
        }

        fn remove(&mut self, id: TaskId) -> Result<()> {
            SessionPersist::remove(&mut *self.0.lock().unwrap(), id)
        }
    }

    #[tokio::test]
    async fn restarting_with_persisted_waiting_metadata_revokes_old_binding() {
        let home = tempfile::TempDir::new().unwrap();
        let persist = FakePersist::default();
        let (id, session) = {
            let mut first = actor(home.path(), Box::new(persist.clone()));
            waiting(&mut first).await
        };
        assert!(persist.0.lock().unwrap().contains_key(&id));

        let mut restarted = actor(home.path(), Box::new(persist.clone()));
        assert!(persist.0.lock().unwrap().is_empty());
        assert_eq!(restarted.tasks[&id].state(), &TaskState::Paused);

        let mut stale = capture();
        stale.site = Some("127.0.0.1".into());
        stale.relink = Some(session);
        assert!(matches!(
            send(&mut restarted, Command::Capture { capture: stale })
                .await
                .unwrap()
                .unwrap(),
            Reply::Declined,
        ));
        assert!(!restarted.tasks[&id].relink_pending);
    }
}

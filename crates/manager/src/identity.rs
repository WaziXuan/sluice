//! Pure duplicate-identity decision table and safe identity fingerprinting.
//!
//! Exposed publicly so recovery (05) and batch submission (09) reuse the exact
//! same evidence classification, version comparison, and revalidation rules.
//! Never stores or exposes raw URL queries, Cookies, Authorization values, or
//! full disk paths in `Debug`, `Display`, or errors.

use std::fmt;

use sluice_core::protocol::Capture;
use sluice_core::{Error, ProbeInfo, RequestSpec, Sound, TaskId, TaskKind, TaskState, TaskView};
use url::Url;

use crate::name::clean_file_name;

/// SHA-256 round constants (FIPS 180-4).
const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 9 + (64 - (data.len() + 9) % 64) % 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in w.iter_mut().take(16).enumerate() {
            let j = i * 4;
            *word = u32::from_be_bytes([chunk[j], chunk[j + 1], chunk[j + 2], chunk[j + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// Non-reversible 256-bit fingerprint for sensitive identity fields.
/// `Debug` and `Display` print only a short prefix.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Digest([u8; 32]);

impl Digest {
    pub(crate) fn from_array(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub(crate) fn into_array(self) -> [u8; 32] {
        self.0
    }

    pub fn from_bytes(bytes: &[u8]) -> Self {
        Self(sha256(bytes))
    }

    pub fn short_hex(&self) -> String {
        let [a, b, c, d, ..] = self.0;
        format!("{a:02x}{b:02x}{c:02x}{d:02x}")
    }
}

impl fmt::Debug for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Digest({}...)", self.short_hex())
    }
}

impl fmt::Display for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.short_hex())
    }
}

/// RFC 9110 ETag classification. Unquoted or `W/`/`w/` prefixed values are always weak.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EtagStrength {
    Strong(String),
    Weak(String),
}

pub fn parse_etag(raw: &str) -> Option<EtagStrength> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed
        .strip_prefix("W/")
        .or_else(|| trimmed.strip_prefix("w/"))
    {
        if rest.trim().is_empty() {
            return None;
        }
        return Some(EtagStrength::Weak(trimmed.to_string()));
    }
    if trimmed.len() >= 2 && trimmed.starts_with('\"') && trimmed.ends_with('\"') {
        let inner = &trimmed[1..trimmed.len() - 1];
        if inner.trim().is_empty() || inner.contains('\"') {
            return None;
        }
        return Some(EtagStrength::Strong(trimmed.to_string()));
    }
    Some(EtagStrength::Weak(trimmed.to_string()))
}

fn normalize_urls(raw: &str) -> (String, String) {
    let trimmed = raw.trim();
    let Ok(mut parsed) = Url::parse(trimmed) else {
        let no_frag = trimmed.split('#').next().unwrap_or("");
        let no_query = no_frag.split('?').next().unwrap_or("");
        return (no_frag.to_string(), no_query.to_string());
    };
    parsed.set_fragment(None);
    let final_url = parsed.to_string();
    parsed.set_query(None);
    let base_url = parsed.to_string();
    (final_url, base_url)
}

fn account_digest(request: &RequestSpec) -> Option<Digest> {
    let mut auth_headers: Vec<(String, String)> = request
        .headers
        .iter()
        .filter_map(|(k, v)| {
            let lower = k.trim().to_ascii_lowercase();
            if lower == "cookie" || lower == "authorization" {
                let val = v.trim();
                (!val.is_empty()).then(|| (lower, val.to_string()))
            } else {
                None
            }
        })
        .collect();
    if auth_headers.is_empty() {
        return None;
    }
    auth_headers.sort();
    let mut buf = Vec::new();
    for (k, v) in auth_headers {
        buf.extend_from_slice(&(k.len() as u64).to_be_bytes());
        buf.extend_from_slice(k.as_bytes());
        buf.extend_from_slice(&(v.len() as u64).to_be_bytes());
        buf.extend_from_slice(v.as_bytes());
    }
    Some(Digest::from_bytes(&buf))
}

fn normalize_file_name(raw: Option<&str>) -> Option<String> {
    let name = raw?.trim();
    if name.is_empty() {
        return None;
    }
    let cleaned = clean_file_name(name);
    (!cleaned.is_empty()).then(|| cleaned.to_lowercase())
}

/// Privacy-safe resource identity used for deduplication, recovery (05), and batch preview (09).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceIdentity {
    pub kind: TaskKind,
    /// URL stripped of credentials, query string, and fragment.
    pub safe_url: String,
    /// SHA-256 of normalized final URL including query string, excluding fragment.
    pub final_url_digest: Digest,
    /// SHA-256 of normalized URL without query or fragment (weak hint only).
    pub base_url_digest: Digest,
    /// Fingerprint of Cookie / Authorization headers (`None` = anonymous).
    pub account_digest: Option<Digest>,
    /// Fingerprint of POST body (`None` = GET).
    pub post_digest: Option<Digest>,
    /// Lower-cased cleaned basename (weak hint only).
    pub file_name_lower: Option<String>,
    /// Known content length in bytes (weak hint alone).
    pub total: Option<u64>,
    /// Server ETag validator (classified strong vs weak during comparison).
    pub etag: Option<String>,
    /// Server Last-Modified validator.
    pub last_modified: Option<String>,
    /// HLS variant identifier.
    pub variant: Option<String>,
    /// HLS audio or subtitle track identifier.
    pub track: Option<String>,
    /// What is done about the sound: only that, or the digest of its own link.
    pub sound: Option<Digest>,
    /// HLS playlist identity digest.
    pub playlist_digest: Option<Digest>,
}

impl SourceIdentity {
    #[allow(clippy::too_many_arguments)]
    pub fn from_parts(
        request: &RequestSpec,
        kind: TaskKind,
        file_name: Option<&str>,
        size_hint: Option<u64>,
        probe: Option<&ProbeInfo>,
        variant: Option<&str>,
        track: Option<&str>,
        playlist_digest: Option<Digest>,
    ) -> Self {
        let (final_url, base_url) = normalize_urls(&request.url);
        let effective_kind = probe.map_or(kind, |p| p.kind);
        let name_source = file_name
            .filter(|s| !s.trim().is_empty())
            .or_else(|| probe.map(|p| p.file_name.as_str()));
        let total = probe.and_then(|p| p.total).or(size_hint);
        let etag = probe
            .and_then(|p| p.etag.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let last_modified = probe
            .and_then(|p| p.last_modified.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let variant = variant
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let track = track
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        Self {
            kind: effective_kind,
            safe_url: request.safe_url(),
            final_url_digest: Digest::from_bytes(final_url.as_bytes()),
            base_url_digest: Digest::from_bytes(base_url.as_bytes()),
            account_digest: account_digest(request),
            post_digest: request.post.as_deref().map(Digest::from_bytes),
            file_name_lower: normalize_file_name(name_source),
            total,
            etag,
            last_modified,
            variant,
            track,
            sound: request.sound.as_ref().map(|sound| match sound {
                Sound::Only => Digest::from_bytes(b"only"),
                Sound::From(link) => Digest::from_bytes(normalize_urls(&link.url).0.as_bytes()),
            }),
            playlist_digest,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VersionMatch {
    SameVersion,
    DifferentVersion,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityEvidence {
    SameCorrelation,
    ShortCache,
    StrongEtag,
    LastModifiedAndSize,
    PlaylistDigest,
    WeakSameName,
    WeakSameSize,
    WeakRotatingUrl,
    WeakEtagOnly,
    MissingValidator,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UncertaintyReason {
    MissingValidators,
    WeakEtag,
    RotatingSignedUrl,
    QueryStrippedOnly,
    SameNameOnly,
    SameSizeOnly,
    MissingPlaylistIdentity,
    DifferentAccount,
    DifferentPostBody,
    DifferentKind,
    DifferentVariant,
    DifferentTrack,
    EtagMismatch,
    LastModifiedMismatch,
    SizeMismatch,
    PlaylistMismatch,
    DifferentUrl,
    CompletedFileMissing,
    ExistingProbeMissing,
    IncomingProbeMissing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionComparison {
    pub verdict: VersionMatch,
    pub evidence: IdentityEvidence,
    pub reason: Option<UncertaintyReason>,
}

impl VersionComparison {
    fn same(evidence: IdentityEvidence) -> Self {
        Self {
            verdict: VersionMatch::SameVersion,
            evidence,
            reason: None,
        }
    }

    fn different(reason: UncertaintyReason) -> Self {
        Self {
            verdict: VersionMatch::DifferentVersion,
            evidence: IdentityEvidence::None,
            reason: Some(reason),
        }
    }

    fn unknown(evidence: IdentityEvidence, reason: UncertaintyReason) -> Self {
        Self {
            verdict: VersionMatch::Unknown,
            evidence,
            reason: Some(reason),
        }
    }
}

/// Compares two identities for duplicate detection (requires exact final URL, account, and POST).
pub fn compare_sources(existing: &SourceIdentity, incoming: &SourceIdentity) -> VersionComparison {
    compare_with_mode(existing, incoming, true)
}

/// Compares content identity for relink (05): allows rotating signed URLs and refreshed
/// auth cookies while still requiring matching kind, HLS variant/track, and strong validators.
pub fn compare_content_for_relink(
    existing: &SourceIdentity,
    incoming: &SourceIdentity,
) -> VersionComparison {
    compare_with_mode(existing, incoming, false)
}

fn compare_with_mode(
    existing: &SourceIdentity,
    incoming: &SourceIdentity,
    strict_request: bool,
) -> VersionComparison {
    if existing.kind != incoming.kind {
        return VersionComparison::different(UncertaintyReason::DifferentKind);
    }
    if strict_request {
        if existing.account_digest != incoming.account_digest {
            return VersionComparison::different(UncertaintyReason::DifferentAccount);
        }
        if existing.post_digest != incoming.post_digest {
            return VersionComparison::different(UncertaintyReason::DifferentPostBody);
        }
    }
    if existing.kind == TaskKind::Hls {
        if existing.variant != incoming.variant {
            return VersionComparison::different(UncertaintyReason::DifferentVariant);
        }
        if existing.track != incoming.track {
            return VersionComparison::different(UncertaintyReason::DifferentTrack);
        }
    }
    if existing.sound != incoming.sound {
        return VersionComparison::different(UncertaintyReason::DifferentTrack);
    }
    if strict_request && existing.final_url_digest != incoming.final_url_digest {
        if existing.base_url_digest == incoming.base_url_digest {
            return VersionComparison::unknown(
                IdentityEvidence::WeakRotatingUrl,
                UncertaintyReason::RotatingSignedUrl,
            );
        }
        return VersionComparison::different(UncertaintyReason::DifferentUrl);
    }

    // Definite total-size mismatch rules out sameness even if a buggy server reuses an ETag.
    if let (Some(a), Some(b)) = (existing.total, incoming.total)
        && a != b
    {
        return VersionComparison::different(UncertaintyReason::SizeMismatch);
    }

    if existing.kind == TaskKind::Hls {
        match (existing.playlist_digest, incoming.playlist_digest) {
            (Some(a), Some(b)) if a == b => {
                return VersionComparison::same(IdentityEvidence::PlaylistDigest);
            }
            (Some(_), Some(_)) => {
                return VersionComparison::different(UncertaintyReason::PlaylistMismatch);
            }
            _ => {
                // Fall through to strong ETag if present; otherwise missing playlist identity.
                if existing.etag.is_none() && incoming.etag.is_none() {
                    return VersionComparison::unknown(
                        IdentityEvidence::MissingValidator,
                        UncertaintyReason::MissingPlaylistIdentity,
                    );
                }
            }
        }
    }

    let e_etag = existing.etag.as_deref().and_then(parse_etag);
    let i_etag = incoming.etag.as_deref().and_then(parse_etag);
    match (e_etag, i_etag) {
        (Some(EtagStrength::Strong(a)), Some(EtagStrength::Strong(b))) => {
            if a == b {
                return VersionComparison::same(IdentityEvidence::StrongEtag);
            }
            return VersionComparison::different(UncertaintyReason::EtagMismatch);
        }
        (Some(EtagStrength::Weak(_)), _) | (_, Some(EtagStrength::Weak(_))) => {
            return VersionComparison::unknown(
                IdentityEvidence::WeakEtagOnly,
                UncertaintyReason::WeakEtag,
            );
        }
        (Some(EtagStrength::Strong(_)), None) => {
            return VersionComparison::unknown(
                IdentityEvidence::MissingValidator,
                UncertaintyReason::IncomingProbeMissing,
            );
        }
        (None, Some(EtagStrength::Strong(_))) => {
            return VersionComparison::unknown(
                IdentityEvidence::MissingValidator,
                UncertaintyReason::ExistingProbeMissing,
            );
        }
        (None, None) => {}
    }

    match (
        existing.last_modified.as_deref(),
        incoming.last_modified.as_deref(),
    ) {
        (Some(a), Some(b)) if a != b => {
            VersionComparison::different(UncertaintyReason::LastModifiedMismatch)
        }
        (Some(_), Some(_)) => match (existing.total, incoming.total) {
            (Some(ta), Some(tb)) if ta == tb => {
                VersionComparison::same(IdentityEvidence::LastModifiedAndSize)
            }
            _ => VersionComparison::unknown(
                IdentityEvidence::MissingValidator,
                UncertaintyReason::MissingValidators,
            ),
        },
        _ => match (existing.total, incoming.total) {
            (Some(ta), Some(tb)) if ta == tb => VersionComparison::unknown(
                IdentityEvidence::WeakSameSize,
                UncertaintyReason::SameSizeOnly,
            ),
            _ => VersionComparison::unknown(
                IdentityEvidence::MissingValidator,
                UncertaintyReason::MissingValidators,
            ),
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureIntent {
    Normal,
    SaveAnyway,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyOutcome {
    Allow,
    Decline,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateSnapshot {
    pub id: TaskId,
    pub rev: u64,
    pub state: TaskState,
    pub identity: SourceIdentity,
    pub done: u64,
    pub total: Option<u64>,
    pub bytes_per_sec: u64,
    pub finished_unix: Option<u64>,
    pub file_name: String,
    /// `None` means disk existence has not been checked outside the actor yet.
    pub target_exists: Option<bool>,
    /// Actual on-disk size in bytes when `target_exists == Some(true)`.
    pub target_size: Option<u64>,
    pub part_exists: Option<bool>,
}

/// Non-reversible fingerprint binding a correlation id to one specific request
/// (never stores or exposes raw URLs, queries, Cookies, or Authorization values).
pub fn request_fingerprint(identity: &SourceIdentity, intent: CaptureIntent) -> Digest {
    let mut buf = Vec::with_capacity(256);
    buf.push(match identity.kind {
        TaskKind::Http => 1,
        TaskKind::Hls => 2,
    });
    buf.push(match intent {
        CaptureIntent::Normal => 0,
        CaptureIntent::SaveAnyway => 1,
    });
    buf.extend_from_slice(&identity.final_url_digest.0);
    let push_opt_digest = |b: &mut Vec<u8>, d: Option<&Digest>| match d {
        Some(d) => {
            b.push(1);
            b.extend_from_slice(&d.0);
        }
        None => b.push(0),
    };
    push_opt_digest(&mut buf, identity.account_digest.as_ref());
    push_opt_digest(&mut buf, identity.post_digest.as_ref());
    push_opt_digest(&mut buf, identity.playlist_digest.as_ref());
    let push_opt_str = |b: &mut Vec<u8>, s: Option<&str>| match s {
        Some(s) => {
            b.push(1);
            b.extend_from_slice(&(s.len() as u64).to_be_bytes());
            b.extend_from_slice(s.as_bytes());
        }
        None => b.push(0),
    };
    push_opt_str(&mut buf, identity.variant.as_deref());
    push_opt_str(&mut buf, identity.track.as_deref());
    // Only when there is one, so fingerprints saved by older versions stay valid.
    if identity.sound.is_some() {
        push_opt_digest(&mut buf, identity.sound.as_ref());
    }
    Digest::from_bytes(&buf)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorrelationHit {
    pub disposition: DuplicateOutcome,
    pub task_id: Option<TaskId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateRequest<'a> {
    pub policy: PolicyOutcome,
    pub correlation_hit: Option<&'a CorrelationHit>,
    pub short_cache_hit: Option<(TaskId, u64)>,
    pub intent: CaptureIntent,
    pub incoming: &'a SourceIdentity,
    pub candidates: &'a [CandidateSnapshot],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DuplicateOutcome {
    Declined,
    ReplayCorrelation,
    ReusedShortCache,
    ReusedActive,
    PausedOrFailedMatch,
    CompletedExists,
    CompletedMissing,
    PossibleDuplicate,
    CreateNewCopy,
    CreateNew,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartialProgress {
    pub done: u64,
    pub total: Option<u64>,
    pub bytes_per_sec: u64,
    pub part_exists: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletedInfo {
    pub finished_unix: Option<u64>,
    pub total: Option<u64>,
    pub file_name: String,
    pub file_exists: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateDecision {
    pub outcome: DuplicateOutcome,
    pub candidate_id: Option<TaskId>,
    pub candidate_rev: Option<u64>,
    pub evidence: IdentityEvidence,
    pub reason: Option<UncertaintyReason>,
    pub allowed_actions: &'static [&'static str],
    pub partial: Option<PartialProgress>,
    pub completed: Option<CompletedInfo>,
    pub creates_task: bool,
    pub swallows_click: bool,
}

/// Returns `(task_id, rev)` pairs for `Done` strong-match candidates whose target
/// file existence has not yet been checked asynchronously outside the actor.
pub fn completed_checks_needed(
    candidates: &[CandidateSnapshot],
    incoming: &SourceIdentity,
) -> Vec<(TaskId, u64)> {
    candidates
        .iter()
        .filter(|cand| {
            matches!(cand.state, TaskState::Done)
                && cand.target_exists.is_none()
                && compare_sources(&cand.identity, incoming).verdict == VersionMatch::SameVersion
        })
        .map(|cand| (cand.id, cand.rev))
        .collect()
}

/// Pure decision table executed in strict order:
/// 1. Capture policy (Decline wins before dedupe)
/// 2. Correlation id replay (idempotent command replay)
/// 3. Explicit SaveAnyway intent (new copy with safe unique name)
/// 4. Short 2-second capture cache (kept separate from content identity)
/// 5. Strong candidate matches (active > paused/failed > completed exists > completed missing)
/// 6. Weak hints (PossibleDuplicate — never swallows a click)
/// 7. Version mismatch / no match (CreateNew)
pub fn decide_duplicate(req: &DuplicateRequest<'_>) -> DuplicateDecision {
    if req.policy == PolicyOutcome::Decline {
        return DuplicateDecision {
            outcome: DuplicateOutcome::Declined,
            candidate_id: None,
            candidate_rev: None,
            evidence: IdentityEvidence::None,
            reason: None,
            allowed_actions: &[],
            partial: None,
            completed: None,
            creates_task: false,
            swallows_click: false,
        };
    }

    if let Some(hit) = req.correlation_hit {
        let swallows = !matches!(hit.disposition, DuplicateOutcome::Declined);
        return DuplicateDecision {
            outcome: DuplicateOutcome::ReplayCorrelation,
            candidate_id: hit.task_id,
            candidate_rev: None,
            evidence: IdentityEvidence::SameCorrelation,
            reason: None,
            allowed_actions: &[],
            partial: None,
            completed: None,
            creates_task: false,
            swallows_click: swallows,
        };
    }

    if req.intent == CaptureIntent::SaveAnyway {
        return DuplicateDecision {
            outcome: DuplicateOutcome::CreateNewCopy,
            candidate_id: req.short_cache_hit.map(|(id, _)| id),
            candidate_rev: req.short_cache_hit.map(|(_, rev)| rev),
            evidence: IdentityEvidence::None,
            reason: None,
            allowed_actions: &["save_anyway"],
            partial: None,
            completed: None,
            creates_task: true,
            swallows_click: false,
        };
    }

    if let Some((id, rev)) = req.short_cache_hit {
        return DuplicateDecision {
            outcome: DuplicateOutcome::ReusedShortCache,
            candidate_id: Some(id),
            candidate_rev: Some(rev),
            evidence: IdentityEvidence::ShortCache,
            reason: None,
            allowed_actions: &["view", "save_anyway"],
            partial: None,
            completed: None,
            creates_task: false,
            swallows_click: true,
        };
    }

    let mut best_active: Option<(&CandidateSnapshot, VersionComparison)> = None;
    let mut best_paused: Option<(&CandidateSnapshot, VersionComparison)> = None;
    let mut best_done_exists: Option<(&CandidateSnapshot, VersionComparison)> = None;
    let mut best_done_missing: Option<(&CandidateSnapshot, VersionComparison)> = None;
    let mut best_weak: Option<(&CandidateSnapshot, IdentityEvidence, UncertaintyReason)> = None;
    let mut best_diff: Option<(&CandidateSnapshot, UncertaintyReason)> = None;

    for cand in req.candidates {
        let cmp = compare_sources(&cand.identity, req.incoming);
        match cmp.verdict {
            VersionMatch::SameVersion => match cand.state {
                TaskState::AwaitingConfirm
                | TaskState::Queued
                | TaskState::Probing
                | TaskState::Running
                | TaskState::Merging => {
                    if best_active.is_none() {
                        best_active = Some((cand, cmp));
                    }
                }
                TaskState::Paused | TaskState::Failed { .. } => {
                    if best_paused.is_none() {
                        best_paused = Some((cand, cmp));
                    }
                }
                TaskState::Done => {
                    let size_mismatch = cand.target_exists == Some(true)
                        && matches!(
                            (cand.target_size, cand.total),
                            (Some(actual), Some(recorded)) if actual != recorded
                        );
                    if cand.target_exists == Some(false) || size_mismatch {
                        if best_done_missing.is_none() {
                            best_done_missing = Some((cand, cmp));
                        }
                    } else if best_done_exists.is_none() {
                        best_done_exists = Some((cand, cmp));
                    }
                }
            },
            VersionMatch::Unknown => {
                if best_weak.is_none() {
                    let reason = cmp.reason.unwrap_or(UncertaintyReason::MissingValidators);
                    best_weak = Some((cand, cmp.evidence, reason));
                }
            }
            VersionMatch::DifferentVersion => {
                let same_url = cand.identity.final_url_digest == req.incoming.final_url_digest;
                let same_base = cand.identity.base_url_digest == req.incoming.base_url_digest;
                if same_url || same_base {
                    if best_diff.is_none() {
                        let reason = cmp.reason.unwrap_or(UncertaintyReason::DifferentUrl);
                        best_diff = Some((cand, reason));
                    }
                } else if best_weak.is_none()
                    && cand.identity.file_name_lower.is_some()
                    && cand.identity.file_name_lower == req.incoming.file_name_lower
                {
                    best_weak = Some((
                        cand,
                        IdentityEvidence::WeakSameName,
                        UncertaintyReason::SameNameOnly,
                    ));
                }
            }
        }
    }

    if let Some((cand, cmp)) = best_active {
        return DuplicateDecision {
            outcome: DuplicateOutcome::ReusedActive,
            candidate_id: Some(cand.id),
            candidate_rev: Some(cand.rev),
            evidence: cmp.evidence,
            reason: None,
            allowed_actions: &["view", "save_anyway"],
            partial: Some(PartialProgress {
                done: cand.done,
                total: cand.total,
                bytes_per_sec: cand.bytes_per_sec,
                part_exists: cand.part_exists,
            }),
            completed: None,
            creates_task: false,
            swallows_click: true,
        };
    }

    if let Some((cand, cmp)) = best_paused {
        return DuplicateDecision {
            outcome: DuplicateOutcome::PausedOrFailedMatch,
            candidate_id: Some(cand.id),
            candidate_rev: Some(cand.rev),
            evidence: cmp.evidence,
            reason: None,
            allowed_actions: &["resume", "relink", "save_anyway"],
            partial: Some(PartialProgress {
                done: cand.done,
                total: cand.total,
                bytes_per_sec: 0,
                part_exists: cand.part_exists,
            }),
            completed: None,
            creates_task: false,
            swallows_click: false,
        };
    }

    if let Some((cand, cmp)) = best_done_exists {
        let verified_exists = cand.target_exists == Some(true);
        return DuplicateDecision {
            outcome: DuplicateOutcome::CompletedExists,
            candidate_id: Some(cand.id),
            candidate_rev: Some(cand.rev),
            evidence: cmp.evidence,
            reason: (!verified_exists).then_some(UncertaintyReason::MissingValidators),
            allowed_actions: &["locate", "open", "redownload"],
            partial: None,
            completed: Some(CompletedInfo {
                finished_unix: cand.finished_unix,
                total: cand.total,
                file_name: cand.file_name.clone(),
                file_exists: verified_exists,
            }),
            creates_task: false,
            swallows_click: false,
        };
    }

    if let Some((cand, cmp)) = best_done_missing {
        let size_mismatch = cand.target_exists == Some(true)
            && matches!(
                (cand.target_size, cand.total),
                (Some(actual), Some(recorded)) if actual != recorded
            );
        let reason = if size_mismatch {
            UncertaintyReason::SizeMismatch
        } else {
            UncertaintyReason::CompletedFileMissing
        };
        return DuplicateDecision {
            outcome: DuplicateOutcome::CompletedMissing,
            candidate_id: Some(cand.id),
            candidate_rev: Some(cand.rev),
            evidence: cmp.evidence,
            reason: Some(reason),
            allowed_actions: &["save_anyway"],
            partial: None,
            completed: Some(CompletedInfo {
                finished_unix: cand.finished_unix,
                total: cand.total,
                file_name: cand.file_name.clone(),
                file_exists: size_mismatch,
            }),
            creates_task: true,
            swallows_click: false,
        };
    }

    if let Some((cand, evidence, reason)) = best_weak {
        return DuplicateDecision {
            outcome: DuplicateOutcome::PossibleDuplicate,
            candidate_id: Some(cand.id),
            candidate_rev: Some(cand.rev),
            evidence,
            reason: Some(reason),
            allowed_actions: &["compare", "save_anyway", "cancel"],
            partial: None,
            completed: None,
            creates_task: true,
            swallows_click: false,
        };
    }

    if let Some((cand, reason)) = best_diff {
        return DuplicateDecision {
            outcome: DuplicateOutcome::CreateNew,
            candidate_id: Some(cand.id),
            candidate_rev: Some(cand.rev),
            evidence: IdentityEvidence::None,
            reason: Some(reason),
            allowed_actions: &[],
            partial: None,
            completed: None,
            creates_task: true,
            swallows_click: false,
        };
    }

    DuplicateDecision {
        outcome: DuplicateOutcome::CreateNew,
        candidate_id: None,
        candidate_rev: None,
        evidence: IdentityEvidence::None,
        reason: None,
        allowed_actions: &[],
        partial: None,
        completed: None,
        creates_task: true,
        swallows_click: false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateAction {
    View,
    Resume,
    Relink,
    SaveAnyway,
    Redownload,
    Locate,
    Open,
    Cancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevalidateResult {
    Allowed,
    TaskRemoved,
    StaleRevision { current_rev: u64 },
    AlreadyDone,
    StateDisallowed,
    FileMissing,
}

/// Re-checks a user action on a previously shown candidate prompt against live state.
pub fn revalidate_candidate_action(
    action: CandidateAction,
    expected_rev: u64,
    current: Option<&CandidateSnapshot>,
) -> RevalidateResult {
    if matches!(
        action,
        CandidateAction::Cancel | CandidateAction::SaveAnyway | CandidateAction::Redownload
    ) {
        return RevalidateResult::Allowed;
    }
    let Some(task) = current else {
        return RevalidateResult::TaskRemoved;
    };
    if matches!(action, CandidateAction::Resume | CandidateAction::Relink)
        && matches!(task.state, TaskState::Done)
    {
        return RevalidateResult::AlreadyDone;
    }
    if matches!(action, CandidateAction::View) {
        return RevalidateResult::Allowed;
    }
    if task.rev != expected_rev {
        return RevalidateResult::StaleRevision {
            current_rev: task.rev,
        };
    }
    match action {
        CandidateAction::Resume | CandidateAction::Relink => {
            if matches!(task.state, TaskState::Paused | TaskState::Failed { .. }) {
                RevalidateResult::Allowed
            } else {
                RevalidateResult::StateDisallowed
            }
        }
        CandidateAction::Locate | CandidateAction::Open => {
            if !matches!(task.state, TaskState::Done) {
                RevalidateResult::StateDisallowed
            } else if task.target_exists == Some(false) {
                RevalidateResult::FileMissing
            } else {
                RevalidateResult::Allowed
            }
        }
        CandidateAction::View
        | CandidateAction::SaveAnyway
        | CandidateAction::Redownload
        | CandidateAction::Cancel => RevalidateResult::Allowed,
    }
}

/// Full capture request accepted by `Manager::capture_checked` and `Manager::check_duplicate`.
#[derive(Debug, Clone)]
pub struct CaptureRequest {
    pub capture: Capture,
    pub correlation: Option<String>,
    pub intent: CaptureIntent,
    pub probe: Option<ProbeInfo>,
    pub variant: Option<String>,
    pub track: Option<String>,
    pub playlist_digest: Option<Digest>,
}

/// Result of `Manager::capture_checked`.
#[derive(Debug, Clone)]
pub struct CaptureOutcome {
    pub decision: DuplicateDecision,
    pub task: Option<Box<TaskView>>,
    pub declined: bool,
    pub reason: Option<sluice_core::protocol::CaptureReason>,
    pub error: Option<Error>,
}

impl CaptureOutcome {
    pub(crate) fn error(decision: DuplicateDecision, error: Error) -> Self {
        Self {
            decision,
            task: None,
            declined: false,
            reason: None,
            error: Some(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_fips_vectors() {
        let empty = sha256(b"");
        assert_eq!(
            hex(&empty),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        let abc = sha256(b"abc");
        assert_eq!(
            hex(&abc),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    fn hex(bytes: &[u8; 32]) -> String {
        let mut s = String::with_capacity(64);
        for b in bytes {
            s.push_str(&format!("{b:02x}"));
        }
        s
    }

    #[test]
    fn normalized_url_lowercases_host_strips_fragment_preserves_query() {
        let (f1, b1) = normalize_urls("HTTPS://CDN.Test:443/a.bin?sig=1#top");
        let (f2, b2) = normalize_urls("https://cdn.test/a.bin?sig=1");
        let (f3, b3) = normalize_urls("https://cdn.test/a.bin?sig=2");
        assert_eq!(f1, f2);
        assert_eq!(b1, b2);
        assert_ne!(f1, f3);
        assert_eq!(b1, b3);
    }

    #[test]
    fn digest_debug_and_display_never_expose_raw_bytes() {
        let secret = b"Cookie: sid=SUPER_SECRET_TOKEN";
        let d = Digest::from_bytes(secret);
        assert!(!format!("{d:?}").contains("SUPER_SECRET"));
        assert!(!format!("{d}").contains("SUPER_SECRET"));
        assert_eq!(d.short_hex().len(), 8);
    }
}

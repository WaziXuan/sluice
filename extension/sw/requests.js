// Short-lived observations from webRequest: method, Referer, User-Agent and
// size for URLs that are about to become browser downloads. Kept in memory and
// mirrored to chrome.storage.session so a service-worker restart loses nothing.

const REQUESTS_KEY = 'requests';
const REQUEST_TTL_MS = 120 * 1000;
const MAX_REQUESTS = 80;

const cache = new Map();
let loaded = false;
let flushTimer = null;

async function load() {
  if (loaded) return;
  loaded = true;
  try {
    const stored = await chrome.storage.session.get(REQUESTS_KEY);
    const data = stored && stored[REQUESTS_KEY];
    if (!data || typeof data !== 'object') return;
    const now = Date.now();
    for (const [url, value] of Object.entries(data)) {
      if (value && typeof value === 'object' && now - (value.ts || 0) <= REQUEST_TTL_MS) {
        if (!cache.has(url)) cache.set(url, value);
      }
    }
  } catch {
    // the cache is an optimization; capture still works without it
  }
}

function prune(now = Date.now()) {
  const sorted = [...cache.entries()].sort((a, b) => (b[1].ts || 0) - (a[1].ts || 0));
  cache.clear();
  for (const [url, value] of sorted) {
    if (now - (value.ts || 0) > REQUEST_TTL_MS) continue;
    if (cache.size >= MAX_REQUESTS) break;
    cache.set(url, value);
  }
}

function scheduleFlush() {
  if (flushTimer !== null) return;
  flushTimer = setTimeout(() => {
    flushTimer = null;
    prune();
    chrome.storage.session.set({ [REQUESTS_KEY]: Object.fromEntries(cache) }).catch(() => {});
  }, 300);
}

export function recordRequest(url, patch) {
  if (typeof url !== 'string' || !/^https?:\/\//i.test(url)) return;
  const prev = cache.get(url) || {};
  const merged = { ...prev, ...patch, ts: Date.now() };
  cache.delete(url);
  cache.set(url, merged);
  scheduleFlush();
}

export async function lookupRequest(url) {
  await load();
  const info = cache.get(url);
  if (!info) return null;
  if (Date.now() - (info.ts || 0) > REQUEST_TTL_MS) return null;
  return info;
}

export function forgetRequests() {
  cache.clear();
  loaded = true;
  if (flushTimer !== null) clearTimeout(flushTimer);
  flushTimer = null;
}

const MAX_REF_LEN = 128;
const MAX_NAME_LEN = 80;
const URL_SCHEME_RE = /^(?:[a-z][a-z0-9+.-]*:|\/\/)/i;
const INLINE_URL_RE = /[a-z][a-z0-9+.-]*:\/\//i;
const UNSAFE_CHARS_RE = /[\u0000-\u001f\u007f\u200e\u200f\u202a-\u202e\u2066-\u2069\ufeff]/g;
const SAFE_REF_RE = /^[a-zA-Z0-9_-]+$/;
const KNOWN_STATES = new Set([
  'awaiting', 'awaiting_confirm', 'queued', 'probing', 'running', 'merging', 'paused', 'failed', 'done', 'unknown',
]);
const KNOWN_REASONS = new Set([
  'missing_validators', 'weak_etag', 'rotating_signed_url', 'query_stripped_only',
  'same_name_only', 'same_size_only', 'missing_playlist_identity', 'different_account',
  'different_post_body', 'different_kind', 'different_variant', 'different_track',
  'etag_mismatch', 'last_modified_mismatch', 'size_mismatch', 'playlist_mismatch',
  'different_url', 'completed_file_missing', 'existing_probe_missing', 'incoming_probe_missing',
]);
const CAPTURE_REASONS = new Set([
  'no-consent', 'pause', 'global-off', 'global-ask', 'global-direct', 'site-browser',
  'site-ask', 'site-direct', 'origin-unknown-restricted', 'invalid-site', 'size-filter',
  'type-filter', 'explicit', 'not-fetchable',
]);

function safeOpaqueRef(raw) {
  if (typeof raw !== 'string') return null;
  const v = raw.trim();
  if (!v || v.length > MAX_REF_LEN || !SAFE_REF_RE.test(v)) return null;
  return v;
}

function safeCandidateName(raw) {
  if (typeof raw !== 'string') return 'download';
  const cleaned = raw.replace(UNSAFE_CHARS_RE, '').trim();
  if (!cleaned || INLINE_URL_RE.test(cleaned)) return 'download';
  const noQuery = cleaned.split(/[?#]/)[0].trim();
  if (!noQuery || /[\\/]+$/.test(noQuery)) return 'download';
  const parts = noQuery.split(/[\\/]+/).filter(Boolean);
  const base = parts.length > 0 ? parts[parts.length - 1].trim() : '';
  if (!base || base === '.' || base === '..' || URL_SCHEME_RE.test(base)) return 'download';
  return base.slice(0, MAX_NAME_LEN);
}

function safeCount(value) {
  return typeof value === 'number' && Number.isFinite(value) && value >= 0 ? Math.floor(value) : null;
}

function normalizeState(raw) {
  if (typeof raw !== 'string') return 'unknown';
  const s = raw.trim().toLowerCase();
  if (!KNOWN_STATES.has(s)) return 'unknown';
  return s === 'awaiting_confirm' ? 'awaiting' : s;
}

function sanitizeCandidate(raw, fallbackTask) {
  const src = raw && typeof raw === 'object' ? raw : fallbackTask;
  if (!src || typeof src !== 'object') return null;
  const ref = safeOpaqueRef(src.ref);
  const state = normalizeState(src.state);
  const name = safeCandidateName(src.name ?? src.file_name);
  const received = safeCount(src.received ?? src.done) ?? 0;
  const total = safeCount(src.total);
  const reason = typeof src.reason === 'string' && KNOWN_REASONS.has(src.reason) ? src.reason : null;
  return { ref, state, name, received, total, reason };
}

/**
 * Normalizes a host capture reply into the shared `CaptureReceipt` shape
 * without exposing URLs, queries, paths, headers, or raw numeric ids.
 */
export function captureReceiptFromResult(correlation, result) {
  const corr = typeof correlation === 'string' && correlation.trim() ? correlation.trim() : null;
  if (!result || typeof result !== 'object') {
    return { correlation: corr, outcome: 'unknown', ref: null, candidate: null, possibleDuplicate: false };
  }
  const msg = result.message && typeof result.message === 'object' ? result.message : null;
  const policy = msg?.reply === 'capture_result' && CAPTURE_REASONS.has(msg.reason)
    ? { reason: msg.reason } : {};
  const task = msg && msg.task && typeof msg.task === 'object' ? msg.task : null;
  const candidate = msg?.reply === 'capture_result'
    ? sanitizeCandidate(result.candidateSummary,
      msg.candidate === task?.id && task ? { ...task, ref: result.ref } : null)
    : sanitizeCandidate(msg && msg.candidate, task);
  const ref = safeOpaqueRef(result.ref ?? task?.ref ?? msg?.ref) ?? (candidate ? candidate.ref : null);
  const possibleDuplicate = Boolean(msg && msg.possible_duplicate === true);

  if (result.outcome === 'candidate') {
    return { correlation: corr, outcome: 'candidate', ref, candidate, possibleDuplicate: true, ...policy };
  }
  if (result.outcome === 'decline' || result.outcome === 'declined' || result.outcome === 'refused') {
    return { correlation: corr, outcome: 'refused', ref: null, candidate: null, possibleDuplicate: false, ...policy };
  }
  if (result.outcome === 'reused' || ((result.outcome === 'accept' || result.outcome === 'accepted') && msg && msg.reused === true)) {
    return { correlation: corr, outcome: 'reused', ref, candidate, possibleDuplicate, ...policy };
  }
  if (result.outcome === 'awaiting' || ((result.outcome === 'accept' || result.outcome === 'accepted') && ((task && normalizeState(task.state) === 'awaiting') || (msg && msg.awaiting === true)))) {
    return { correlation: corr, outcome: 'awaiting', ref, candidate, possibleDuplicate, ...policy };
  }
  if (result.outcome === 'accept' || result.outcome === 'accepted') {
    return { correlation: corr, outcome: 'accepted', ref, candidate: possibleDuplicate ? candidate : null, possibleDuplicate, ...policy };
  }
  return { correlation: corr, outcome: 'unknown', ref: null, candidate: null, possibleDuplicate: false };
}

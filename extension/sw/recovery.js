// Safe in-memory relink session manager for the MV3 service worker (Task 05).
// Only sanitized metadata is mirrored to chrome.storage.session so a worker
// restart detects an interrupted session and ends waiting explicitly instead
// of guessing or re-binding stale state.
// No top-level chrome.* calls so everything runs under node --test.

const STORAGE_KEY = 'sluiceRecoverySession';
const DEFAULT_TTL_MS = 10 * 60 * 1000;
const MAX_FILE_NAME = 180;
const MAX_REF_LEN = 64;

const SAFE_REF_RE = /^[A-Za-z0-9_-]{8,64}$/;

function stripControl(value, maxLen) {
  if (typeof value !== 'string') return '';
  let out = '';
  for (let i = 0; i < value.length && out.length < maxLen; i += 1) {
    const code = value.charCodeAt(i);
    const isCtrl = code < 0x20 || (code >= 0x7f && code <= 0x9f);
    const isBidi =
      code === 0x061c ||
      code === 0x200e ||
      code === 0x200f ||
      (code >= 0x202a && code <= 0x202e) ||
      (code >= 0x2066 && code <= 0x2069);
    if (!isCtrl && !isBidi) out += value[i];
  }
  return out.trim();
}

function sanitizeFileName(value, maxLen) {
  const cleaned = stripControl(value, maxLen * 2);
  if (!cleaned) return '';
  const parts = cleaned.split(/\s+/);
  const kept = [];
  let inHeader = false;
  let redactNext = false;
  for (const part of parts) {
    const lower = part.toLowerCase();
    if (lower.startsWith('cookie:') || lower.startsWith('set-cookie:') || lower.startsWith('authorization:')) {
      inHeader = true;
      redactNext = true;
      continue;
    }
    if (inHeader) {
      if (lower.endsWith(':')) {
        inHeader = false;
      } else {
        continue;
      }
    }
    if (redactNext) {
      redactNext = false;
      continue;
    }
    if (lower === 'bearer' || lower === 'basic' || lower === 'digest') {
      redactNext = true;
      continue;
    }
    if (/^[a-z][a-z0-9+.-]*:\/\//i.test(part)) {
      continue;
    }
    if (/^(token|access_token|refresh_token|sig|signature|cookie|auth|secret|key|pass|password)=/i.test(part)) {
      continue;
    }
    kept.push(part);
  }
  return kept.join(' ').slice(0, maxLen).trim();
}

export function sanitizeOrigin(raw) {
  if (typeof raw !== 'string') return '';
  const trimmed = raw.trim();
  if (!trimmed) return '';
  let parsed;
  try {
    parsed = new URL(trimmed);
  } catch {
    return '';
  }
  if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') return '';
  return parsed.origin && parsed.origin !== 'null' ? parsed.origin : '';
}

export function isTrustedRecoverySender(sender, ownId, ownOrigin) {
  if (!sender || typeof sender !== 'object') return false;
  if (typeof ownId !== 'string' || !ownId) return false;
  if (typeof ownOrigin !== 'string' || !ownOrigin) return false;
  if (sender.id !== ownId) return false;
  const prefix = ownOrigin.endsWith('/') ? ownOrigin : `${ownOrigin}/`;
  if (typeof sender.url !== 'string' || !sender.url.startsWith(prefix)) return false;
  return true;
}

function mintHex(byteCount) {
  const bytes = new Uint8Array(byteCount);
  if (globalThis.crypto && typeof globalThis.crypto.getRandomValues === 'function') {
    globalThis.crypto.getRandomValues(bytes);
  } else {
    for (let i = 0; i < bytes.length; i += 1) {
      bytes[i] = Math.floor(Math.random() * 256);
    }
  }
  let hex = '';
  for (const b of bytes) hex += b.toString(16).padStart(2, '0');
  return hex;
}

function safeSnapshot(entry) {
  if (!entry) return null;
  return {
    sessionRef: entry.sessionRef,
    taskRef: entry.taskRef,
    taskRev: entry.taskRev,
    sourceSite: entry.sourceSite,
    tabId: entry.tabId,
    savedBytes: entry.savedBytes,
    fileName: entry.fileName,
    deadline: entry.deadline,
    status: entry.status,
    outcome: entry.outcome || null,
    reason: entry.reason || null,
  };
}

export function createRecoveryManager({ session, key = STORAGE_KEY } = {}) {
  let active = null;
  let activeAttemptId = null;
  let bindingLive = false;

  async function persist(entry) {
    if (!session || typeof session.set !== 'function') return;
    try {
      if (!entry) {
        if (typeof session.remove === 'function') await session.remove(key);
      } else {
        await session.set({ [key]: safeSnapshot(entry) });
      }
    } catch {
      // Best-effort session mirror only.
    }
  }

  async function start({
    taskRef,
    taskRev,
    sourceSite,
    tabId = null,
    savedBytes = 0,
    fileName = '',
    now = Date.now(),
    ttlMs = DEFAULT_TTL_MS,
  } = {}) {
    const cleanTaskRef = stripControl(typeof taskRef === 'string' ? taskRef : '', MAX_REF_LEN);
    const cleanRev = typeof taskRev === 'number' && Number.isFinite(taskRev) && taskRev >= 0 ? Math.floor(taskRev) : 0;
    const cleanSite = sanitizeOrigin(sourceSite);
    const cleanTab = typeof tabId === 'number' && Number.isInteger(tabId) && tabId >= 0 ? tabId : null;
    const cleanBytes = typeof savedBytes === 'number' && Number.isFinite(savedBytes) && savedBytes >= 0 ? Math.floor(savedBytes) : 0;
    const cleanName = sanitizeFileName(typeof fileName === 'string' ? fileName : '', MAX_FILE_NAME);
    const safeNow = typeof now === 'number' && Number.isFinite(now) ? now : Date.now();
    const safeTtl = typeof ttlMs === 'number' && Number.isFinite(ttlMs) && ttlMs > 0 ? ttlMs : DEFAULT_TTL_MS;

    const entry = {
      sessionRef: `sref_${mintHex(16)}`,
      taskRef: cleanTaskRef,
      taskRev: cleanRev,
      sourceSite: cleanSite,
      tabId: cleanTab,
      savedBytes: cleanBytes,
      fileName: cleanName,
      deadline: safeNow + safeTtl,
      status: 'waiting',
      outcome: null,
      reason: null,
    };
    active = entry;
    activeAttemptId = null;
    bindingLive = true;
    await persist(entry);
    return safeSnapshot(entry);
  }

  function status() {
    return safeSnapshot(active);
  }

  function matchCandidate({ sessionRef, sourceSite, tabId, now = Date.now() } = {}) {
    if (!bindingLive || !active || active.status !== 'waiting') {
      return { matched: false, reason: 'no_waiting_session' };
    }
    if (typeof sessionRef !== 'string' || !SAFE_REF_RE.test(sessionRef) || sessionRef !== active.sessionRef) {
      return { matched: false, reason: 'session_ref_mismatch' };
    }
    const safeNow = typeof now === 'number' && Number.isFinite(now) ? now : Date.now();
    if (safeNow > active.deadline) {
      active.status = 'expired';
      active.reason = 'expired';
      activeAttemptId = null;
      bindingLive = false;
      persist(active);
      return { matched: false, reason: 'expired' };
    }
    if (activeAttemptId !== null) {
      return { matched: false, reason: 'attempt_in_flight' };
    }
    if (active.sourceSite) {
      const candSite = sanitizeOrigin(sourceSite);
      if (candSite !== active.sourceSite) {
        return { matched: false, reason: 'origin_mismatch' };
      }
    }
    if (active.tabId !== null) {
      if (typeof tabId !== 'number' || tabId !== active.tabId) {
        return { matched: false, reason: 'tab_mismatch' };
      }
    }
    const attemptId = `att_${mintHex(8)}`;
    activeAttemptId = attemptId;
    return {
      matched: true,
      sessionRef: active.sessionRef,
      taskRef: active.taskRef,
      taskRev: active.taskRev,
      attemptId,
    };
  }

  async function finishAttempt({ sessionRef, attemptId, outcome, now = Date.now() } = {}) {
    if (!bindingLive || !active || active.status !== 'waiting') {
      return { committed: false, status: active ? active.status : 'none', canRetry: false };
    }
    if (sessionRef !== active.sessionRef || !attemptId || attemptId !== activeAttemptId) {
      return { committed: false, status: active.status, canRetry: false };
    }
    const safeNow = typeof now === 'number' && Number.isFinite(now) ? now : Date.now();
    if (safeNow > active.deadline) {
      active.status = 'expired';
      active.reason = 'expired';
      activeAttemptId = null;
      bindingLive = false;
      await persist(active);
      return { committed: false, status: 'expired', canRetry: false };
    }
    activeAttemptId = null;
    if (outcome === 'continued') {
      active.status = 'completed';
      active.outcome = 'continued';
      active.reason = null;
      bindingLive = false;
      await persist(active);
      return { committed: true, status: 'completed', outcome: 'continued', canRetry: false };
    }
    if (outcome === 'must_redownload' || outcome === 'kept_progress') {
      active.outcome = outcome;
      await persist(active);
      return { committed: false, status: 'waiting', outcome, canRetry: true };
    }
    active.outcome = 'kept_progress';
    await persist(active);
    return { committed: false, status: 'waiting', outcome: 'kept_progress', canRetry: true };
  }

  async function cancel(sessionRef, now = Date.now()) {
    if (!active || active.status !== 'waiting') return false;
    if (typeof sessionRef !== 'string' || !SAFE_REF_RE.test(sessionRef) || sessionRef !== active.sessionRef) {
      return false;
    }
    active.status = 'canceled';
    active.reason = 'canceled';
    activeAttemptId = null;
    bindingLive = false;
    void now;
    await persist(active);
    return true;
  }

  async function restoreAfterRestart() {
    bindingLive = false;
    activeAttemptId = null;
    if (!session || typeof session.get !== 'function') {
      active = null;
      return null;
    }
    let stored = null;
    try {
      const bag = await session.get(key);
      stored = bag && bag[key] && typeof bag[key] === 'object' ? bag[key] : null;
    } catch {
      stored = null;
    }
    if (!stored) {
      active = null;
      return null;
    }
    if (stored.status === 'waiting') {
      active = {
        sessionRef: stripControl(typeof stored.sessionRef === 'string' ? stored.sessionRef : '', MAX_REF_LEN),
        taskRef: stripControl(typeof stored.taskRef === 'string' ? stored.taskRef : '', MAX_REF_LEN),
        taskRev: typeof stored.taskRev === 'number' ? stored.taskRev : 0,
        sourceSite: sanitizeOrigin(stored.sourceSite),
        tabId: typeof stored.tabId === 'number' ? stored.tabId : null,
        savedBytes: typeof stored.savedBytes === 'number' && stored.savedBytes >= 0 ? stored.savedBytes : 0,
        fileName: sanitizeFileName(typeof stored.fileName === 'string' ? stored.fileName : '', MAX_FILE_NAME),
        deadline: typeof stored.deadline === 'number' ? stored.deadline : 0,
        status: 'restart_lost',
        outcome: null,
        reason: 'restart_lost',
      };
      await persist(active);
      return safeSnapshot(active);
    }
    active = safeSnapshot(stored);
    return safeSnapshot(active);
  }

  async function clear() {
    active = null;
    activeAttemptId = null;
    bindingLive = false;
    await persist(null);
  }

  return {
    start,
    status,
    matchCandidate,
    finishAttempt,
    cancel,
    restoreAfterRestart,
    clear,
  };
}

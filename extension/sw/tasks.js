// Profile-scoped task summary store, unified badge policy, restricted action
// guard, and single-port polling for the Sluice popup (03A-03E).
// No top-level chrome.* calls so every branch runs directly under `node --test`.

export const TASKS_STORAGE_KEY = 'sluiceTasks';
export const PROFILE_KEY = 'sluiceTaskProfile';
export const TASK_PORT_NAME = 'sluice-tasks';
export const MAX_RECENT_DONE = 5;
export const MAX_ACTIVE_BATCH = 20;
export const MAX_STORED_ITEMS = 40;
export const POLL_INTERVAL_MS = 1000;
export const HOST_TIMEOUT_MS = 2000;
/** The host gives Sluice 5 s to start. */
export const OPEN_TIMEOUT_MS = 7000;
export const ALLOWED_ACTIONS = ['confirm', 'pause', 'resume', 'cancel'];

const MAX_NAME_CHARS = 160;
const REF_RE = /^t_[a-f0-9]{32}$/;
const BIDI_RE = /[\u200E\u200F\u202A-\u202E\u2066-\u2069]/g;
const CTRL_RE = /[\u0000-\u001F\u007F]/g;
const VALID_STATES = new Set([
  'awaiting', 'queued', 'probing', 'running', 'merging', 'paused', 'failed', 'done', 'unknown',
]);
const ACTIVE_STATES = new Set(['queued', 'probing', 'running', 'merging']);
const POLL_STATES = new Set(['awaiting', 'queued', 'probing', 'running', 'merging', 'unknown']);
const ALLOWED_ACTION_MSG_KEYS = new Set(['type', 'ref', 'action']);
const RECEIPT_MAX_AGE_MS = 30000;

function defaultRandomHex(bytes = 16) {
  const arr = new Uint8Array(bytes);
  globalThis.crypto.getRandomValues(arr);
  let out = '';
  for (let i = 0; i < arr.length; i += 1) out += arr[i].toString(16).padStart(2, '0');
  return out;
}

// --- deterministic opaque ref: SipHash-2-4 over (id, created_unix) ------------

const MASK64 = 0xffffffffffffffffn;
const rotl64 = (x, b) => ((x << b) | (x >> (64n - b))) & MASK64;

function sipRound(v) {
  v[0] = (v[0] + v[1]) & MASK64;
  v[1] = rotl64(v[1], 13n);
  v[1] ^= v[0];
  v[0] = rotl64(v[0], 32n);
  v[2] = (v[2] + v[3]) & MASK64;
  v[3] = rotl64(v[3], 16n);
  v[3] ^= v[2];
  v[0] = (v[0] + v[3]) & MASK64;
  v[3] = rotl64(v[3], 21n);
  v[3] ^= v[0];
  v[2] = (v[2] + v[1]) & MASK64;
  v[1] = rotl64(v[1], 17n);
  v[1] ^= v[2];
  v[2] = rotl64(v[2], 32n);
}

function sipHash24U64x2(k0, k1, id, createdUnix) {
  const v = [
    k0 ^ 0x736f6d6570736575n,
    k1 ^ 0x646f72616e646f6dn,
    k0 ^ 0x6c7967656e657261n,
    k1 ^ 0x7465646279746573n,
  ];
  for (const m of [id & MASK64, createdUnix & MASK64, (16n << 56n) & MASK64]) {
    v[3] ^= m;
    sipRound(v);
    sipRound(v);
    v[0] ^= m;
  }
  v[2] ^= 0xffn;
  for (let i = 0; i < 4; i += 1) sipRound(v);
  return (v[0] ^ v[1] ^ v[2] ^ v[3]) & MASK64;
}

/** Deterministic opaque ref bound to (id, created_unix), matching Rust derive_task_ref. */
export function deriveTaskRef(id, createdUnix = 0) {
  const idBig = BigInt(Number.isInteger(id) && id >= 0 ? id : 0);
  const tsBig = BigInt(
    typeof createdUnix === 'number' && Number.isFinite(createdUnix) && createdUnix >= 0
      ? Math.floor(createdUnix)
      : 0,
  );
  const hi = sipHash24U64x2(0x736c756963657230n, 0x65662d76312d6c30n, idBig, tsBig);
  const lo = sipHash24U64x2(0x736c756963657231n, 0x65662d76312d6c31n, idBig, tsBig);
  return 't_' + hi.toString(16).padStart(16, '0') + lo.toString(16).padStart(16, '0');
}

export function isValidRef(value) {
  return typeof value === 'string' && REF_RE.test(value);
}

/** Safe basename-only display name without URLs, control or bidi characters. */
export function sanitizeDisplayName(raw) {
  if (typeof raw !== 'string') return 'download';
  const trimmed = raw.trim();
  if (/^(?:https?|file|ftp):\/\/|^(?:blob|data|javascript):/i.test(trimmed)) return 'download';
  const parts = trimmed.split(/[\\/]/);
  const base = (parts[parts.length - 1] || '').trim();
  const cleaned = base.replace(CTRL_RE, '').replace(BIDI_RE, '').trim().slice(0, MAX_NAME_CHARS);
  if (!cleaned || cleaned === '.' || cleaned === '..') return 'download';
  return cleaned;
}

function normalizeState(raw) {
  if (raw === 'awaiting_confirm') return 'awaiting';
  return VALID_STATES.has(raw) ? raw : 'unknown';
}

/** Cancel is only offered before any data exists so a click never destroys a `.part`. */
export function canCancelTask(state, received) {
  return (state === 'awaiting' || state === 'queued') && received === 0;
}

function actionsForState(state, received) {
  // `locate` is omitted until the frozen core Command enum exposes Locate.
  switch (state) {
    case 'awaiting': return canCancelTask(state, received) ? ['confirm', 'cancel'] : ['confirm'];
    case 'queued': return canCancelTask(state, received) ? ['pause', 'cancel'] : ['pause'];
    case 'probing':
    case 'running': return ['pause'];
    case 'paused':
    case 'failed': return ['resume'];
    default: return [];
  }
}

function nonNegInt(value) {
  return typeof value === 'number' && Number.isFinite(value) && value >= 0
    ? Math.floor(value)
    : null;
}

function safeNonNegInt(value) {
  return nonNegInt(value) ?? 0;
}

/** Project a daemon TaskView or host TaskSummary into a strict privacy-safe TaskSummary. */
export function toTaskSummary(raw, ref, rev = 0) {
  const src = raw && typeof raw === 'object' ? raw : {};
  const state = normalizeState(src.state);
  const active = state === 'probing' || state === 'running' || state === 'merging';
  const total = nonNegInt(src.total);
  const received = src.received !== undefined ? safeNonNegInt(src.received) : safeNonNegInt(src.done);
  const speed = active ? (nonNegInt(src.speed) ?? nonNegInt(src.bytes_per_sec)) : null;
  const eta = active && total ? (nonNegInt(src.eta) ?? nonNegInt(src.eta_secs)) : null;
  const rawActions = Array.isArray(src.actions) ? src.actions : actionsForState(state, received);
  const lockActions = state === 'merging' || state === 'done' || state === 'unknown';
  const actions = lockActions ? [] : rawActions.filter((action) => (
    ALLOWED_ACTIONS.includes(action) && (action !== 'cancel' || canCancelTask(state, received))
  ));
  return {
    ref: String(ref || ''),
    name: sanitizeDisplayName(src.name !== undefined ? src.name : src.file_name),
    state,
    received,
    total: total && total > 0 ? total : null,
    speed,
    eta,
    actions,
    rev: safeNonNegInt(rev),
  };
}

function bucketOf(state) {
  if (state === 'awaiting') return 0;
  if (state === 'unknown' || state === 'failed') return 1;
  if (ACTIVE_STATES.has(state)) return 2;
  if (state === 'paused') return 3;
  return 4;
}

/** Orders awaiting, attention (unknown/failed), active, paused, then at most 5 recent done. */
export function orderSummaries(items) {
  if (!Array.isArray(items)) return [];
  const sorted = [...items].sort((a, b) => (
    (bucketOf(a.state) - bucketOf(b.state))
    || ((b.updatedAt || 0) - (a.updatedAt || 0))
    || String(a.ref).localeCompare(String(b.ref))
  ));
  let done = 0;
  return sorted.filter((item) => {
    if (item.state !== 'done') return true;
    done += 1;
    return done <= MAX_RECENT_DONE;
  });
}

export function badgeCounts(summaries, pageEntries = 0) {
  let awaiting = 0;
  let attention = 0;
  let active = 0;
  for (const item of Array.isArray(summaries) ? summaries : []) {
    if (item.state === 'awaiting') awaiting += 1;
    else if (item.state === 'failed' || item.state === 'unknown') attention += 1;
    else if (ACTIVE_STATES.has(item.state)) active += 1;
  }
  return { awaiting, attention, active, pageEntries: safeNonNegInt(pageEntries) };
}

/** Single badge priority: awaiting > attention > active > page > empty. */
export function computeBadge({ awaiting = 0, attention = 0, active = 0, pageEntries = 0 } = {}) {
  const fmt = (n) => (n > 99 ? '99+' : String(n));
  if (awaiting > 0) return { kind: 'awaiting', count: awaiting, text: fmt(awaiting), color: '#8C530A', titleKey: 'taskBadgeAwaiting' };
  if (attention > 0) return { kind: 'attention', count: attention, text: fmt(attention), color: '#9E2E2B', titleKey: 'taskBadgeAttention' };
  if (active > 0) return { kind: 'active', count: active, text: fmt(active), color: '#0F6256', titleKey: 'taskBadgeActive' };
  if (pageEntries > 0) return { kind: 'page', count: pageEntries, text: fmt(pageEntries), color: '#0F6256', titleKey: 'taskBadgePage' };
  return { kind: 'empty', count: 0, text: '', color: '#0F6256', titleKey: 'actionTitle' };
}

/** Only the extension's own popup/popup.html (never content scripts or welcome page) passes. */
export function isOwnPopupSender(sender, extId, extBaseUrl) {
  if (!sender || sender.id !== extId || sender.tab) return false;
  if (typeof sender.url !== 'string' || typeof extBaseUrl !== 'string') return false;
  try {
    const base = new URL(extBaseUrl);
    const url = new URL(sender.url);
    return url.origin === base.origin && url.pathname === '/popup/popup.html';
  } catch {
    return false;
  }
}

/** Strictly validate a popup task-action payload; rejects extra keys, raw ids, paths, urls, locate. */
export function validateActionRequest(message) {
  if (!message || typeof message !== 'object' || Array.isArray(message)) {
    return { ok: false, outcome: 'invalid_request' };
  }
  if (Object.keys(message).some((key) => !ALLOWED_ACTION_MSG_KEYS.has(key))) {
    return { ok: false, outcome: 'invalid_request' };
  }
  if (!isValidRef(message.ref)) return { ok: false, outcome: 'invalid_ref' };
  if (!ALLOWED_ACTIONS.includes(message.action)) return { ok: false, outcome: 'unsupported_action' };
  return { ok: true, ref: message.ref, action: message.action };
}

function isUnsupportedCommandError(message) {
  if (!message || message.reply !== 'error') return false;
  return /不支持|unsupported/i.test(String(message.error?.message || ''));
}

function revOf(item) {
  return safeNonNegInt(item.summary.rev) + 1;
}

function unknownSummary(item, rev) {
  return { ...item.summary, state: 'unknown', actions: [], rev };
}

export function createTaskStore({
  storage,
  connectNative,
  hostName = 'com.wazixuan.sluice',
  onChange = null,
  now = () => Date.now(),
  randomHex = defaultRandomHex,
  timeoutMs = HOST_TIMEOUT_MS,
} = {}) {
  let chain = Promise.resolve();
  let port = null;
  let seqCounter = 0;
  const pending = new Map();
  const activeActionRefs = new Set();
  let summariesSupported = true;
  let actionsSupported = true;
  let lastConnected = true;
  let recentReceipt = null;
  // Which question the shown state of a task answers. An answer to an earlier one may come
  // later, and must not bring an old state back.
  let questions = 0;
  const answeredBy = new Map();

  const serialize = (fn) => {
    const next = chain.then(fn, fn);
    chain = next.then(() => undefined, () => undefined);
    return next;
  };

  function closePort() {
    const activePort = port;
    port = null;
    const waiting = [...pending.values()];
    pending.clear();
    for (const entry of waiting) {
      clearTimeout(entry.timer);
      entry.resolve({ outcome: 'disconnect' });
    }
    if (activePort) {
      try { activePort.disconnect(); } catch { /* already closed */ }
    }
  }

  function ensurePort() {
    if (port) return port;
    let next;
    try { next = connectNative(hostName); } catch { return null; }
    if (!next) return null;
    next.onMessage.addListener((message) => {
      if (!message || typeof message !== 'object' || Array.isArray(message)) return;
      const waiter = pending.get(message.seq);
      if (!waiter) return;
      pending.delete(message.seq);
      clearTimeout(waiter.timer);
      waiter.resolve({ outcome: 'reply', message });
    });
    next.onDisconnect.addListener(() => {
      try { void globalThis.chrome?.runtime?.lastError; } catch { /* ignore */ }
      if (port === next) closePort();
    });
    port = next;
    return port;
  }

  function sendFrame(payload, limit = timeoutMs) {
    const active = ensurePort();
    if (!active) return Promise.resolve({ outcome: 'error' });
    seqCounter += 1;
    const seq = seqCounter;
    return new Promise((resolve) => {
      const timer = setTimeout(() => {
        pending.delete(seq);
        resolve({ outcome: 'timeout' });
      }, limit);
      pending.set(seq, { resolve, timer });
      try {
        active.postMessage({ seq, ...payload });
      } catch {
        pending.delete(seq);
        clearTimeout(timer);
        closePort();
        resolve({ outcome: 'error' });
      }
    });
  }

  async function loadProfileId(createIfMissing) {
    const stored = await storage.get([PROFILE_KEY]);
    const existing = stored && stored[PROFILE_KEY];
    if (typeof existing === 'string' && /^[a-f0-9]{32}$/.test(existing)) return existing;
    if (!createIfMissing) return null;
    const created = randomHex(16);
    await storage.set({ [PROFILE_KEY]: created });
    return created;
  }

  async function loadRawState(createProfile = false) {
    const profileId = await loadProfileId(createProfile);
    const stored = await storage.get([TASKS_STORAGE_KEY]);
    const raw = stored && stored[TASKS_STORAGE_KEY];
    const items = raw && Array.isArray(raw.items) ? raw.items : [];
    const receipt = raw && raw.recentReceipt && typeof raw.recentReceipt === 'object'
      ? raw.recentReceipt
      : null;
    return { profileId, items, receipt };
  }

  function validItemsForProfile(items, profileId) {
    if (!profileId) return [];
    return items.filter((item) => (
      item && typeof item === 'object'
      && item.profileId === profileId
      && isValidRef(item.ref)
      && Number.isInteger(item.id) && item.id >= 0
      && item.summary && typeof item.summary === 'object'
    ));
  }

  function publicOrdered(items) {
    const withTime = items.map((item) => ({ ...item.summary, updatedAt: item.updatedAt }));
    return orderSummaries(withTime).map(({ updatedAt: _u, ...summary }) => summary);
  }

  function isProtectedGuard(item) {
    return item.actionDecision === 'confirm_in_flight'
      || item.actionDecision === 'confirm_unknown'
      || item.actionDecision === 'cancel_in_flight'
      || item.actionDecision === 'cancel_unknown';
  }

  function pruneItems(items) {
    const ranked = orderSummaries(items.map((it) => ({
      ref: it.ref,
      state: isProtectedGuard(it) ? 'unknown' : it.summary.state,
      updatedAt: it.updatedAt,
    })));
    const keep = new Set(ranked.slice(0, MAX_STORED_ITEMS).map((x) => x.ref));
    return items.filter((it) => keep.has(it.ref));
  }

  async function saveItems(items, receipt = recentReceipt) {
    const pruned = pruneItems(items);
    recentReceipt = receipt || null;
    await storage.set({
      [TASKS_STORAGE_KEY]: { version: 1, items: pruned, recentReceipt },
    });
    return pruned;
  }

  function emitChange(items) {
    if (typeof onChange !== 'function') return;
    try { onChange(publicOrdered(items)); } catch { /* listener errors must not break storage */ }
  }

  async function recordCaptured({ correlation = null, id, task, outcome = null } = {}) {
    return serialize(async () => {
      const corr = typeof correlation === 'string' && correlation.length > 0 && correlation.length <= 80
        ? correlation
        : null;
      if (outcome === 'declined' || outcome === 'refused') {
        return { correlation: corr, outcome: 'refused', ref: null };
      }
      if (!Number.isInteger(id) || id < 0 || !task || typeof task !== 'object') {
        return { correlation: corr, outcome: outcome === 'accepted' ? 'accepted' : 'unknown', ref: null };
      }
      const { profileId, items } = await loadRawState(true);
      const valid = validItemsForProfile(items, profileId);
      const hasCreated = Number.isInteger(task.created_unix) && task.created_unix >= 0;
      const derivedRef = hasCreated ? deriveTaskRef(id, task.created_unix) : null;
      const existingIdx = valid.findIndex((it) => (
        (corr && it.correlation === corr)
        || (derivedRef ? it.ref === derivedRef : (it.createdUnix == null && it.id === id))
      ));
      const ts = now();
      let item;
      let reused = false;
      if (existingIdx >= 0) {
        reused = true;
        const prev = valid[existingIdx];
        item = {
          ...prev,
          id,
          createdUnix: hasCreated ? task.created_unix : (prev.createdUnix ?? null),
          summary: toTaskSummary(task, prev.ref, revOf(prev)),
          updatedAt: ts,
        };
        valid[existingIdx] = item;
      } else {
        const ref = derivedRef || ('t_' + randomHex(16));
        item = {
          ref,
          id,
          createdUnix: hasCreated ? task.created_unix : null,
          profileId,
          correlation: corr,
          summary: toTaskSummary(task, ref, 1),
          actionDecision: null,
          createdAt: ts,
          updatedAt: ts,
        };
        valid.unshift(item);
      }
      const receiptOutcome = item.summary.state === 'awaiting' ? 'awaiting' : (reused ? 'reused' : 'accepted');
      const receipt = { correlation: corr, outcome: receiptOutcome, ref: item.ref, at: ts };
      emitChange(await saveItems(valid, receipt));
      return { correlation: corr, outcome: receiptOutcome, ref: item.ref };
    });
  }

  async function capturedSummary(id) {
    if (!Number.isSafeInteger(id) || id <= 0) return null;
    return serialize(async () => {
      const { profileId, items } = await loadRawState(false);
      return validItemsForProfile(items, profileId).find((item) => item.id === id)?.summary ?? null;
    });
  }

  async function list() {
    return serialize(async () => {
      const { profileId, items } = await loadRawState(false);
      return publicOrdered(validItemsForProfile(items, profileId));
    });
  }

  async function awaitLink(ref) {
    if (!isValidRef(ref)) return null;
    const item = await serialize(async () => {
      const { profileId, items } = await loadRawState(false);
      return validItemsForProfile(items, profileId).find((row) => row.ref === ref);
    });
    if (!item || !['paused', 'failed'].includes(item.summary.state)) return null;
    const response = await sendFrame({ cmd: 'task_action', action: 'await_link', id: item.id, ref });
    const token = response.message?.session;
    if (response.message?.reply !== 'awaiting_link'
      || typeof token !== 'string' || !/^[A-Za-z0-9_-]{8,64}$/.test(token)) return null;
    return { token, summary: item.summary };
  }

  function isPollable(tasks) {
    return actionsSupported && tasks.some((t) => POLL_STATES.has(t.state));
  }

  // Two answers can overtake each other on their way to the popup; the later stamp is the
  // newer state. Taken from the clock, so that it also grows when the worker restarts.
  let lastStamp = 0;

  function viewResult(tasks, connected) {
    lastStamp = Math.max(lastStamp + 1, Date.now());
    return { stamp: lastStamp, tasks, connected, summariesSupported, actionsSupported, hasPollable: isPollable(tasks) };
  }

  async function status() {
    return serialize(async () => {
      const { profileId, items, receipt } = await loadRawState(false);
      const tasks = publicOrdered(validItemsForProfile(items, profileId));
      const fresh = receipt && typeof receipt.at === 'number'
        && now() >= receipt.at && now() - receipt.at < RECEIPT_MAX_AGE_MS;
      return { ...viewResult(tasks, lastConnected), recentReceipt: fresh ? receipt : null };
    });
  }

  async function refreshAll() {
    const snapshot = await serialize(async () => {
      const { profileId, items } = await loadRawState(false);
      const valid = validItemsForProfile(items, profileId);
      // Stamped while it holds, not after something else had its turn.
      return { items: valid, empty: valid.length ? null : viewResult([], lastConnected) };
    });
    if (snapshot.empty) return snapshot.empty;

    const targets = orderSummaries(
      snapshot.items.map((it) => ({ ...it, state: it.summary.state })),
    ).slice(0, MAX_ACTIVE_BATCH);
    const updates = new Map();
    const missing = new Set();
    const question = questions += 1;
    let connected = true;

    if (summariesSupported) {
      const res = await sendFrame({
        cmd: 'summaries',
        items: targets.map((it) => ({ id: it.id, ref: it.ref })),
      });
      if (res.outcome !== 'reply') {
        connected = false;
      } else if (res.message.reply === 'summaries' && Array.isArray(res.message.summaries)) {
        for (const s of res.message.summaries) if (s && isValidRef(s.ref)) updates.set(s.ref, s);
        for (const m of Array.isArray(res.message.missing) ? res.message.missing : []) {
          if (isValidRef(m)) missing.add(m);
        }
      } else if (isUnsupportedCommandError(res.message)) {
        summariesSupported = false;
        actionsSupported = false;
      } else {
        connected = false;
      }
    }

    if (connected && !summariesSupported) {
      // Old host: fall back to one Get per tracked task.
      for (const it of targets) {
        const res = await sendFrame({ cmd: 'get', id: it.id });
        if (res.outcome !== 'reply') {
          connected = false;
          break;
        }
        if (res.message.reply === 'task' && res.message.task) {
          updates.set(it.ref, res.message.task);
        } else if (res.message.reply === 'error' && res.message.error?.kind === 'not_found') {
          missing.add(it.ref);
        }
      }
    }

    lastConnected = connected;
    if (!connected) {
      // Read again: something may have been done while no answer came.
      return serialize(async () => {
        const { profileId, items } = await loadRawState(false);
        return viewResult(publicOrdered(validItemsForProfile(items, profileId)), false);
      });
    }

    return serialize(async () => {
      const { profileId, items } = await loadRawState(false);
      const valid = validItemsForProfile(items, profileId);
      const ts = now();
      const next = [];
      for (const item of valid) {
        if (question < (answeredBy.get(item.ref) ?? 0)) {
          next.push(item);
          continue;
        }
        if (missing.has(item.ref)) {
          answeredBy.delete(item.ref);
          continue;
        }
        const fresh = updates.get(item.ref);
        if (!fresh) {
          // A persisted in-flight action with no live result (e.g. worker restart) becomes unknown.
          if (!activeActionRefs.has(item.ref)
            && (item.actionDecision === 'confirm_in_flight' || item.actionDecision === 'cancel_in_flight')) {
            const decision = item.actionDecision === 'confirm_in_flight' ? 'confirm_unknown' : 'cancel_unknown';
            next.push({ ...item, actionDecision: decision, summary: unknownSummary(item, revOf(item)), updatedAt: ts });
          } else {
            next.push(item);
          }
          continue;
        }
        if (activeActionRefs.has(item.ref)) {
          next.push(item);
          continue;
        }
        answeredBy.set(item.ref, question);
        const rev = revOf(item);
        const projected = toTaskSummary(fresh, item.ref, rev);
        let actionDecision = item.actionDecision;
        if (actionDecision === 'confirm_in_flight' || actionDecision === 'confirm_unknown') {
          if (projected.state !== 'awaiting' && projected.state !== 'unknown') {
            actionDecision = 'confirm_done';
          } else {
            // Keep unknown visible so a lost confirm reply is never mistaken for success.
            actionDecision = 'confirm_unknown';
            projected.state = 'unknown';
            projected.actions = [];
          }
        } else if (actionDecision === 'cancel_in_flight' || actionDecision === 'cancel_unknown') {
          if (projected.state === 'done') {
            actionDecision = null;
          } else {
            actionDecision = 'cancel_unknown';
            projected.state = 'unknown';
            projected.actions = [];
          }
        }
        next.push({ ...item, summary: projected, actionDecision, updatedAt: ts });
      }
      const saved = await saveItems(next);
      emitChange(saved);
      return viewResult(publicOrdered(saved), true);
    });
  }

  // Validates an action against the stored summary; returns the item to send or an error result.
  async function prepareAction(valid, idx, action) {
    const item = valid[idx];
    const state = item.summary.state;
    const fail = (outcome) => ({ error: { ok: false, outcome, summary: item.summary } });
    if (action === 'confirm') {
      if (['confirm_in_flight', 'confirm_done', 'confirm_unknown'].includes(item.actionDecision)) {
        return fail('duplicate');
      }
      if (state !== 'awaiting') return fail(state === 'done' ? 'already_done' : 'stale');
      valid[idx] = { ...item, actionDecision: 'confirm_in_flight', updatedAt: now() };
    } else if (action === 'cancel') {
      if (['cancel_in_flight', 'cancel_done', 'cancel_unknown'].includes(item.actionDecision)) {
        return fail('duplicate');
      }
      if (state === 'done') return fail('already_done');
      if (!canCancelTask(state, item.summary.received)) return fail('not_allowed');
      valid[idx] = { ...item, actionDecision: 'cancel_in_flight', updatedAt: now() };
    } else if (action === 'pause') {
      if (state === 'done') return fail('already_done');
      if (state === 'paused') return fail('unchanged');
      if (state !== 'queued' && state !== 'probing' && state !== 'running') return fail('not_allowed');
      return { item };
    } else if (action === 'resume') {
      if (state === 'done') return fail('already_done');
      if (state === 'queued' || state === 'probing' || state === 'running') return fail('unchanged');
      if (state !== 'paused' && state !== 'failed') return fail('not_allowed');
      return { item };
    } else {
      return fail('unsupported_action');
    }
    await saveItems(valid);
    return { item: valid[idx] };
  }

  async function runAction(message) {
    const check = validateActionRequest(message);
    if (!check.ok) return { ok: false, outcome: check.outcome };
    const { ref, action } = check;

    const prepared = await serialize(async () => {
      const { profileId, items } = await loadRawState(false);
      const valid = validItemsForProfile(items, profileId);
      const idx = valid.findIndex((it) => it.ref === ref);
      if (idx < 0) return { error: { ok: false, outcome: 'invalid_ref' } };
      return prepareAction(valid, idx, action);
    });
    if (prepared.error) return prepared.error;
    const { item } = prepared;
    activeActionRefs.add(item.ref);
    const question = questions += 1;

    try {
      const res = await sendFrame({ cmd: 'task_action', id: item.id, ref: item.ref, action });

      return await serialize(async () => {
        const { profileId, items } = await loadRawState(false);
        const valid = validItemsForProfile(items, profileId);
        const idx = valid.findIndex((it) => it.ref === ref);
        if (idx < 0) return { ok: false, outcome: 'invalid_ref' };
        const current = valid[idx];
        const ts = now();
        const rev = revOf(current);
        const newest = question > (answeredBy.get(ref) ?? 0);
        if (newest) answeredBy.set(ref, question);
        const guard = action === 'confirm' ? 'confirm' : 'cancel';

        const markUnknown = async (decision, outcome) => {
          const summary = unknownSummary(current, rev);
          valid[idx] = { ...current, actionDecision: decision, summary, updatedAt: ts };
          emitChange(await saveItems(valid));
          return { ok: false, outcome, summary };
        };

        if (res.outcome !== 'reply') {
          lastConnected = false;
          if (action === 'confirm' || action === 'cancel') {
            return markUnknown(guard + '_unknown', 'unknown');
          }
          return { ok: false, outcome: 'unreachable', summary: current.summary };
        }

        lastConnected = true;
        const msg = res.message;
        if (isUnsupportedCommandError(msg)) {
          actionsSupported = false;
          valid[idx] = { ...current, actionDecision: null, updatedAt: ts };
          await saveItems(valid);
          return { ok: false, outcome: 'unsupported', summary: current.summary };
        }
        if (msg.reply === 'task_action' && msg.outcome === 'canceled' && action === 'cancel') {
          valid.splice(idx, 1);
          emitChange(await saveItems(valid));
          return { ok: true, outcome: 'canceled', ref };
        }
        if (msg.reply === 'task_action' && msg.outcome === 'stale') {
          const decision = action === 'confirm' || action === 'cancel'
            ? guard + '_done'
            : current.actionDecision;
          const summary = unknownSummary(current, rev);
          valid[idx] = { ...current, actionDecision: decision, summary, updatedAt: ts };
          emitChange(await saveItems(valid));
          return { ok: false, outcome: 'stale', summary };
        }
        if (msg.reply === 'summary' && msg.summary) {
          const nextSummary = newest ? toTaskSummary(msg.summary, ref, rev) : current.summary;
          let actionDecision = current.actionDecision;
          if (action === 'confirm' && ['ok', 'stale', 'already_done'].includes(msg.outcome)) {
            actionDecision = 'confirm_done';
          } else if (action === 'cancel' && (msg.outcome === 'already_done' || msg.outcome === 'not_allowed')) {
            actionDecision = null;
          }
          valid[idx] = { ...current, summary: nextSummary, actionDecision, updatedAt: ts };
          emitChange(await saveItems(valid));
          return { ok: msg.outcome === 'ok', outcome: msg.outcome || 'ok', summary: nextSummary };
        }
        if (action === 'confirm' || action === 'cancel') {
          return markUnknown(guard + '_unknown', 'unknown');
        }
        return { ok: false, outcome: 'error', summary: current.summary };
      });
    } finally {
      activeActionRefs.delete(item.ref);
    }
  }

  async function openDesktop() {
    const res = await sendFrame({ cmd: 'show_window' }, OPEN_TIMEOUT_MS);
    return { ok: res.outcome === 'reply' && res.message?.reply === 'ok' };
  }

  async function clear() {
    closePort();
    recentReceipt = null;
    summariesSupported = true;
    actionsSupported = true;
    lastConnected = true;
    return serialize(async () => {
      await storage.remove([TASKS_STORAGE_KEY, PROFILE_KEY]);
    });
  }

  return {
    recordCaptured,
    capturedSummary,
    awaitLink,
    list,
    status,
    refreshAll,
    runAction,
    openDesktop,
    closePort,
    clear,
  };
}

// Focus-free download feedback routing for the MV3 service worker.
// Decides by mode (standard, quiet, silent), dedupes receipts across restarts,
// routes notices only to the originating tab/document, and falls back to the
// toolbar badge. Never starts, stops, cancels, or repeats a download.

import { formatBytes } from '../lib/format.js';

export const DEFAULT_MODE = 'standard';
export const FEEDBACK_TTL_MS = 3000;
export const MERGE_WINDOW_MS = 1500;

const MODES = new Set(['standard', 'quiet', 'silent']);
const OUTCOMES = new Set(['accepted', 'awaiting', 'reused', 'refused', 'unknown']);
const STATE_LABELS = {
  awaiting: ['feedbackAwaiting', 'Waiting for confirmation'],
  queued: ['feedbackQueued', 'Queued'],
  probing: ['feedbackProbing', 'Checking file'],
  running: ['feedbackRunning', 'Downloading'],
  merging: ['feedbackMerging', 'Merging'],
  paused: ['feedbackPaused', 'Paused'],
  done: ['feedbackDone', 'Done'],
  failed: ['feedbackFailed', 'Failed'],
  unknown: ['feedbackUnknown', 'Status unknown'],
};
const OUTCOME_TITLES = {
  accepted: ['feedbackAccepted', 'Added to Sluice'],
  awaiting: ['feedbackAwaiting', 'Waiting for confirmation'],
  reused: ['feedbackReused', 'Already in Sluice'],
  refused: ['feedbackRefused', 'Chrome will download this instead'],
  unknown: ['feedbackUnknown', 'Status unknown'],
};

const MODE_KEY = 'feedbackMode';
const SEEN_KEY = 'feedbackSeen';
const AWAITING_KEY = 'feedbackAwaiting';
const MAX_ITEMS = 500;
const MAX_NAME_LEN = 40;

const WIN_PATH_RE = /^[a-z]:[\\/]/i;
const URL_SCHEME_RE = /^(?:[a-z][a-z0-9+.-]*:|\/\/)/i;
const INLINE_URL_RE = /[a-z][a-z0-9+.-]*:\/\//i;
const UNSAFE_CHARS_RE = /[\u0000-\u001f\u007f\u200e\u200f\u202a-\u202e\u2066-\u2069\ufeff]/g;

const trimmed = (v) => (typeof v === 'string' && v.trim() ? v.trim() : null);
const finiteNum = (v, min, floor = false) => {
  if (typeof v !== 'number' || !Number.isFinite(v) || v < min) return null;
  return floor ? Math.floor(v) : v;
};
const labelOf = (table, key, getMessage) => {
  const [msgKey, fallback] = table[key] || table.unknown;
  return getMessage(msgKey, fallback);
};

export function normalizeMode(value) {
  return typeof value === 'string' && MODES.has(value) ? value : DEFAULT_MODE;
}

export function normalizeOutcome(value) {
  return typeof value === 'string' && OUTCOMES.has(value) ? value : 'unknown';
}

function mapCaptureResult(result) {
  if (!result || typeof result !== 'object') return { outcome: 'unknown', ref: null };
  const msg = result.message && typeof result.message === 'object' ? result.message : null;
  const task = msg && msg.task && typeof msg.task === 'object' ? msg.task : null;
  const ref = trimmed(result.ref ?? task?.id ?? msg?.id);
  const state = typeof task?.state === 'string' ? task.state : '';
  if (result.outcome === 'accept' || result.outcome === 'accepted') {
    if (state === 'awaiting' || state === 'awaiting_confirm' || msg?.awaiting === true) return { outcome: 'awaiting', ref };
    if (msg?.reused === true) return { outcome: 'reused', ref };
    return { outcome: 'accepted', ref };
  }
  if (result.outcome === 'awaiting' || result.outcome === 'reused') return { outcome: result.outcome, ref };
  if (result.outcome === 'decline' || result.outcome === 'declined' || result.outcome === 'refused') {
    return { outcome: 'refused', ref: null };
  }
  return { outcome: 'unknown', ref: null };
}

export function sanitizeDisplayName(raw, fallback = '', maxLen = MAX_NAME_LEN) {
  const limit = Number.isFinite(maxLen) && maxLen >= 8 ? Math.floor(maxLen) : MAX_NAME_LEN;
  if (typeof raw !== 'string') return fallback;
  const cleaned = raw.replace(UNSAFE_CHARS_RE, '').trim();
  if (!cleaned || INLINE_URL_RE.test(cleaned) || (!WIN_PATH_RE.test(cleaned) && URL_SCHEME_RE.test(cleaned))) {
    return fallback;
  }
  if (/[\\/]+$/.test(cleaned)) return fallback;
  const parts = cleaned.split(/[\\/]+/).filter(Boolean);
  let base = parts.length > 0 ? parts[parts.length - 1] : cleaned;
  const qIdx = base.search(/[?#]/);
  if (qIdx >= 0) base = base.slice(0, qIdx);
  base = base.trim();
  if (!base || URL_SCHEME_RE.test(base)) return fallback;
  if (base.length <= limit) return base;
  const dot = base.lastIndexOf('.');
  if (dot > 0 && dot < base.length - 1) {
    const ext = base.slice(dot);
    if (ext.length <= 12 && limit > ext.length + 2) return `${base.slice(0, limit - ext.length - 1)}\u2026${ext}`;
  }
  return `${base.slice(0, Math.max(1, limit - 1))}\u2026`;
}

export function sanitizeSummary(raw, fallbackName = '') {
  const input = raw && typeof raw === 'object' ? raw : {};
  const state = typeof input.state === 'string' && input.state in STATE_LABELS ? input.state : 'unknown';
  return {
    ref: trimmed(input.ref),
    name: sanitizeDisplayName(input.name, fallbackName),
    state,
    received: finiteNum(input.received, 0) ?? 0,
    total: finiteNum(input.total, Number.MIN_VALUE),
    speed: finiteNum(input.speed, Number.MIN_VALUE),
    eta: finiteNum(input.eta, 0),
    rev: finiteNum(input.rev, 0, true) ?? 0,
  };
}

/** Formats only real task numbers. Never invents a speed or percentage. */
export function formatProgressText(summary, getMessage = (_k, f) => f || '') {
  const s = sanitizeSummary(summary);
  const label = labelOf(STATE_LABELS, s.state, getMessage);
  if (s.state !== 'running') return label;
  const parts = [label];
  if (s.speed !== null) parts.push(`${formatBytes(s.speed)}/s`);
  if (s.total !== null) {
    parts.push(`${Math.min(100, Math.max(0, Math.floor((s.received / s.total) * 100)))}%`);
  } else if (s.speed === null && s.received > 0) {
    parts.push(formatBytes(s.received));
  }
  return parts.join(' \u00b7 ');
}

function isRestrictedUrl(url) {
  if (typeof url !== 'string' || !url) return true;
  try {
    const { protocol, hostname, pathname } = new URL(url);
    return (protocol !== 'http:' && protocol !== 'https:')
      || hostname === 'chromewebstore.google.com'
      || (hostname === 'chrome.google.com' && pathname.startsWith('/webstore'));
  } catch {
    return true;
  }
}

function outcomeDetail(outcome, summary, getMessage) {
  if (outcome === 'awaiting') {
    return getMessage('feedbackAwaitingHint', 'Confirm or cancel it in the Sluice window or the toolbar');
  }
  if (outcome === 'unknown') {
    return getMessage('feedbackUnknownHint', 'It may or may not have started. Check Sluice in the toolbar');
  }
  if (outcome === 'refused' || !summary || summary.state === 'unknown') return '';
  return formatProgressText(summary, getMessage);
}

function createSessionSet(session, key, maxSize = 0) {
  const values = new Set();
  let loaded = false;
  return {
    values,
    async load() {
      if (loaded || !session) return;
      try {
        const stored = await session.get(key);
        loaded = true;
        const list = stored && stored[key];
        if (Array.isArray(list)) {
          for (const item of list) if (typeof item === 'string' && item) values.add(item);
        }
      } catch {
        // retry on the next call rather than permanently disabling dedupe
      }
    },
    async save() {
      if (!session || !loaded) return;
      const list = maxSize > 0 ? [...values].slice(-maxSize) : [...values];
      if (maxSize > 0 && values.size > maxSize) {
        values.clear();
        for (const item of list) values.add(item);
      }
      try { await session.set({ [key]: list }); } catch { /* best effort */ }
    },
  };
}

export function createFeedbackRouter(options = {}) {
  const { session, local } = options;
  const now = typeof options.now === 'function' ? options.now : () => Date.now();
  const setTimer = typeof options.setTimer === 'function' ? options.setTimer : (fn, ms) => setTimeout(fn, ms);
  const clearTimer = typeof options.clearTimer === 'function' ? options.clearTimer : (id) => clearTimeout(id);
  const sendToDocument = typeof options.sendToDocument === 'function' ? options.sendToDocument : async () => false;
  const setBadge = typeof options.setBadge === 'function' ? options.setBadge : async () => {};
  const getMessage = typeof options.getMessage === 'function' ? options.getMessage : (_k, f) => f || '';
  const isAllowed = typeof options.isAllowed === 'function' ? options.isAllowed : async () => false;
  const desktopQuietSupported = typeof options.desktopQuietSupported === 'function' ? options.desktopQuietSupported : () => false;

  const origins = new Map();
  const tabGen = new Map();
  const batches = new Map();
  const seen = createSessionSet(session, SEEN_KEY, MAX_ITEMS);
  const awaiting = createSessionSet(session, AWAITING_KEY);
  let revSeq = 0;
  let chain = Promise.resolve();

  const serialize = (fn) => {
    const next = chain.then(fn, fn);
    chain = next.then(() => undefined, () => undefined);
    return next;
  };
  const checkAllowed = async () => {
    try { return (await isAllowed()) === true; } catch { return false; }
  };
  const batchKey = (tabId, documentId) => `${tabId}:${documentId}`;
  const safeBadge = async (payload) => {
    try { await setBadge(payload); return true; } catch { return false; }
  };
  const clearBatch = (key) => {
    const batch = batches.get(key);
    if (!batch) return;
    if (batch.timerId !== null) {
      try { clearTimer(batch.timerId); } catch { /* ignore */ }
    }
    batches.delete(key);
  };
  const badgeForOutcome = (tabId, outcome) => (outcome === 'awaiting'
    ? {
      tabId: -1,
      text: String(Math.max(1, awaiting.values.size)),
      title: getMessage('feedbackAwaitingBadge', 'Sluice: waiting for confirmation'),
      kind: 'awaiting',
    }
    : {
      tabId,
      text: '\u2022',
      title: getMessage('feedbackBadgeNotice', 'Sluice: download updated'),
      kind: outcome,
    });
  const fallbackBadge = async (tabId, outcome) => {
    const ok = await safeBadge(badgeForOutcome(tabId, outcome));
    return ok
      ? { shown: false, duplicate: false, channel: 'badge', outcome }
      : { shown: false, duplicate: false, channel: 'none', outcome, error: 'feedback_failed' };
  };

  async function getMode() {
    if (!local) return DEFAULT_MODE;
    try { return normalizeMode((await local.get(MODE_KEY))?.[MODE_KEY]); } catch { return DEFAULT_MODE; }
  }

  async function setMode(mode) {
    const normalized = normalizeMode(mode);
    if (local) {
      try { await local.set({ [MODE_KEY]: normalized }); } catch { /* best effort */ }
    }
    return normalized;
  }

  function registerOrigin(info) {
    if (!info || typeof info !== 'object' || info.incognito === true) return false;
    const correlation = trimmed(info.correlation);
    const tabId = Number.isInteger(info.tabId) && info.tabId >= 0 ? info.tabId : -1;
    const documentId = trimmed(info.documentId);
    const frameId = Number.isInteger(info.frameId) && info.frameId >= 0 ? info.frameId : 0;
    if (!correlation || tabId < 0 || !documentId) return false;
    if (origins.size >= MAX_ITEMS) origins.delete(origins.keys().next().value);
    origins.set(correlation, { tabId, documentId, frameId, restricted: isRestrictedUrl(info.url) });
    return true;
  }

  function onTabReset(tabId) {
    tabGen.set(tabId, (tabGen.get(tabId) || 0) + 1);
    for (const [corr, origin] of origins.entries()) {
      if (origin.tabId === tabId) origins.delete(corr);
    }
    const prefix = `${tabId}:`;
    for (const key of [...batches.keys()]) {
      if (key.startsWith(prefix)) clearBatch(key);
    }
  }

  async function updateTaskSummary(rawSummary) {
    try {
      if (!(await checkAllowed())) return { awaitingCount: 0 };
      const summary = sanitizeSummary(rawSummary);
      if (!summary.ref) return { awaitingCount: awaiting.values.size };
      await awaiting.load();
      if (summary.state === 'awaiting' && !awaiting.values.has(summary.ref)) {
        awaiting.values.add(summary.ref);
        await awaiting.save();
        await safeBadge({
          tabId: -1,
          text: String(awaiting.values.size),
          title: getMessage('feedbackAwaitingBadge', 'Sluice: waiting for confirmation'),
          kind: 'awaiting',
        });
      } else if (summary.state !== 'awaiting' && awaiting.values.delete(summary.ref)) {
        await awaiting.save();
        const left = awaiting.values.size;
        await safeBadge({
          tabId: -1,
          text: left > 0 ? String(left) : '',
          title: left > 0 ? getMessage('feedbackAwaitingBadge', 'Sluice: waiting for confirmation') : '',
          kind: left > 0 ? 'awaiting' : 'clear',
        });
      }
      return { awaitingCount: awaiting.values.size };
    } catch {
      return { awaitingCount: awaiting.values.size };
    }
  }

  function emitReceipt(receipt, rawSummary = null) {
    return serialize(async () => {
      try {
        const correlation = trimmed(receipt?.correlation);
        if (!correlation) return { shown: false, duplicate: false, channel: 'none', outcome: 'unknown' };
        if (!(await checkAllowed())) {
          origins.delete(correlation);
          return { shown: false, duplicate: false, channel: 'none', reason: 'no_consent' };
        }
        await seen.load();
        if (seen.values.has(correlation)) {
          origins.delete(correlation);
          return { shown: false, duplicate: true, channel: 'none' };
        }
        seen.values.add(correlation);
        await seen.save();

        const outcome = normalizeOutcome(receipt.outcome);
        const origin = origins.get(correlation) || null;
        const originGen = origin ? (tabGen.get(origin.tabId) || 0) : -1;
        origins.delete(correlation);
        const receiptDoc = trimmed(receipt.documentId);
        const docMismatch = !!(origin && receiptDoc && receiptDoc !== origin.documentId);

        await awaiting.load();
        if (outcome === 'awaiting') {
          awaiting.values.add(trimmed(receipt.ref) ?? correlation);
          await awaiting.save();
        }

        const mode = await getMode();
        if (!(await checkAllowed())) {
          return { shown: false, duplicate: false, channel: 'none', reason: 'no_consent' };
        }
        const targetTabId = origin ? origin.tabId : -1;

        if (mode === 'standard') {
          if (outcome === 'awaiting') await safeBadge(badgeForOutcome(targetTabId, 'awaiting'));
          return { shown: false, duplicate: false, channel: 'desktop', outcome };
        }
        if (mode === 'silent') return fallbackBadge(targetTabId, outcome);

        const tabResetDuringAwait = !!(origin && (tabGen.get(origin.tabId) || 0) !== originGen);
        if (!origin || origin.restricted || docMismatch || tabResetDuringAwait) {
          return fallbackBadge(targetTabId, outcome);
        }

        const summary = (outcome === 'refused' || outcome === 'unknown' || !rawSummary)
          ? null
          : sanitizeSummary(rawSummary, '');
        const mergeable = outcome === 'accepted' || outcome === 'reused';
        const key = batchKey(origin.tabId, origin.documentId);
        const currentTime = now();
        let batch = mergeable ? batches.get(key) : null;
        if (batch && currentTime > batch.expiresAt) {
          clearBatch(key);
          batch = null;
        }
        let count = 1;
        let batchId = correlation;
        if (mergeable) {
          if (batch) {
            batch.count += 1;
            batch.expiresAt = currentTime + MERGE_WINDOW_MS;
            try { clearTimer(batch.timerId); } catch { /* ignore */ }
            batch.timerId = setTimer(() => clearBatch(key), MERGE_WINDOW_MS);
            count = batch.count;
            batchId = batch.batchId;
          } else {
            const timerId = setTimer(() => clearBatch(key), MERGE_WINDOW_MS);
            batch = { batchId: correlation, count: 1, expiresAt: currentTime + MERGE_WINDOW_MS, timerId };
            batches.set(key, batch);
          }
        }

        const title = count > 1
          ? String(getMessage('feedbackAddedCount', 'Added $COUNT$ downloads')).replace(/\$COUNT\$|\$1/, String(count))
          : labelOf(OUTCOME_TITLES, outcome, getMessage);
        const notice = {
          type: 'feedbackNotice',
          correlation,
          batchId,
          rev: (revSeq += 1),
          count,
          outcome,
          title,
          detail: count > 1 ? '' : outcomeDetail(outcome, summary, getMessage),
          name: (count > 1 || outcome === 'refused' || outcome === 'unknown' || !summary) ? '' : summary.name,
          desktopMayShow: desktopQuietSupported() !== true,
          ttlMs: FEEDBACK_TTL_MS,
        };

        let sentOk = false;
        try {
          sentOk = (await sendToDocument(
            { tabId: origin.tabId, documentId: origin.documentId, frameId: origin.frameId },
            notice,
          )) !== false;
        } catch {
          sentOk = false;
        }
        if (!sentOk) return fallbackBadge(origin.tabId, outcome);
        if (outcome === 'awaiting') await safeBadge(badgeForOutcome(origin.tabId, 'awaiting'));
        return { shown: true, duplicate: false, channel: 'page', outcome };
      } catch {
        return { shown: false, duplicate: false, channel: 'none', error: 'feedback_failed' };
      }
    });
  }

  async function handleModeMessage(message, { ownPage = false } = {}) {
    if (message?.type === 'getFeedbackMode') {
      return { mode: await getMode(), desktopQuietSupported: desktopQuietSupported() === true };
    }
    if (message?.type === 'setFeedbackMode') {
      if (!ownPage) return { mode: await getMode(), ok: false };
      return { mode: await setMode(message.mode), ok: true, desktopQuietSupported: desktopQuietSupported() === true };
    }
    return { mode: await getMode() };
  }

  async function recordCapture(origin, captureResult, rawSummary = null) {
    if (origin?.incognito === true) return { shown: false, duplicate: false, channel: 'none', reason: 'incognito' };
    if (!(await checkAllowed())) return { shown: false, duplicate: false, channel: 'none', reason: 'no_consent' };
    const correlation = trimmed(origin?.correlation);
    if (!correlation) return { shown: false, duplicate: false, channel: 'none', outcome: 'unknown' };
    registerOrigin({ ...origin, correlation });
    const mapped = mapCaptureResult(captureResult);
    return emitReceipt({ correlation, documentId: origin.documentId, outcome: mapped.outcome, ref: mapped.ref }, rawSummary);
  }

  async function revokeConsent() {
    const seenTargets = new Set();
    const targets = [];
    for (const origin of origins.values()) {
      const key = batchKey(origin.tabId, origin.documentId);
      if (!seenTargets.has(key)) {
        seenTargets.add(key);
        targets.push({ tabId: origin.tabId, documentId: origin.documentId, frameId: origin.frameId });
      }
    }
    origins.clear();
    for (const key of [...batches.keys()]) clearBatch(key);
    awaiting.values.clear();
    await awaiting.save();
    await safeBadge({ tabId: -1, text: '', title: '', kind: 'clear' });
    await Promise.all(targets.map(async (target) => {
      try { await sendToDocument(target, { type: 'feedbackClear' }); } catch { /* tab may be closed */ }
    }));
  }

  return {
    getMode,
    setMode,
    registerOrigin,
    onTabReset,
    onTabClosed: onTabReset,
    emitReceipt,
    recordCapture,
    revokeConsent,
    updateTaskSummary,
    awaitingCount: () => awaiting.values.size,
    handleModeMessage,
  };
}

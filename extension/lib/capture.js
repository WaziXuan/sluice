// Pure capture rules: should the browser download be handed to sluice-host?
// No chrome.* APIs so every branch runs under `node --test`.

import { extensionOf, fileNameFromUrl } from './sniff.js';
import { buildSiteDecision } from './sites.js';

export const HOST_NAME = 'com.wazixuan.sluice';
export const PROTOCOL_VERSION = 1;
export const CAPTURE_TIMEOUT_MS = 3000;
/** On top of it when Sluice has to be started first; the host gives it 5 s. */
export const START_TIMEOUT_MS = 4000;
// How long an Alt+click reported by the content script keeps suppressing capture.
export const ALT_SKIP_MS = 1500;

export function schemeOf(url) {
  if (typeof url !== 'string') return '';
  const match = /^([a-zA-Z][a-zA-Z0-9+.-]*):/.exec(url.trim());
  return match ? match[1].toLowerCase() : '';
}

function skip(reason) {
  return { take: false, reason };
}

/**
 * Decide whether a `chrome.downloads.DownloadItem` may be captured.
 * Anything uncertain returns `take: false` so the browser keeps the download.
 */
export function decideCapture(item, ctx = {}) {
  if (!item || typeof item.url !== 'string' || item.url.trim() === '') return skip('no-url');
  const url = item.url.trim();
  const scheme = schemeOf(url);
  if (scheme === 'blob') return skip('blob');
  if (scheme === 'data') return skip('data');
  if (scheme !== 'http' && scheme !== 'https') return skip('scheme');
  try {
    void new URL(url);
  } catch {
    return skip('invalid-url');
  }
  // Downloads started by any extension (including Sluice itself after a fallback).
  if (item.byExtensionId) return skip('extension');
  if (ctx.incognito === true || item.incognito === true) return skip('incognito');
  // POST bodies cannot be replayed by the backend; anything but GET stays in Chrome.
  if (typeof item.method === 'string' && item.method !== '' && item.method.toUpperCase() !== 'GET') {
    return skip('method');
  }
  // A form POST seen on this URL just before the download: Chrome does not
  // always report `method`, so the webRequest observation stands in for it.
  if (ctx.postRequest === true) return skip('post');
  if (ctx.altHeld === true) return skip('alt');
  if (typeof item.state === 'string' && item.state !== '' && item.state !== 'in_progress') {
    return skip('state');
  }
  return { take: true, reason: 'ok' };
}

/**
 * The site-rule landing for one automatic capture.
 *
 * Decision order: authorization and safety limits (already checked by
 * `decideCapture`) -> Alt one-time bypass -> global off or temporary pause ->
 * site deny -> size/type filters (backend, by explicit:false) -> site or
 * global mode. `ctx.siteDecision` may carry a precomputed SiteDecision.
 * Returns { take, reason, decision }.
 */
export function autoDecision(ctx = {}) {
  const { altHeld, consent, sitePolicy, originSite, globalMode, overrideSupported, now } = ctx || {};
  const decision = ctx && ctx.siteDecision && typeof ctx.siteDecision === 'object'
    ? ctx.siteDecision
    : buildSiteDecision(sitePolicy || {}, originSite || '', {
      consent: consent !== false,
      globalMode: globalMode || 'ask',
      overrideSupported: overrideSupported === true,
      now: typeof now === 'number' ? now : Date.now(),
    });
  // Alt one-time bypass: this click stays in Chrome.
  if (altHeld === true) return { take: false, reason: 'alt', decision };
  // The extension never even asks the host without consent.
  if (decision.bypassReason === 'no-consent') return { take: false, reason: 'no-consent', decision };
  // Temporary pause: global, local, immediate.
  if (decision.ruleSource === 'temporary-pause') return { take: false, reason: 'pause', decision };
  // Site deny: leave to Chrome without a round trip.
  if (decision.bypassReason === 'site-browser') {
    return { take: false, reason: 'site-browser', decision };
  }
  // Unknown origin while a site deny rule exists: never guess the site.
  if (decision.bypassReason === 'origin-unknown-restricted') {
    return { take: false, reason: 'origin-unknown-restricted', decision };
  }
  // Everything else (global mode, size/type filters, duplicate handling) is the
  // manager's final call: the capture goes out with explicit:false and the
  // manager declines what its policy refuses. Deferring instead of caching the
  // hello mode means a mode changed in the desktop app cannot be missed.
  return { take: true, reason: 'ok', decision };
}

export function buildHeaders({ cookie, referrer, userAgent } = {}) {
  const headers = [];
  const add = (name, value) => {
    if (typeof value === 'string' && value.trim() !== '') headers.push([name, value]);
  };
  add('Cookie', cookie);
  add('Referer', referrer);
  add('User-Agent', userAgent);
  return headers;
}

function baseName(path) {
  if (typeof path !== 'string') return '';
  const parts = path.split(/[\\/]/);
  return parts[parts.length - 1] || '';
}

/** `Capture::kind` is `TaskKind` (`http` / `hls`); anything else is left to the probe. */
function taskKind(value, url) {
  if (value === 'hls' || value === 'http') return value;
  if (value !== undefined && value !== null) return null;
  return extensionOf(url) === 'm3u8' ? 'hls' : null;
}

/** Build the `Capture` payload of `Command::Capture` (`protocol.rs`). */
export function buildCapture(item, ctx = {}) {
  const url = typeof item.url === 'string' ? item.url : '';
  const kind = taskKind(ctx.kind, url);
  let size = null;
  if (typeof ctx.size === 'number' && Number.isFinite(ctx.size) && ctx.size >= 0) {
    size = Math.floor(ctx.size);
  } else if (typeof item.totalBytes === 'number' && Number.isFinite(item.totalBytes) && item.totalBytes > 0) {
    size = Math.floor(item.totalBytes);
  }
  const fileName = ctx.fileName
    || baseName(item.filename)
    || fileNameFromUrl(url)
    || null;
  const pageTitle = typeof ctx.pageTitle === 'string' && ctx.pageTitle !== '' ? ctx.pageTitle : null;
  return {
    request: { url, headers: buildHeaders(ctx) },
    kind,
    file_name: fileName,
    size,
    page_title: pageTitle,
    explicit: ctx.explicit === true,
  };
}

/**
 * Interpret one message from sluice-host.
 * `accept` only for `Reply::Ok` / `Reply::Task`; everything else keeps the browser download.
 */
export function hostReplyOutcome(message, correlation) {
  if (!message || typeof message !== 'object' || Array.isArray(message)) return 'invalid';
  if (message.type === 'event' || (message.event && message.reply === undefined)) return 'ignore';
  if (message.type !== undefined && message.type !== 'reply') return 'invalid';
  if (correlation && message.reply !== 'capture_result' && message.reply !== 'error') return 'invalid';
  switch (message.reply) {
    case 'ok':
    case 'task':
      return 'accept';
    case 'declined':
      return 'decline';
    case 'capture_result':
      if (!correlation || message.correlation !== correlation) return 'invalid';
      if (message.disposition === 'declined') return 'decline';
      if (message.disposition === 'unknown') return 'unknown';
      if (message.disposition === 'possible_duplicate' && message.task == null
        && Number.isSafeInteger(message.candidate) && message.candidate > 0) return 'candidate';
      if (['accepted', 'pending_confirm', 'reused', 'possible_duplicate'].includes(message.disposition)
        && Number.isSafeInteger(message.task?.id) && message.task.id > 0) return 'accept';
      return 'invalid';
    case 'error':
      return 'error';
    case 'hello':
    case 'probe':
    case 'tasks':
    case 'settings':
      return 'other';
    default:
      return 'invalid';
  }
}

/** Only an explicit accept from the backend allows cancelling the browser download. */
export function shouldCancelBrowserDownload(outcome) {
  return outcome === 'accept';
}

/**
 * The whole capture flow with injected I/O, so tests can prove that a timeout,
 * a disconnect, Declined or an error never cancels the browser download.
 */
export async function runCapture(item, ctx, io) {
  const first = decideCapture(item, ctx);
  if (!first.take) return { taken: false, reason: first.reason, canceled: false };

  let rich = ctx;
  if (io && typeof io.enrich === 'function') {
    try {
      const extra = await io.enrich(item, ctx);
      if (extra && typeof extra === 'object') rich = { ...ctx, ...extra };
    } catch {
      rich = ctx;
    }
  }

  const second = decideCapture(item, rich);
  if (!second.take) return { taken: false, reason: second.reason, canceled: false };

  let outcome;
  try {
    outcome = await io.send(buildCapture(item, rich));
  } catch {
    outcome = 'error';
  }
  if (!shouldCancelBrowserDownload(outcome)) {
    return { taken: false, reason: outcome, canceled: false };
  }
  try {
    await io.cancel(item.id);
  } catch {
    return { taken: true, reason: 'accept', canceled: false };
  }
  return { taken: true, reason: 'accept', canceled: true };
}

// Files Chrome never opens as a page, unlike PDF and media.
export function directFile(value) {
  try {
    const url = new URL(value);
    return /^https?:$/.test(url.protocol) && !url.username && !url.password && !url.hash
      && /\.(?:iso|zip|7z|rar|tar|gz|bz2|xz|zst|dmg|deb|rpm|msi|exe|apk)$/i.test(url.pathname);
  } catch {
    return false;
  }
}

export function attachment(details) {
  if (!['http', 'https'].includes(schemeOf(details.url))
    || details.tabId < 0 || details.method !== 'GET' || details.statusCode !== 200
    || !['main_frame', 'sub_frame', 'other'].includes(details.type)) return false;
  const header = (key) => (details.responseHeaders || [])
    .find((h) => h.name.toLowerCase() === key)?.value || '';
  return /^attachment\b/i.test(header('content-disposition'))
    || (directFile(details.url) && /^application\//i.test(header('content-type')));
}

export async function cancelAccepted(api, id) {
  if (!Number.isInteger(id) || id < 0) throw new Error('Missing browser download id');
  await api.cancel(id);
  // Chrome does not object when the file is already complete; then nothing was cancelled.
  const [current] = await Promise.resolve(api.search?.({ id })).catch(() => null) ?? [];
  if (current?.state === 'complete') throw new Error('Browser download finished first');
  // erase only affects history. Never touch a completed file or a failed transfer.
  try {
    await api.erase({ id, state: 'interrupted', error: 'USER_CANCELED' });
  } catch {
    // Browser cancellation already succeeded.
  }
}

/**
 * Chrome finishes a file only when it knows its name, and asks for the name. Holding that
 * answer back keeps a small file from arriving in Chrome while Sluice takes it as well.
 * Every wait ends: with the handover, or after `limit`. Should the worker be stopped
 * meanwhile, Chrome goes on by itself after 15 seconds.
 */
export function createHandovers(limit = 8000) {
  const running = new Map();
  return {
    busy: () => running.size > 0,
    begin(id, work) {
      running.set(id, work);
      const end = () => { if (running.get(id) === work) running.delete(id); };
      work.then(end, end);
    },
    over(id) {
      const work = running.get(id);
      if (!work) return Promise.resolve();
      return new Promise((done) => {
        const timer = setTimeout(done, limit);
        const end = () => { clearTimeout(timer); done(); };
        work.then(end, end);
      });
    },
  };
}

// Chrome exposes a profile-wide switch, not a per-item one. Only borrow it
// briefly around an attachment response. A worker restart restores it as well.
export function quietWindow(setEnabled, ttl = 1200) {
  const leases = new Set();
  let deadline;
  let retryAt = 0;
  let pending = Promise.resolve();
  const toggle = (enabled) => {
    pending = pending.then(() => setEnabled(enabled)).catch(() => {});
    return pending;
  };
  function release(lease) {
    if (leases.delete(lease) && !leases.size) return restore();
    return pending;
  }
  function restore() {
    clearTimeout(deadline);
    leases.clear();
    return toggle(true);
  }
  return {
    prepare(url) {
      if (Date.now() < retryAt || leases.size >= 64) return;
      if (!leases.size) {
        toggle(false);
        // New arrivals must not extend a profile-wide suppression indefinitely.
        deadline = setTimeout(() => {
          retryAt = Date.now() + ttl;
          restore();
        }, ttl);
      }
      leases.add({ url, claimed: false });
    },
    claim(url) {
      const lease = [...leases].find((x) => !x.claimed && x.url === url);
      if (!lease) return null;
      lease.claimed = true;
      return () => release(lease);
    },
    restore,
  };
}

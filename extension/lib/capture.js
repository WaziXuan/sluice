// Pure capture rules: should the browser download be handed to sluice-host?
// No chrome.* APIs so every branch runs under `node --test`.

import { extensionOf, fileNameFromUrl } from './sniff.js';

export const HOST_NAME = 'com.wazixuan.sluice';
export const PROTOCOL_VERSION = 1;
export const CAPTURE_TIMEOUT_MS = 3000;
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
export function hostReplyOutcome(message) {
  if (!message || typeof message !== 'object' || Array.isArray(message)) return 'invalid';
  if (message.type === 'event' || (message.event && message.reply === undefined)) return 'ignore';
  if (message.type !== undefined && message.type !== 'reply') return 'invalid';
  switch (message.reply) {
    case 'ok':
    case 'task':
      return 'accept';
    case 'declined':
      return 'decline';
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

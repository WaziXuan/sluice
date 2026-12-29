// Pure per-tab list rules: add, dedupe by URL, cap, protect.
// No chrome.* APIs so the rules run under `node --test`.

import { formatBytes, hostOf, kindLabelKey } from './format.js';
import { fileNameFromUrl } from './sniff.js';

export const MAX_ENTRIES_PER_TAB = 50;
export const VALID_KINDS = new Set(['hls', 'video', 'audio']);

export function newEntryId(now = Date.now(), rand = Math.random) {
  const a = Math.floor(now).toString(36);
  const b = Math.floor(rand() * 0xffffffff).toString(36);
  return `${a}-${b}`;
}

function mergeEntry(known, entry) {
  if (!known) {
    return {
      ...entry,
      id: entry.id || newEntryId(),
      protected: entry.protected === true,
      quality: entry.quality ?? null,
    };
  }
  // Asked for again, so it belongs to what the page shows now.
  const { old, ...existing } = known;
  const pick = (key) => (entry[key] !== undefined && entry[key] !== null && entry[key] !== ''
    ? entry[key]
    : existing[key]);
  return {
    ...existing,
    ...entry,
    id: existing.id,
    kind: pick('kind'),
    size: pick('size'),
    contentType: pick('contentType'),
    quality: entry.quality ?? existing.quality ?? null,
    name: entry.name || existing.name || null,
    durationSec: entry.durationSec ?? existing.durationSec ?? null,
    live: entry.live !== undefined ? entry.live : (existing.live || false),
    resolutions: Array.isArray(entry.resolutions) && entry.resolutions.length
      ? entry.resolutions
      : (existing.resolutions || []),
    childUrls: Array.isArray(entry.childUrls) && entry.childUrls.length ? entry.childUrls : (existing.childUrls || []),
    autoOnlyReason: entry.autoOnlyReason !== undefined ? entry.autoOnlyReason : (existing.autoOnlyReason || null),
    etag: pick('etag'),
    lastModified: pick('lastModified'),
    frameId: entry.frameId !== undefined ? entry.frameId : existing.frameId,
    protected: existing.protected === true || entry.protected === true,
  };
}

// Pieces of a stream are small; the episodes of a series may be numbered as well.
const MAX_PIECE_BYTES = 32 * 1024 * 1024;

/** Names that differ only in a number share this; null when the entry cannot be a piece. */
function pieceKey(entry) {
  if (entry.kind === 'hls' || entry.size > MAX_PIECE_BYTES) return null;
  try {
    const { origin, pathname } = new URL(entry.url);
    const cut = pathname.lastIndexOf('/') + 1;
    const name = pathname.slice(cut);
    if (!/\d/.test(name.replace(/\.[^.]*$/, ''))) return null;
    return [entry.frameId, origin + pathname.slice(0, cut), name.replace(/\d+/g, '#')].join('|');
  } catch {
    return null;
  }
}

/** Next to a playlist, the third file of a numbered series is a piece of the stream. */
function isPiece(list, entry) {
  if (!list.some((e) => e && e.kind === 'hls')) return false;
  const key = pieceKey(entry);
  return key !== null && list.filter((e) => e && pieceKey(e) === key).length >= 2;
}

/** What has to go when the list is full: old before new, and a playlist only as the last resort. */
function leastWanted(list) {
  const other = (e) => e.kind !== 'hls';
  const old = list.findLastIndex((e) => e.old && other(e));
  return old > 0 ? old : Math.max(list.findLastIndex(other), 0) || list.length - 1;
}

/** Insert or refresh an entry; newest first, deduplicated by URL, capped at `limit`. */
export function addEntry(entries, entry, { limit = MAX_ENTRIES_PER_TAB } = {}) {
  const list = Array.isArray(entries) ? entries : [];
  if (!entry || typeof entry.url !== 'string' || entry.url === '') return list.slice();
  const existing = list.find((e) => e && e.url === entry.url) || null;
  if (!existing && isPiece(list, entry)) return list.slice();
  const merged = mergeEntry(existing, entry);
  const rest = list.filter((e) => e && e.url !== entry.url);
  const out = [merged, ...rest];
  while (Number.isFinite(limit) && limit > 0 && out.length > limit) out.splice(leastWanted(out), 1);
  return out;
}

/** How many belong to what the page shows now. */
export function countNew(entries) {
  return Array.isArray(entries) ? entries.filter((e) => e && !e.old).length : 0;
}

export function findEntry(entries, id) {
  if (!Array.isArray(entries) || typeof id !== 'string' || id === '') return null;
  return entries.find((e) => e && e.id === id) || null;
}

export function markProtected(entries) {
  if (!Array.isArray(entries)) return [];
  return entries.map((e) => (e ? { ...e, protected: true } : e));
}

export function isDownloadable(entry) {
  if (!entry || typeof entry !== 'object') return false;
  if (entry.protected === true) return false;
  return VALID_KINDS.has(entry.kind);
}

/**
 * What can be added as the sound of `entry`: downloadable audio of the same frame, and
 * the other single-track files there, whose type often does not say which one is sound.
 */
export function soundEntries(entries, entry) {
  if (!isDownloadable(entry) || entry.kind !== 'video' || !Array.isArray(entries)) return [];
  const mates = entries.filter((e) => isDownloadable(e) && e.url !== entry.url && e.frameId === entry.frameId);
  return [...mates.filter((e) => e.kind === 'audio'), ...mates.filter((e) => e.kind === 'video' && e.track && entry.track)]
    .slice(0, 8);
}

/** The only shape sent to content scripts and the popup: no URL, no query, no headers. */
export function publicEntry(entry) {
  const size = typeof entry.size === 'number' && Number.isFinite(entry.size) ? entry.size : null;
  const host = hostOf(entry.url);
  return {
    id: entry.id,
    name: entry.name || fileNameFromUrl(entry.url) || host,
    kind: entry.kind,
    typeKey: kindLabelKey(entry.kind),
    size,
    sizeLabel: formatBytes(size),
    quality: entry.quality || null,
    choices: entry.protected ? [] : (entry.choices || []).map(({ id, label }) => ({ id, label })),
    protected: entry.protected === true,
    host,
  };
}

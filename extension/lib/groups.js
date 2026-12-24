// Pure player-scoped media grouping rules. No chrome.* APIs so they run under `node --test`.
// Invariants:
// - Never merge two resources without concrete evidence.
// - Never strip query parameters generally; volatile signature rotation merges only when corroborated.
// - No raw address, query string, cookie, or Authorization ever appears in returned MediaGroup objects.

import { formatBytes, hostOf, kindLabelKey } from './format.js';
import { fileNameFromUrl } from './sniff.js';

const VOLATILE_QUERY_PARAMS = new Set([
  'exp', 'expires', 'expire', 'expiration', 'sig', 'signature',
  'token', 'auth', 'auth_token', 'authorization', 'policy', 'key-pair-id',
  'hdnts', 'hdnea', 'hmac', 'x-amz-signature', 'x-amz-expires', 'x-amz-date',
  'x-amz-credential', 'x-amz-security-token', 'x-goog-signature', 'x-goog-expires',
  'x-goog-date', 'x-goog-credential', 'x-oss-signature', 'x-oss-expires',
  'ts', 'st', 'et', 'ehmac', 'sign', 'nonce', 'se', 'sp', 'sv', 'sr', 'spw',
]);

const GENERIC_FILENAMES = new Set([
  'index.m3u8', 'master.m3u8', 'playlist.m3u8', 'manifest.m3u8', 'prog.m3u8',
  'media.m3u8', 'stream.m3u8', 'video.mp4', 'video.webm', 'file.mp4', 'stream',
  'play', 'play.mp4', 'media', 'download', 'download.mp4',
]);

const TIMING_WINDOW_MS = 5000;
const CONFIDENCE_RANK = { high: 3, medium: 2, low: 1 };

export function safeTitle(raw, maxLen = 120) {
  if (typeof raw !== 'string') return '';
  const cleaned = raw
    .replace(/[\x00-\x1F\x7F-\x9F]/g, ' ')
    .replace(/[\u202A-\u202E\u2066-\u2069\u200E\u200F]/g, '')
    .replace(/\s+/g, ' ')
    .trim();
  if (!cleaned) return '';
  return cleaned.length > maxLen ? cleaned.slice(0, maxLen) : cleaned;
}

function parseHttp(raw) {
  if (typeof raw !== 'string' || !raw) return null;
  try {
    const u = new URL(raw);
    if (u.protocol !== 'https:' && u.protocol !== 'http:') return null;
    u.hash = '';
    return u;
  } catch {
    return null;
  }
}

function queryEntries(parsed) {
  const out = new Map();
  for (const [k, v] of parsed.searchParams.entries()) {
    const key = k.toLowerCase();
    if (!out.has(key)) out.set(key, []);
    out.get(key).push(v);
  }
  for (const arr of out.values()) arr.sort();
  return out;
}

function sameArray(a, b) {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i += 1) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}

function sameHref(a, b) {
  const ua = parseHttp(a);
  const ub = parseHttp(b);
  return !!(ua && ub && ua.href === ub.href);
}

function filenameFromPath(parsed) {
  const segs = parsed.pathname.split('/').filter(Boolean);
  return segs.pop() || '';
}

function normalizeEtag(tag) {
  if (typeof tag !== 'string') return '';
  return tag.trim().toLowerCase();
}

function onlyVolatileQueryDiff(ua, ub) {
  const qa = queryEntries(ua);
  const qb = queryEntries(ub);
  for (const key of new Set([...qa.keys(), ...qb.keys()])) {
    if (sameArray(qa.get(key) || [], qb.get(key) || [])) continue;
    if (!VOLATILE_QUERY_PARAMS.has(key)) return false;
  }
  return true;
}

export function canMergeSameVersion(a, b) {
  if (!a || !b) return { merge: false, reason: 'missing-entry' };
  const ua = parseHttp(a.address ?? a.url);
  const ub = parseHttp(b.address ?? b.url);
  if (!ua || !ub) return { merge: false, reason: 'invalid-address' };
  if (a.kind && b.kind && a.kind !== b.kind) return { merge: false, reason: 'kind-mismatch' };
  if (a.frameId !== undefined && b.frameId !== undefined && a.frameId !== b.frameId) {
    return { merge: false, reason: 'frame-mismatch' };
  }
  if (ua.origin !== ub.origin) return { merge: false, reason: 'origin-mismatch' };
  if (ua.pathname !== ub.pathname) return { merge: false, reason: 'path-mismatch' };
  if (ua.href === ub.href) return { merge: true, reason: 'exact-src' };
  if (!onlyVolatileQueryDiff(ua, ub)) return { merge: false, reason: 'content-param-diff' };

  const etagA = normalizeEtag(a.etag);
  const etagB = normalizeEtag(b.etag);
  const strongEtag = etagA && etagB && etagA === etagB && !etagA.startsWith('w/');
  const sizeA = typeof a.size === 'number' && a.size > 0 ? a.size : 0;
  const sizeB = typeof b.size === 'number' && b.size > 0 ? b.size : 0;
  const modA = typeof a.lastModified === 'string' ? a.lastModified.trim() : '';
  const modB = typeof b.lastModified === 'string' ? b.lastModified.trim() : '';
  if (strongEtag || (sizeA > 0 && sizeB === sizeA && modA && modA === modB)) {
    return { merge: true, reason: 'verified-sig-rotation' };
  }
  return { merge: false, reason: 'uncorroborated-sig' };
}

export function dedupeEntries(list) {
  const out = [];
  for (const item of Array.isArray(list) ? list : []) {
    const idx = out.findIndex((existing) => canMergeSameVersion(existing, item).merge);
    if (idx < 0) {
      out.push({
        ...item,
        choices: Array.isArray(item.choices) ? item.choices : [],
        childUrls: Array.isArray(item.childUrls) ? item.childUrls : [],
        mergedCount: typeof item.mergedCount === 'number' && item.mergedCount > 0 ? item.mergedCount : 1,
      });
      continue;
    }
    const prev = out[idx];
    const itemIsNewer = (item.ts || 0) >= (prev.ts || 0);
    out[idx] = {
      ...(itemIsNewer ? prev : item),
      ...(itemIsNewer ? item : prev),
      id: prev.id,
      protected: !!(prev.protected || item.protected),
      size: prev.size || item.size || null,
      contentType: prev.contentType || item.contentType || '',
      etag: prev.etag || item.etag || '',
      lastModified: prev.lastModified || item.lastModified || '',
      name: (prev.name && prev.name.length > 0 ? prev.name : item.name) || '',
      choices: item.choices && item.choices.length > 0 ? item.choices : prev.choices,
      childUrls: Array.from(new Set([...(prev.childUrls || []), ...(item.childUrls || [])])),
      autoOnlyReason: prev.autoOnlyReason || item.autoOnlyReason || null,
      mergedCount: (prev.mergedCount || 1) + (item.mergedCount || 1),
      ts: Math.max(prev.ts || 0, item.ts || 0),
    };
  }
  return out;
}

function playerSourceList(player) {
  if (!player) return [];
  const out = [];
  if (typeof player.srcHint === 'string' && player.srcHint) out.push(player.srcHint);
  if (Array.isArray(player.sources)) {
    for (const s of player.sources) {
      if (typeof s === 'string' && s) out.push(s);
    }
  }
  return out;
}

export function matchPlayerToEntry(player, entry) {
  const none = { evidence: 'none', confidence: 'low', reliable: false };
  if (!player || !entry) return none;
  if (player.isCrossOrigin && (entry.frameId === undefined || entry.frameId !== player.frameId)) {
    return none;
  }
  if (entry.frameId !== undefined && player.frameId !== undefined && entry.frameId !== player.frameId) {
    return none;
  }
  const entryParsed = parseHttp(entry.address ?? entry.url);
  if (!entryParsed) return none;
  const sources = playerSourceList(player);

  for (const src of sources) {
    if (sameHref(src, entryParsed.href)) {
      return { evidence: 'exact-src', confidence: 'high', reliable: true };
    }
    if (canMergeSameVersion({ address: src, kind: entry.kind, frameId: player.frameId }, entry).merge) {
      return { evidence: 'exact-src', confidence: 'high', reliable: true };
    }
  }

  if (Array.isArray(entry.childUrls) && entry.childUrls.length > 0) {
    for (const src of sources) {
      if (entry.childUrls.some((child) => sameHref(src, child))) {
        return { evidence: 'playlist-child', confidence: 'high', reliable: true };
      }
    }
  }

  for (const src of sources) {
    const su = parseHttp(src);
    if (!su || su.origin !== entryParsed.origin || su.pathname !== entryParsed.pathname) continue;
    if (!onlyVolatileQueryDiff(su, entryParsed)) continue;
    const fname = filenameFromPath(entryParsed).toLowerCase();
    if (GENERIC_FILENAMES.has(fname) && entryParsed.pathname.split('/').filter(Boolean).length < 2) continue;
    return { evidence: 'same-origin-path', confidence: 'medium', reliable: true };
  }

  const entryTs = typeof entry.ts === 'number' ? entry.ts : 0;
  const playerTs = typeof player.playTs === 'number' ? player.playTs : 0;
  if (entryTs > 0 && playerTs > 0 && Math.abs(entryTs - playerTs) <= TIMING_WINDOW_MS) {
    return { evidence: 'timing-clue', confidence: 'low', reliable: false };
  }
  return none;
}

function displayNameFor(entry, activeMatchPlayer, otherPlayer, pageTitle) {
  const rawName = safeTitle(entry.name || '');
  const parsed = parseHttp(entry.address ?? entry.url);
  const pathName = parsed ? safeTitle(filenameFromPath(parsed) || fileNameFromUrl(parsed.href)) : '';
  const isGeneric = !rawName || GENERIC_FILENAMES.has(rawName.toLowerCase());
  if (activeMatchPlayer && activeMatchPlayer.title) {
    const t = safeTitle(activeMatchPlayer.title);
    if (t) return t;
  }
  if (activeMatchPlayer && !otherPlayer && pageTitle && isGeneric) {
    const pt = safeTitle(pageTitle);
    if (pt) return pt;
  }
  if (rawName && !isGeneric) return rawName;
  if (otherPlayer && otherPlayer.title) {
    const t = safeTitle(otherPlayer.title);
    if (t) return t;
  }
  if (rawName) return rawName;
  if (pathName) return pathName;
  return parsed ? safeTitle(hostOf(parsed.href)) : '';
}

export function buildGroups({ entries = [], players = [], activePlayerId = null, docGen = '', pageTitle = '' } = {}) {
  const deduped = dedupeEntries(entries);
  const nodes = deduped.map((e) => ({
    entry: e,
    mergedCount: e.mergedCount || 1,
    items: [{ id: e.id, kind: e.kind || 'video', role: 'primary' }],
    parentId: null,
  }));

  for (const childNode of nodes) {
    const childParsed = parseHttp(childNode.entry.address ?? childNode.entry.url);
    if (!childParsed) continue;
    for (const parentNode of nodes) {
      if (parentNode === childNode || parentNode.parentId) continue;
      const parent = parentNode.entry;
      if (parent.frameId !== undefined && childNode.entry.frameId !== undefined && parent.frameId !== childNode.entry.frameId) {
        continue;
      }
      if (!Array.isArray(parent.childUrls) || parent.childUrls.length === 0) continue;
      if (parent.childUrls.some((child) => sameHref(child, childParsed.href))) {
        parentNode.mergedCount += childNode.mergedCount;
        parentNode.items.push({
          id: childNode.entry.id,
          kind: childNode.entry.kind || 'video',
          role: childNode.entry.kind === 'audio' ? 'audio' : 'variant',
        });
        if (childNode.entry.protected) parent.protected = true;
        childNode.parentId = parent.id;
        break;
      }
    }
  }

  // What an earlier address of the page showed comes last.
  const roots = nodes.filter((n) => !n.parentId)
    .sort((a, b) => Number(!!a.entry.old) - Number(!!b.entry.old));
  const activePlayer = activePlayerId ? players.find((p) => p && p.playerId === activePlayerId) || null : null;
  const otherPlayers = players.filter((p) => p && p.playerId !== activePlayerId);
  const current = [];
  const others = [];

  for (const node of roots) {
    const e = node.entry;
    const activeMatch = activePlayer ? matchPlayerToEntry(activePlayer, e) : { evidence: 'none', confidence: 'low', reliable: false };
    let otherPlayer = null;
    for (const op of otherPlayers) {
      if (matchPlayerToEntry(op, e).reliable) {
        otherPlayer = op;
        break;
      }
    }
    const matchedPlayer = activeMatch.reliable ? activePlayer : otherPlayer;
    const name = displayNameFor(e, activeMatch.reliable ? activePlayer : null, otherPlayer, pageTitle);
    const title = matchedPlayer && matchedPlayer.title ? safeTitle(matchedPlayer.title) : '';
    const autoOnlyReason = e.autoOnlyReason || null;
    const rawChoices = Array.isArray(e.choices) ? e.choices : [];
    const choices = (autoOnlyReason || e.protected)
      ? []
      : rawChoices.map((c) => ({ id: c.id, label: safeTitle(c.label, 40) }));
    const size = typeof e.size === 'number' && Number.isFinite(e.size) ? e.size : null;
    const host = (e.address || e.url) ? hostOf(e.address ?? e.url) : '';
    const group = {
      id: e.id,
      groupId: e.id,
      entryId: e.id,
      docGen: String(docGen || ''),
      playerId: activeMatch.reliable ? activePlayer.playerId : (otherPlayer ? otherPlayer.playerId : null),
      name,
      title,
      kind: e.kind || 'video',
      typeKey: kindLabelKey(e.kind),
      size,
      sizeLabel: formatBytes(size),
      host,
      quality: e.quality || null,
      confidence: activeMatch.reliable ? activeMatch.confidence : 'low',
      evidence: activeMatch.evidence,
      mergedCount: node.mergedCount,
      items: node.items,
      protected: e.protected === true,
      autoOnlyReason,
      choices,
    };
    if (activeMatch.reliable) current.push(group);
    else others.push(group);
  }

  current.sort((a, b) => (CONFIDENCE_RANK[b.confidence] || 0) - (CONFIDENCE_RANK[a.confidence] || 0));
  return {
    docGen: String(docGen || ''),
    confirmed: current.length > 0,
    current,
    others,
    groups: [...current, ...others],
  };
}

export function canSubmitSelection({ selection, currentDocGen, activePlayerIds, group }) {
  if (!selection || typeof selection !== 'object') return { ok: false, reason: 'invalid-selection' };
  const curGen = String(currentDocGen || '');
  if (!curGen || String(selection.docGen || '') !== curGen) {
    return { ok: false, reason: 'stale-generation' };
  }
  if (!group || typeof group !== 'object') return { ok: false, reason: 'missing-group' };
  if (String(group.docGen || '') !== curGen) return { ok: false, reason: 'stale-generation' };
  const activeSet = activePlayerIds instanceof Set
    ? activePlayerIds
    : new Set(Array.isArray(activePlayerIds) ? activePlayerIds : []);
  if (selection.playerId) {
    if (!activeSet.has(selection.playerId)) return { ok: false, reason: 'removed-player' };
    if (group.playerId && selection.playerId !== group.playerId) {
      return { ok: false, reason: 'player-mismatch' };
    }
  }
  if (group.protected) return { ok: false, reason: 'protected' };
  const choice = typeof selection.choice === 'string' ? selection.choice : '';
  if (choice) {
    if (group.autoOnlyReason) return { ok: false, reason: 'auto-only' };
    if (!Array.isArray(group.choices) || !group.choices.some((c) => c.id === choice)) {
      return { ok: false, reason: 'invalid-choice' };
    }
  }
  return { ok: true };
}

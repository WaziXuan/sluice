// Pure player-scoped media grouping rules. No chrome.* APIs so they run under `node --test`.
// Invariants:
// - Never merge two resources without concrete evidence.
// - Never strip query parameters generally; volatile signature rotation merges only when corroborated.
// - No raw address, query string, cookie, or Authorization ever appears in returned MediaGroup objects.

import { formatBytes, formatDuration, formatResolution, hostOf, kindLabelKey } from './format.js';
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
  'media.m3u8', 'stream.m3u8', 'chunklist.m3u8', 'variant.m3u8', 'hls.m3u8',
  'dash.mpd', 'video.mp4', 'video.webm', 'audio.m4a', 'audio.mp4', 'file.mp4',
  'output.mp4', 'stream', 'play', 'play.mp4', 'media', 'download', 'download.mp4',
]);

const SAFE_THUMB_DATA_RE = /^data:image\/(?:webp|jpeg|png);base64,[A-Za-z0-9+/=]{16,16384}$/;

const NON_ID_SEGMENTS = new Set([
  'amplify_video', 'amplify_video_thumb', 'ext_tw_video', 'ext_tw_video_thumb',
  'tweet_video', 'tweet_video_thumb', 'playlist', 'playlists', 'master', 'index',
  'manifest', 'media', 'video', 'videos', 'audio', 'stream', 'streams', 'thumb',
  'thumbs', 'thumbnail', 'thumbnails', 'poster', 'preview', 'previews', 'hls', 'dash',
]);

const GENERIC_PLAYER_TITLES = new Set([
  'video', 'embedded video', 'video player', 'media player', 'html5 video', 'player',
  '视频', '视频播放器', '播放器', '内嵌视频',
]);

const TIMING_WINDOW_MS = 5000;
const CONFIDENCE_RANK = { high: 3, medium: 2, low: 1 };

export function safeTitle(raw, maxLen = 120) {
  if (typeof raw !== 'string') return '';
  const cleaned = raw
    .replace(/[\x00-\x1F\x7F-\x9F]/g, ' ')
    .replace(/[\u202A-\u202E\u2066-\u2069\u200E\u200F\u061C\uFEFF]/g, '')
    .replace(/\s+/g, ' ')
    .trim();
  if (!cleaned) return '';
  return cleaned.length > maxLen ? cleaned.slice(0, maxLen) : cleaned;
}

export function sanitizeMediaTitleForFile(raw, maxLen = 120) {
  const cleaned = safeTitle(raw, maxLen + 24)
    .replace(/[/\\]+/g, ' ')
    .replace(/\.(s?html?|xhtml)$/i, '_$1')
    .replace(/\s+/g, ' ')
    .trim();
  if (!cleaned) return '';
  return cleaned.length > maxLen ? cleaned.slice(0, maxLen).trim() : cleaned;
}

function meaningfulPlayerTitle(raw) {
  const cleaned = safeTitle(raw);
  if (!cleaned || GENERIC_PLAYER_TITLES.has(cleaned.toLowerCase())) return '';
  return cleaned;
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

function isRandomAlnumId(stem) {
  if (!/^[A-Za-z0-9_-]{10,44}$/.test(stem)) return false;
  if (!/[A-Z]/.test(stem) || !/[a-z]/.test(stem)) return false;
  const parts = stem.match(/[A-Z]?[a-z]+|[A-Z]+(?![a-z])|\d+/g) || [];
  if (parts.length < 5) return false;
  const letterParts = parts.filter((p) => /[A-Za-z]/.test(p));
  if (letterParts.every((p) => p.length <= 4)) return true;
  const compactLen = stem.replace(/[_-]/g, '').length;
  return parts.length >= 6 && (compactLen / parts.length) < 2.35;
}

/**
 * Extracts high-entropy media ID segments from an HTTP(S) URL (e.g. X/Twitter
 * 15-20 digit tweet/amplify media IDs or `tweet_video` slugs) without keeping the URL.
 */
export function mediaTokensFromUrl(raw) {
  const parsed = parseHttp(raw);
  if (!parsed) return [];
  const out = [];
  for (const part of parsed.pathname.split('/')) {
    if (!part) continue;
    const stem = part
      .replace(/(?::[a-z0-9_]+)?$/i, '')
      .replace(/\.(?:m3u8|mpd|mp4|webm|m4s|ts|jpg|jpeg|png|webp|avif|gif)$/i, '');
    if (!stem || NON_ID_SEGMENTS.has(stem.toLowerCase())) continue;
    if (/^\d{2,5}x\d{2,5}$/i.test(stem)) continue;
    if (/^\d{10,24}$/.test(stem)) {
      if (!out.includes(stem)) out.push(stem);
      continue;
    }
    if (/^[A-Za-z0-9_-]{11,36}$/.test(stem) && (
      (/[A-Z]/.test(stem) && /[a-z]/.test(stem) && /\d/.test(stem))
      || isRandomAlnumId(stem)
    )) {
      if (!out.includes(stem)) out.push(stem);
    }
  }
  return out.slice(0, 8);
}

/**
 * True when a filename is either a generic manifest name (`index.m3u8`) or an opaque
 * CDN hash/UUID (`bDjd_p6bCw5rxKlO.m3u8`), while keeping real names (`promo.mp4`, `doc-ep1.mp4`) false.
 */
export function isOpaqueMediaFilename(rawName) {
  const cleaned = safeTitle(rawName || '');
  if (!cleaned) return true;
  const lower = cleaned.toLowerCase();
  if (GENERIC_FILENAMES.has(lower)) return true;
  const stem = cleaned.replace(/\.(?:m3u8|mpd|mp4|webm|m4a|m4s|aac|mp3|ts|mov|mkv)$/i, '');
  if (!stem) return true;
  if (/^(?:chunklist|media|variant|stream|index|master|playlist|prog)[_-][a-z0-9_-]+$/i.test(stem)) return true;
  if (/^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(stem)) return true;
  if (/^\d{10,}$/.test(stem) || /^[0-9a-f]{12,}$/i.test(stem)) return true;
  return isRandomAlnumId(stem);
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
  const modB = typeof a.lastModified === 'string' && typeof b.lastModified === 'string' ? b.lastModified.trim() : '';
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
        resolutions: Array.isArray(item.resolutions) ? item.resolutions : [],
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
      durationSec: item.durationSec ?? prev.durationSec ?? null,
      live: item.live ?? prev.live ?? false,
      resolutions: item.resolutions?.length ? item.resolutions : (prev.resolutions || []),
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

function playerPosterTokens(player) {
  if (!player) return [];
  const out = [];
  if (Array.isArray(player.posterTokens)) {
    for (const tok of player.posterTokens) {
      if (typeof tok === 'string' && /^[A-Za-z0-9_-]{10,36}$/.test(tok) && !out.includes(tok)) {
        out.push(tok);
      }
    }
  }
  if (typeof player.poster === 'string' && player.poster) {
    for (const tok of mediaTokensFromUrl(player.poster)) {
      if (!out.includes(tok)) out.push(tok);
    }
  }
  return out;
}

function traitsCompatible(player, entry) {
  if (!player || !entry || !player.isBlob || player.isCrossOrigin) return false;
  if (entry.frameId !== undefined && player.frameId !== undefined && entry.frameId !== player.frameId) {
    return false;
  }
  const pd = typeof player.duration === 'number' && Number.isFinite(player.duration) ? player.duration : 0;
  const ed = typeof entry.durationSec === 'number' && Number.isFinite(entry.durationSec) ? entry.durationSec : 0;
  if (!(pd > 0) || !(ed > 0)) return false;
  if (Math.abs(pd - ed) > Math.max(1.5, ed * 0.025)) return false;

  const pw = typeof player.videoWidth === 'number' ? player.videoWidth : 0;
  const ph = typeof player.videoHeight === 'number' ? player.videoHeight : 0;
  const resList = Array.isArray(entry.resolutions)
    ? entry.resolutions.filter((r) => r && r.width > 0 && r.height > 0)
    : [];
  if (pw > 0 && ph > 0 && resList.length > 0) {
    const pr = pw / ph;
    if (!resList.some((r) => Math.abs((r.width / r.height) - pr) <= 0.07)) {
      return false;
    }
  }
  return true;
}

export function matchPlayerToEntry(player, entry, { allPlayers = [], allEntries = [] } = {}) {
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

  // Poster / thumbnail media-ID match (e.g. X/Twitter `pbs.twimg.com/.../<mediaId>/...` <-> `video.twimg.com/.../<mediaId>/...`).
  const pTokens = playerPosterTokens(player);
  if (pTokens.length > 0) {
    const eTokens = mediaTokensFromUrl(entryParsed.href);
    const shared = pTokens.filter((t) => eTokens.includes(t));
    if (shared.length > 0) {
      const ambiguous = Array.isArray(allPlayers) && allPlayers.some((other) => (
        other && other.playerId !== player.playerId
        && (entry.frameId === undefined || other.frameId === undefined || entry.frameId === other.frameId)
        && playerPosterTokens(other).some((t) => shared.includes(t))
      ));
      if (!ambiguous) {
        return { evidence: 'poster-id', confidence: 'high', reliable: true };
      }
    }
  }

  // MSE `blob:` match via unique physical traits (duration + aspect ratio).
  if (traitsCompatible(player, entry)) {
    const hasContext = (Array.isArray(allPlayers) && allPlayers.length > 0)
      || (Array.isArray(allEntries) && allEntries.length > 0);
    const hasAspect = player.videoWidth > 0 && player.videoHeight > 0
      && Array.isArray(entry.resolutions) && entry.resolutions.some((r) => r && r.width > 0 && r.height > 0);
    if (hasContext || hasAspect) {
      const otherPlayerMatches = Array.isArray(allPlayers) && allPlayers.some(
        (other) => other && other.playerId !== player.playerId && traitsCompatible(other, entry),
      );
      const otherEntryMatches = Array.isArray(allEntries) && allEntries.some(
        (other) => other && other.id !== entry.id && traitsCompatible(player, other),
      );
      if (!otherPlayerMatches && !otherEntryMatches) {
        return { evidence: 'media-traits', confidence: 'medium', reliable: true };
      }
    }
  }

  const entryTs = typeof entry.ts === 'number' ? entry.ts : 0;
  const playerTs = typeof player.playTs === 'number' ? player.playTs : 0;
  if (entryTs > 0 && playerTs > 0 && Math.abs(entryTs - playerTs) <= TIMING_WINDOW_MS) {
    return { evidence: 'timing-clue', confidence: 'low', reliable: false };
  }
  return none;
}

export function bestPlayerTitle(player) {
  if (!player) return '';
  return meaningfulPlayerTitle(player.title) || meaningfulPlayerTitle(player.contextTitle);
}

export function rootEntriesForMatch(entries) {
  const deduped = dedupeEntries(entries);
  return deduped.filter((child) => {
    const childParsed = parseHttp(child.address ?? child.url);
    if (!childParsed) return true;
    return !deduped.some((parent) => (
      parent !== child
      && (parent.frameId === undefined || child.frameId === undefined || parent.frameId === child.frameId)
      && Array.isArray(parent.childUrls)
      && parent.childUrls.some((u) => sameHref(u, childParsed.href))
    ));
  });
}

function safeThumbData(raw) {
  return typeof raw === 'string' && SAFE_THUMB_DATA_RE.test(raw) ? raw : '';
}

function displayNameFor(entry, activeMatchPlayer, otherPlayer, pageTitle) {
  const rawName = safeTitle(entry.name || '');
  const parsed = parseHttp(entry.address ?? entry.url);
  const pathName = parsed ? safeTitle(filenameFromPath(parsed) || fileNameFromUrl(parsed.href)) : '';
  const candidateFile = rawName || pathName;
  const isGeneric = isOpaqueMediaFilename(candidateFile);

  if (activeMatchPlayer) {
    const explicit = meaningfulPlayerTitle(activeMatchPlayer.title);
    if (explicit) return explicit;
  }
  if (candidateFile && !isGeneric) return candidateFile;
  if (activeMatchPlayer) {
    const ctx = meaningfulPlayerTitle(activeMatchPlayer.contextTitle);
    if (ctx) return ctx;
  }
  if (activeMatchPlayer && !otherPlayer && pageTitle) {
    const pt = safeTitle(pageTitle);
    if (pt) return pt;
  }
  if (otherPlayer) {
    const ot = bestPlayerTitle(otherPlayer);
    if (ot) return ot;
  }
  if (rawName) return rawName;
  if (pathName) return pathName;
  return parsed ? safeTitle(hostOf(parsed.href)) : '';
}

function estimateStreamBytes(bandwidth, durationSec) {
  if (!(typeof bandwidth === 'number' && bandwidth > 0)) return null;
  if (!(typeof durationSec === 'number' && durationSec > 0)) return null;
  return Math.round((bandwidth * durationSec) / 8);
}

export function buildGroups({ entries = [], players = [], activePlayerId = null, docGen = '', pageTitle = '' } = {}) {
  const deduped = dedupeEntries(entries);
  const nodes = deduped.map((e) => ({
    entry: { ...e },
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
        if (parent.durationSec == null && childNode.entry.durationSec != null) {
          parent.durationSec = childNode.entry.durationSec;
        }
        if (!parent.live && childNode.entry.live) {
          parent.live = true;
        }
        childNode.parentId = parent.id;
        break;
      }
    }
  }

  // What an earlier address of the page showed comes last.
  const roots = nodes.filter((n) => !n.parentId)
    .sort((a, b) => Number(!!a.entry.old) - Number(!!b.entry.old));
  const rootEntries = roots.map((n) => n.entry);
  const validPlayers = Array.isArray(players) ? players.filter(Boolean) : [];
  const activePlayer = activePlayerId ? validPlayers.find((p) => p.playerId === activePlayerId) || null : null;
  const otherPlayers = validPlayers.filter((p) => p.playerId !== activePlayerId);
  const matchCtx = { allPlayers: validPlayers, allEntries: rootEntries };
  const current = [];
  const others = [];

  for (const node of roots) {
    const e = node.entry;
    const activeMatch = activePlayer
      ? matchPlayerToEntry(activePlayer, e, matchCtx)
      : { evidence: 'none', confidence: 'low', reliable: false };
    let otherPlayer = null;
    for (const op of otherPlayers) {
      if (matchPlayerToEntry(op, e, matchCtx).reliable) {
        otherPlayer = op;
        break;
      }
    }
    const matchedPlayer = activeMatch.reliable ? activePlayer : otherPlayer;
    const name = displayNameFor(e, activeMatch.reliable ? activePlayer : null, otherPlayer, pageTitle);
    const title = bestPlayerTitle(matchedPlayer);
    const autoOnlyReason = e.autoOnlyReason || null;

    const rawDuration = (typeof e.durationSec === 'number' && Number.isFinite(e.durationSec) && e.durationSec > 0)
      ? e.durationSec
      : (matchedPlayer && typeof matchedPlayer.duration === 'number' && Number.isFinite(matchedPlayer.duration) && matchedPlayer.duration > 0
        ? matchedPlayer.duration
        : null);
    const durationSec = rawDuration ? Math.round(rawDuration * 100) / 100 : null;
    const durationLabel = durationSec ? formatDuration(durationSec) : '';
    const live = Boolean(e.live && !durationSec);

    const topRes = Array.isArray(e.resolutions) && e.resolutions.length > 0 ? e.resolutions[0] : null;
    const resolutionLabel = topRes
      ? formatResolution(topRes.width, topRes.height)
      : (matchedPlayer && matchedPlayer.videoWidth > 0 && matchedPlayer.videoHeight > 0
        ? formatResolution(matchedPlayer.videoWidth, matchedPlayer.videoHeight)
        : '');

    const rawChoices = Array.isArray(e.choices) ? e.choices : [];
    const choices = (autoOnlyReason || e.protected)
      ? []
      : rawChoices.map((c) => {
        const est = estimateStreamBytes(c.bandwidth, durationSec);
        const resLbl = formatResolution(c.width, c.height);
        return {
          id: c.id,
          label: safeTitle(c.label, 40),
          ...(resLbl ? { resolutionLabel: resLbl } : {}),
          ...(est ? { sizeLabel: `~${formatBytes(est)}` } : {}),
        };
      });

    const size = typeof e.size === 'number' && Number.isFinite(e.size) && e.size > 0 ? e.size : null;
    const estTop = !size && topRes ? estimateStreamBytes(topRes.bandwidth, durationSec) : null;
    const sizeLabel = size ? formatBytes(size) : (estTop ? `~${formatBytes(estTop)}` : '');
    const host = (e.address || e.url) ? hostOf(e.address ?? e.url) : '';
    const thumb = safeThumbData(matchedPlayer?.thumbData);

    const group = {
      id: e.id,
      groupId: e.id,
      entryId: e.id,
      docGen: String(docGen || ''),
      playerId: activeMatch.reliable ? activePlayer.playerId : (otherPlayer ? otherPlayer.playerId : null),
      name,
      title,
      thumb,
      kind: e.kind || 'video',
      typeKey: kindLabelKey(e.kind),
      size,
      sizeLabel,
      durationSec,
      durationLabel,
      live,
      resolutionLabel,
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

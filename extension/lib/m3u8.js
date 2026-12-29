// Pure HLS master playlist parsing for showing quality labels.
// No chrome.* APIs so the rules run under `node --test`.

import { formatResolution } from './format.js';

function* attributePairs(input) {
  if (typeof input !== 'string') return;
  for (const match of input.matchAll(/([A-Za-z0-9-]+)=("([^"]*)"|[^,]*)/g)) {
    const key = match[1].toUpperCase();
    const value = match[3] !== undefined ? match[3] : match[2].trim();
    yield [key, value];
  }
}

export function parseAttrList(input) {
  return Object.fromEntries(attributePairs(input));
}

/** Parse `#EXT-X-STREAM-INF` variants. Media playlists return `[]`. */
export function parseMasterPlaylist(text) {
  if (typeof text !== 'string' || text === '') return [];
  const lines = text.replace(/^\uFEFF/, '').split(/\r?\n/);
  let sawHeader = false;
  const variants = [];
  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i].trim();
    if (line === '#EXTM3U') {
      sawHeader = true;
      continue;
    }
    if (!line.startsWith('#EXT-X-STREAM-INF:')) continue;
    const attrs = parseAttrList(line.slice('#EXT-X-STREAM-INF:'.length));
    let uri = null;
    for (let j = i + 1; j < lines.length; j += 1) {
      const next = lines[j].trim();
      if (next === '') continue;
      if (next.startsWith('#')) break;
      uri = next;
      break;
    }
    if (!uri) continue;
    const bandwidth = Number(attrs.BANDWIDTH);
    let width = null;
    let height = null;
    if (typeof attrs.RESOLUTION === 'string') {
      const res = /^(\d{1,5})x(\d{1,5})$/i.exec(attrs.RESOLUTION.trim());
      if (res) {
        width = Number(res[1]);
        height = Number(res[2]);
        if (!(width > 0) || !(height > 0)) {
          width = null;
          height = null;
        }
      }
    }
    variants.push({
      bandwidth: Number.isFinite(bandwidth) && bandwidth > 0 ? bandwidth : 0,
      width,
      height,
      codecs: typeof attrs.CODECS === 'string' && attrs.CODECS !== '' ? attrs.CODECS : null,
      uri,
    });
  }
  return sawHeader || variants.length > 0 ? variants : [];
}

function rateLabel(bandwidth) {
  if (bandwidth >= 1e6) {
    return `${(bandwidth / 1e6).toFixed(1).replace(/\.0$/, '')} Mbps`;
  }
  return `${Math.round(bandwidth / 1000)} kbps`;
}

/**
 * True when the playlist uses DRM or an encryption Sluice does not handle:
 * anything other than `NONE` or plain `AES-128` with an `identity` key format.
 */
export function isProtectedPlaylist(text) {
  if (typeof text !== 'string' || text === '') return false;
  const lines = text.split(/\r?\n/);
  for (const raw of lines) {
    const line = raw.trim();
    if (!line.startsWith('#EXT-X-KEY:') && !line.startsWith('#EXT-X-SESSION-KEY:')) continue;
    const colon = line.indexOf(':');
    const security = new Map();
    for (const [key, value] of attributePairs(line.slice(colon + 1))) {
      if (key !== 'METHOD' && key !== 'KEYFORMAT') continue;
      if (security.has(key)) return true;
      security.set(key, value);
    }
    const method = (security.get('METHOD') || '').toUpperCase();
    const keyFormat = (security.get('KEYFORMAT') ?? 'identity').toLowerCase();
    if (method === 'NONE' && keyFormat === 'identity') continue;
    if (method === 'AES-128' && keyFormat === 'identity') continue;
    return true;
  }
  return false;
}

/** Short quality line: `1080p, 720p, 480p`, or a bitrate list, or null. */
export function qualitySummary(variants) {
  if (!Array.isArray(variants) || variants.length === 0) return null;
  const heights = [...new Set(
    variants.map((v) => v && v.height).filter((h) => Number.isFinite(h) && h > 0),
  )].sort((a, b) => b - a);
  if (heights.length > 0) {
    return heights.slice(0, 4).map((h) => `${h}p`).join(', ');
  }
  const rates = [...new Set(
    variants.map((v) => v && v.bandwidth).filter((b) => Number.isFinite(b) && b > 0),
  )].sort((a, b) => b - a);
  if (rates.length > 0) {
    return rates.slice(0, 3).map(rateLabel).join(', ');
  }
  return null;
}

// Resolve relative paths against the final master URL. Never grant a playlist
// access to cookies for an unrelated origin or drop an external audio track.
export function qualityChoices(text, base) {
  for (const raw of text.split(/\r?\n/)) {
    const line = raw.trim();
    if (!line.startsWith('#EXT-X-MEDIA:')) continue;
    const attrs = parseAttrList(line.slice('#EXT-X-MEDIA:'.length));
    if (attrs.TYPE === 'AUDIO' && attrs.URI) return [];
  }
  const master = new URL(base);
  const choices = new Map();
  const variants = parseMasterPlaylist(text).sort((a, b) =>
    (b.height || 0) - (a.height || 0) || b.bandwidth - a.bandwidth);
  for (const v of variants) {
    if (choices.size >= 32) break;
    if (!Number.isFinite(v.height) && !v.bandwidth) continue;
    if (v.uri.includes('{$')) continue;
    let child;
    try { child = new URL(v.uri, master); } catch { continue; }
    if (!/^https?:$/.test(child.protocol) || child.origin !== master.origin || child.username
      || child.password || child.hash || child.href === master.href || child.href.length > 4096) continue;
    const label = v.height ? v.height + 'p' : rateLabel(v.bandwidth);
    if (!choices.has(label)) choices.set(label, { label, url: child.href });
  }
  return [...choices.values()];
}

export function safeSameOriginChild(rawUri, master) {
  if (typeof rawUri !== 'string' || !rawUri || rawUri.includes('{$')) return null;
  let child;
  try { child = new URL(rawUri, master); } catch { return null; }
  if (!/^https?:$/.test(child.protocol) || child.origin !== master.origin || child.username
    || child.password || child.hash || child.href === master.href || child.href.length > 4096) return null;
  return child.href;
}

/**
 * Parses a single-variant HLS media playlist for total VOD duration (`#EXTINF:`)
 * and live status (`#EXTINF:` present without `#EXT-X-ENDLIST` or `VOD`).
 */
export function parseMediaPlaylistInfo(text) {
  if (typeof text !== 'string' || !text || text.length > 2 * 1024 * 1024) {
    return { durationSec: null, live: false, segments: 0 };
  }
  const lines = text.replace(/^\uFEFF/, '').split(/\r?\n/);
  let total = 0;
  let segments = 0;
  let endList = false;
  let vod = false;
  let hasVariants = false;
  for (const raw of lines) {
    const line = raw.trim();
    if (!line.startsWith('#')) continue;
    if (line.startsWith('#EXT-X-STREAM-INF:')) {
      hasVariants = true;
      break;
    }
    if (line === '#EXT-X-ENDLIST') {
      endList = true;
    } else if (/^#EXT-X-PLAYLIST-TYPE:\s*VOD$/i.test(line)) {
      vod = true;
    } else if (line.startsWith('#EXTINF:')) {
      const m = /^#EXTINF:\s*([0-9]+(?:\.[0-9]+)?)/.exec(line);
      if (m) {
        const d = Number(m[1]);
        if (Number.isFinite(d) && d > 0 && d <= 86400) {
          total += d;
          segments += 1;
        }
      }
    }
  }
  if (hasVariants || segments === 0 || total > 30 * 86400) {
    return { durationSec: null, live: false, segments: 0 };
  }
  if (!endList && !vod) return { durationSec: null, live: true, segments };
  return { durationSec: Math.round(total * 100) / 100, live: false, segments };
}

// Two-pass HLS master inspection for grouping: preserves variant distinctions
// (frame rate, codecs, bitrate, audio group), collects child playlist and
// external audio URIs, extracts variant resolutions/bitrates, and marks external audio as auto-only.
export function inspectMasterPlaylist(text, base, { limit = 32, childLimit = 32 } = {}) {
  const empty = {
    hasExternalAudio: false,
    autoOnlyReason: null,
    choices: [],
    childUrls: [],
    resolutions: [],
    firstMediaUrl: null,
    durationSec: null,
    live: false,
  };
  if (typeof text !== 'string' || !text || text.length > 2 * 1024 * 1024) return empty;
  let master;
  try { master = new URL(base); } catch { return empty; }
  if (!/^https?:$/.test(master.protocol)) return empty;

  const lines = text.replace(/^\uFEFF/, '').split(/\r?\n/);
  const audioGroupsWithUri = new Set();
  const audioChildUrls = [];
  let hasExternalAudio = false;
  const rawStreams = [];

  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i].trim();
    if (line.startsWith('#EXT-X-MEDIA:')) {
      const attrs = parseAttrList(line.slice('#EXT-X-MEDIA:'.length));
      if ((attrs.TYPE || '').toUpperCase() === 'AUDIO' && attrs.URI) {
        hasExternalAudio = true;
        if (attrs['GROUP-ID']) audioGroupsWithUri.add(attrs['GROUP-ID']);
        const href = safeSameOriginChild(attrs.URI, master);
        if (href) audioChildUrls.push(href);
      }
      continue;
    }
    if (!line.startsWith('#EXT-X-STREAM-INF:')) continue;
    const attrs = parseAttrList(line.slice('#EXT-X-STREAM-INF:'.length));
    let uri = null;
    for (let j = i + 1; j < lines.length; j += 1) {
      const next = lines[j].trim();
      if (next === '') continue;
      if (next.startsWith('#')) break;
      uri = next;
      i = j;
      break;
    }
    if (!uri) continue;
    const href = safeSameOriginChild(uri, master);
    if (!href) continue;
    const bw = Number(attrs.BANDWIDTH);
    const bandwidth = Number.isFinite(bw) && bw > 0 ? bw : 0;
    let width = 0;
    let height = 0;
    if (typeof attrs.RESOLUTION === 'string') {
      const res = /^(\d{1,5})x(\d{1,5})$/i.exec(attrs.RESOLUTION.trim());
      if (res) {
        const w = Number(res[1]);
        const h = Number(res[2]);
        if (w > 0 && h > 0) {
          width = w;
          height = h;
        }
      }
    }
    if (!height && !bandwidth) continue;
    const fr = Number(attrs['FRAME-RATE']);
    const rate = Number.isFinite(fr) && fr > 0 ? fr : 0;
    const codecs = typeof attrs.CODECS === 'string' ? attrs.CODECS.trim() : '';
    const audio = typeof attrs.AUDIO === 'string' ? attrs.AUDIO.trim() : '';
    const subtitles = attrs.SUBTITLES || '';
    rawStreams.push({ url: href, width, height, bandwidth, rate, codecs, audio, subtitles });
  }

  const resolutions = [];
  const seenRes = new Set();
  const sortedForRes = [...rawStreams].sort(
    (a, b) => ((b.width * b.height) - (a.width * a.height)) || (b.height - a.height) || (b.bandwidth - a.bandwidth),
  );
  for (const s of sortedForRes) {
    if (resolutions.length >= 16) break;
    const key = `${s.width}x${s.height}@${s.bandwidth}`;
    if (seenRes.has(key)) continue;
    seenRes.add(key);
    resolutions.push({ width: s.width, height: s.height, bandwidth: s.bandwidth });
  }
  const firstMediaUrl = sortedForRes[0]?.url || null;
  const mediaInfo = rawStreams.length === 0
    ? parseMediaPlaylistInfo(text)
    : { durationSec: null, live: false, segments: 0 };

  const childUrls = [];
  const seenChildren = new Set();
  const addChild = (href) => {
    if (seenChildren.has(href) || childUrls.length >= childLimit) return;
    seenChildren.add(href);
    childUrls.push(href);
  };
  for (const s of rawStreams) addChild(s.url);
  for (const a of audioChildUrls) addChild(a);

  const streamUsesExternal = rawStreams.some((s) => s.audio && audioGroupsWithUri.has(s.audio));
  if (hasExternalAudio || streamUsesExternal) {
    return {
      hasExternalAudio: true,
      autoOnlyReason: 'externalAudio',
      choices: [],
      childUrls,
      resolutions,
      firstMediaUrl,
      durationSec: mediaInfo.durationSec,
      live: mediaInfo.live,
    };
  }

  const unique = [];
  const seenUrl = new Set();
  for (const s of rawStreams) {
    const key = JSON.stringify([s.url, s.audio, s.subtitles]);
    if (seenUrl.has(key)) continue;
    seenUrl.add(key);
    unique.push(s);
  }
  unique.sort((a, b) => (b.height - a.height) || (b.bandwidth - a.bandwidth));
  // Only compare labels for qualities that can appear in the menu.
  unique.length = Math.min(unique.length, Math.max(0, Math.trunc(limit) || 0), 32);

  const baseLabels = unique.map((item) => (
    item.width > 0 && item.height > 0
      ? formatResolution(item.width, item.height)
      : (item.height > 0 ? `${item.height}p` : rateLabel(item.bandwidth))
  ));
  const baseCounts = new Map();
  for (const bl of baseLabels) baseCounts.set(bl, (baseCounts.get(bl) || 0) + 1);

  const formatAt = (item, bl, level) => {
    if (baseCounts.get(bl) <= 1) return bl;
    const parts = [bl];
    if (level >= 1 && item.rate > 0) parts.push(`${Math.round(item.rate)}fps`);
    const codec = item.codecs.split(',')[0];
    if (level >= 2 && /^(?:avc[13]|hvc1|hev1|av01|vp09|mp4a)(?:\.[a-z0-9]{1,12})*$/i.test(codec)) parts.push(codec);
    if (level >= 3 && item.bandwidth > 0) parts.push(rateLabel(item.bandwidth));
    return parts.join(' ');
  };

  const labeled = unique.map((item, idx) => {
    const bl = baseLabels[idx];
    let label = bl;
    for (let level = 1; level <= 3; level += 1) {
      const cand = formatAt(item, bl, level);
      const collides = unique.some((other, j) => j !== idx && formatAt(other, baseLabels[j], level) === cand);
      label = cand;
      if (!collides) break;
    }
    return { ...item, label };
  });

  const seenLabels = new Map();
  for (const item of labeled) {
    const n = (seenLabels.get(item.label) || 0) + 1;
    seenLabels.set(item.label, n);
    if (n > 1) item.label = `${item.label} #${n}`;
  }

  const choices = labeled.map((item, i) => ({
    id: `c-${i}`,
    label: item.label,
    url: item.url,
    width: item.width,
    height: item.height,
    bandwidth: item.bandwidth,
  }));
  return {
    hasExternalAudio: false,
    autoOnlyReason: null,
    choices,
    childUrls,
    resolutions,
    firstMediaUrl,
    durationSec: mediaInfo.durationSec,
    live: mediaInfo.live,
  };
}

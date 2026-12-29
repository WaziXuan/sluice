import { formatBytes, formatResolution } from './format.js';
import { isProtectedPlaylist, safeSameOriginChild } from './m3u8.js';

const maxPlaylist = 2 * 1024 * 1024;
const maxOptions = 32;
const visibleOptions = 8;

// Track bindings fail closed on ambiguous attributes. Keep the legacy
// display-only attribute parser separate.
function trackAttrs(input, quotedKeys) {
  const attrs = Object.create(null);
  const field = /\s*([A-Za-z0-9-]+)\s*=\s*(?:"([^"]*)"|([^,"=]+))\s*(,|$)/gy;
  let offset = 0;
  while (offset < input.length) {
    const match = field.exec(input);
    if (!match || (match[4] && field.lastIndex === input.length)) return null;
    const key = match[1].toUpperCase();
    const value = match[2] ?? match[3]?.trim();
    if (!value || Object.hasOwn(attrs, key) || (quotedKeys.has(key) && match[2] === undefined)) return null;
    attrs[key] = value;
    offset = field.lastIndex;
  }
  return attrs;
}

const mediaQuoted = new Set(['GROUP-ID', 'NAME', 'LANGUAGE', 'URI']);
const streamQuoted = new Set(['AUDIO', 'SUBTITLES']);

function masterUrl(value) {
  try {
    const url = new URL(value);
    if (/^https?:$/.test(url.protocol) && !url.username && !url.password && !url.hash
      && url.href.length <= 4096) return url;
  } catch { /* Invalid playlist address. */ }
  return null;
}

function displayName(value) {
  return /^[\p{L}\p{M}\p{N} (),=_-]{1,64}$/u.test(value || '') ? value.trim() : '';
}

function addTrack(attrs, groups, base, index, nativeIndex) {
  const group = attrs['GROUP-ID'];
  if (!group || !attrs.NAME) return;
  if (!groups.has(group)) groups.set(group, { tracks: [], defaults: 0, automatic: null });
  const bucket = groups.get(group);
  const { tracks } = bucket;
  const preferred = attrs.DEFAULT === 'YES';
  if (preferred) bucket.defaults += 1;
  const autoselect = attrs.AUTOSELECT === 'YES';
  if (tracks.length >= maxOptions && !preferred && (!autoselect || bucket.automatic)) return;
  const external = Object.hasOwn(attrs, 'URI');
  const url = external ? safeSameOriginChild(attrs.URI, base) : null;
  const track = {
    index, nativeIndex, name: displayName(attrs.NAME), language: displayName(attrs.LANGUAGE),
    default: preferred, autoselect,
    forced: attrs.FORCED === 'YES', external, url,
  };
  if (tracks.length < maxOptions) tracks.push(track);
  if (preferred && bucket.defaults === 1) bucket.preferred = track;
  if (autoselect && !bucket.automatic) bucket.automatic = track;
}

// Match the engine's master-version format. It checks this version and the
// indexed rendition again against the freshly fetched manifest before running.
function nativeVersion(address, text) {
  const encoder = new TextEncoder();
  const url = encoder.encode(address);
  const length = new DataView(new ArrayBuffer(8));
  length.setBigUint64(0, BigInt(url.length), true);
  let hash = 0x6c62272e07bb014262b821756295c58dn;
  for (const bytes of [new Uint8Array(length.buffer), url, encoder.encode(text)]) {
    for (const byte of bytes) hash = BigInt.asUintN(128, (hash ^ BigInt(byte)) * 0x1000000000000000000013bn);
  }
  return hash.toString(16).padStart(32, '0');
}

function nativeRank(attrs) {
  const resolution = /^(\d{1,10})[xX](\d{1,10})$/.exec(attrs.RESOLUTION || '');
  const [width, height] = resolution?.slice(1).map(BigInt) ?? [0n, 0n];
  const bandwidth = /^\d{1,20}$/.test(attrs.BANDWIDTH) ? BigInt(attrs.BANDWIDTH) : 0n;
  if ((attrs.RESOLUTION && !resolution) || width > 0xffffffffn || height > 0xffffffffn
    || (attrs.BANDWIDTH && !bandwidth) || bandwidth > 0xffffffffffffffffn) return null;
  return { area: width * height, bandwidth };
}

// The catalog stays on the trusted side. A version covers the full fetched
// manifest and its final address, so positional IDs cannot survive a rewrite.
export async function trackCatalog(text, finalAddress) {
  const base = masterUrl(finalAddress);
  if (!base || typeof text !== 'string' || text.length > maxPlaylist
    || new TextEncoder().encode(text).byteLength > maxPlaylist || isProtectedPlaylist(text)) return null;
  const lines = text.trim().split(/\r?\n/).map((line) => line.trim()).filter(Boolean);
  if (lines[0] !== '#EXTM3U') return null;
  const audio = new Map();
  const subtitles = new Map();
  const streams = [];
  let mediaIndex = 0;
  let bindable = true;
  for (let i = 1; i < lines.length; i += 1) {
    const line = lines[i];
    if (line.startsWith('#EXT-X-MEDIA:')) {
      const attrs = trackAttrs(line.slice('#EXT-X-MEDIA:'.length), mediaQuoted);
      if (!attrs) return null;
      if (attrs.TYPE === 'AUDIO') addTrack(attrs, audio, base, i, mediaIndex);
      if (attrs.TYPE === 'SUBTITLES') addTrack(attrs, subtitles, base, i, mediaIndex);
      if (attrs.TYPE) mediaIndex += 1;
    } else if (/^#\s*(?:EXT-X-STREAM-INF|EXT-X-MEDIA)\s*:/.test(line)
      && !line.startsWith('#EXT-X-STREAM-INF:')) {
      bindable = false;
    } else if (line.startsWith('#EXT-X-STREAM-INF:')) {
      const uri = lines[i + 1];
      if (!uri || uri.startsWith('#')) {
        bindable = false;
        continue;
      }
      const url = safeSameOriginChild(uri, base);
      const attrs = trackAttrs(line.slice('#EXT-X-STREAM-INF:'.length), streamQuoted);
      if (!attrs) return null;
      const rank = nativeRank(attrs);
      if (!url || !rank || streams.length >= maxOptions) bindable = false;
      if (url && streams.length < maxOptions) streams.push({ url, attrs, rank });
      i += 1;
    }
  }
  if (!streams.length) return null;
  const input = new TextEncoder().encode(JSON.stringify([base.href, text]));
  const digest = await crypto.subtle.digest('SHA-256', input);
  const version = Array.from(new Uint8Array(digest), (byte) => byte.toString(16).padStart(2, '0')).join('');
  const groupTracks = (groups, id) => {
    const group = groups.get(id);
    if (!group || group.defaults > 1) return [];
    const preferred = group.preferred || group.automatic;
    const tracks = preferred && !group.tracks.includes(preferred)
      ? [preferred, ...group.tracks.slice(0, maxOptions - 1)] : group.tracks;
    return tracks.map((track) => ({ ...track, id: `${version}:t${track.index}` }));
  };
  const variants = streams.map(({ url, attrs }, index) => {
    const resMatch = /^(\d{1,5})x(\d{1,5})$/i.exec(attrs.RESOLUTION || '');
    const width = resMatch ? Number(resMatch[1]) : 0;
    const height = resMatch ? Number(resMatch[2]) : 0;
    const bandwidth = Number(attrs.BANDWIDTH);
    const safeBandwidth = Number.isSafeInteger(bandwidth) && bandwidth > 0 ? bandwidth : 0;
    const label = width > 0 && height > 0
      ? formatResolution(width, height)
      : height > 0 ? `${height}p`
        : safeBandwidth > 0 ? `${Math.round(safeBandwidth / 1000)} kbps` : '';
    return {
      id: `${version}:v${index}`, label, url, width, height, bandwidth: safeBandwidth,
      audioRequired: Boolean(attrs.AUDIO),
      audio: groupTracks(audio, attrs.AUDIO), subtitles: groupTracks(subtitles, attrs.SUBTITLES),
    };
  });
  const nativeChoices = [];
  if (bindable) {
    const sorted = [...streams].sort((a, b) => {
      const order = b.rank.area - a.rank.area || b.rank.bandwidth - a.rank.bandwidth;
      return order > 0n ? 1 : order < 0n ? -1 : 0;
    });
    const binding = nativeVersion(base.href, text);
    for (const [index, entry] of variants.slice(0, visibleOptions).entries()) {
      const variant = `v1:${sorted.indexOf(streams[index])}:${binding}`;
      if (!entry.label) continue;
      nativeChoices.push({
        id: entry.id, label: entry.label, variant,
        width: entry.width, height: entry.height, bandwidth: entry.bandwidth,
      });
      for (const track of entry.audio.filter((row) => row.external && row.url && row.name).slice(0, visibleOptions)) {
        nativeChoices.push({
          id: `${entry.id}/${track.id}`, label: `${entry.label} · ${track.name}`, variant,
          track: `t1:${track.nativeIndex}:${binding}`,
          width: entry.width, height: entry.height, bandwidth: entry.bandwidth,
        });
      }
    }
  }
  return { variants, nativeChoices };
}

// Explicit projection for content-script messages. The URLs never leave the worker.
export function trackOptions(catalog) {
  const project = ({ id, name, language, default: preferred, autoselect, forced, external }) =>
    ({ id, name, language, default: preferred, autoselect, forced, external });
  return (catalog?.variants || []).map(({ id, label, audio, subtitles }) => ({
    id, label, audio: audio.filter((t) => !t.external || t.url).map(project),
    subtitles: subtitles.filter((t) => t.url).map(project),
  }));
}

export function visibleTrackOptions(catalog) {
  const cap = (tracks) => {
    const preferred = tracks.find((track) => track.default) || tracks.find((track) => track.autoselect);
    const visible = tracks.slice(0, visibleOptions);
    if (preferred && !visible.includes(preferred)) visible[visible.length - 1] = preferred;
    return visible;
  };
  return trackOptions(catalog).slice(0, visibleOptions).map(({ audio, subtitles, ...variant }) =>
    ({ ...variant, audio: cap(audio), subtitles: cap(subtitles) }));
}

export function attachTrackOptions(groups, entries, supportsTrack = false) {
  const options = new Map(entries.map((entry) => [entry.id, entry]));
  for (const group of groups) {
    const entry = options.get(group.entryId);
    if (group.protected || !entry) continue;
    if (entry.trackOptions?.length) group.trackOptions = entry.trackOptions;
    if (supportsTrack && entry.nativeChoices?.length) {
      const dur = typeof group.durationSec === 'number' && group.durationSec > 0 ? group.durationSec : 0;
      group.nativeChoices = entry.nativeChoices.map(({ id, label, width, height, bandwidth }) => {
        const est = bandwidth > 0 && dur > 0 ? Math.round((bandwidth * dur) / 8) : 0;
        const resLbl = formatResolution(width, height);
        return {
          id,
          label,
          ...(resLbl ? { resolutionLabel: resLbl } : {}),
          ...(est > 0 ? { sizeLabel: `~${formatBytes(est)}` } : {}),
        };
      });
    }
  }
}

export function isRestrictedChild(entries, url) {
  return entries.some((entry) => (entry?.protected || entry?.autoOnlyReason === 'externalAudio')
    && Array.isArray(entry.childUrls) && entry.childUrls.includes(url));
}

export async function readPlaylistText(response) {
  if (Number(response.headers?.get('content-length')) > maxPlaylist) {
    await response.body?.cancel();
    return null;
  }
  if (!response.body) {
    const text = await response.text();
    return new TextEncoder().encode(text).byteLength <= maxPlaylist ? text : null;
  }
  const reader = response.body.getReader();
  const decoder = new TextDecoder();
  const chunks = [];
  let bytes = 0;
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      bytes += value.byteLength;
      if (bytes > maxPlaylist) {
        await reader.cancel();
        return null;
      }
      chunks.push(decoder.decode(value, { stream: true }));
    }
    chunks.push(decoder.decode());
    return chunks.join('');
  } finally {
    reader.releaseLock();
  }
}

export function selectTrack(catalog, { variant, audio, mode = 'video-audio' } = {}) {
  const chosen = variant == null ? catalog?.variants[0] : catalog?.variants.find((item) => item.id === variant);
  if (!chosen) return { status: 'stale' };
  if (mode !== 'video-audio' && mode !== 'audio-only') return { status: 'unsupported' };
  const track = audio == null
    ? chosen.audio.find((item) => item.default) || chosen.audio.find((item) => item.autoselect) || chosen.audio[0]
    : chosen.audio.find((item) => item.id === audio);
  if (audio != null && !track) return { status: 'stale' };
  if ((!track && chosen.audioRequired) || (track?.external && !track.url)
    || (mode === 'audio-only' && !track?.external)) return { status: 'unsupported' };
  return { status: 'ready', variant: chosen, audio: track || null, mode };
}

// Resolve IDs against a fresh response. Callers obtain the master address from
// the active document's recorded entry, never from the selection message.
export async function verifyTrackSelection(address, selection, fetchPlaylist = fetch) {
  const master = masterUrl(address);
  if (!master) return { status: 'unavailable' };
  try {
    const response = await fetchPlaylist(master.href, {
      credentials: 'include', cache: 'no-store', redirect: 'error', referrerPolicy: 'no-referrer',
    });
    const final = masterUrl(response.url);
    if (!response.ok || final?.href !== master.href) return { status: 'unavailable' };
    const catalog = await trackCatalog(await readPlaylistText(response), final.href);
    return catalog ? selectTrack(catalog, selection) : { status: 'unavailable' };
  } catch {
    return { status: 'unavailable' };
  }
}

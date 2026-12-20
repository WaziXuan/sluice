// Pure HLS master playlist parsing for showing quality labels.
// No chrome.* APIs so the rules run under `node --test`.

export function parseAttrList(input) {
  const out = {};
  if (typeof input !== 'string') return out;
  const re = /([A-Za-z0-9-]+)=("([^"]*)"|[^,]*)/g;
  let match;
  while ((match = re.exec(input)) !== null) {
    const key = match[1].toUpperCase();
    const value = match[3] !== undefined ? match[3] : match[2].trim();
    out[key] = value;
  }
  return out;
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
      const res = /^(\d+)x(\d+)$/i.exec(attrs.RESOLUTION.trim());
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
    const attrs = parseAttrList(line.slice(colon + 1));
    const method = (attrs.METHOD || '').toUpperCase();
    if (method === '' || method === 'NONE') continue;
    const keyFormat = (attrs.KEYFORMAT || 'identity').toLowerCase();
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

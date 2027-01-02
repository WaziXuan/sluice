// Pure sniffing rules: decide whether an observed response is a downloadable
// media item. No chrome.* APIs so the rules run under `node --test`.

export const MIN_MEDIA_BYTES = 512 * 1024;

// Playlists listed by IANA or used in the wild for HLS.
const HLS_TYPES = new Set([
  'application/vnd.apple.mpegurl',
  'application/x-mpegurl',
  'application/mpegurl',
  'audio/mpegurl',
  'audio/x-mpegurl',
  'vnd.apple.mpegurl',
]);

// Segment formats are never listed as downloads of their own.
const SEGMENT_TYPES = new Set([
  'video/mp2t',
  'video/iso.segment',
  'audio/iso.segment',
  'video/vnd.dlna.mpeg-tts',
]);

const VIDEO_EXTS = new Set([
  'mp4', 'm4v', 'webm', 'mkv', 'mov', 'avi', 'flv', 'wmv', 'mpg', 'mpeg', '3gp', 'ogv',
]);
const AUDIO_EXTS = new Set([
  'mp3', 'm4a', 'aac', 'ogg', 'oga', 'opus', 'wav', 'flac', 'weba', 'wma', 'mka',
]);
const SEGMENT_EXTS = new Set(['ts', 'm4s', 'm2ts', 'm4f']);

const NON_MEDIA_TYPES = new Set([
  'application/json',
  'application/xhtml+xml',
  'application/xml',
  'application/javascript',
  'text/javascript',
]);

function cleanName(raw) {
  if (!raw) return '';
  let out = '';
  for (const ch of String(raw)) {
    const code = ch.codePointAt(0);
    if (code < 0x20 || code === 0x7f) continue;
    if (ch === '/' || ch === '\\') continue;
    out += ch;
  }
  out = out.trim().slice(0, 200);
  if (out === '.' || out === '..') return '';
  return out;
}

export function normalizeHeaders(responseHeaders) {
  const map = {};
  if (Array.isArray(responseHeaders)) {
    for (const header of responseHeaders) {
      if (!header || typeof header.name !== 'string') continue;
      const key = header.name.toLowerCase();
      const value = typeof header.value === 'string' ? header.value : '';
      map[key] = map[key] ? `${map[key]}, ${value}` : value;
    }
  } else if (responseHeaders && typeof responseHeaders === 'object') {
    for (const [key, value] of Object.entries(responseHeaders)) {
      map[key.toLowerCase()] = String(value);
    }
  }
  return map;
}

export function baseContentType(value) {
  if (typeof value !== 'string') return '';
  return value.split(';')[0].trim().toLowerCase();
}

export function extensionOf(url) {
  let parsed;
  try {
    parsed = new URL(url);
  } catch {
    return '';
  }
  const path = parsed.pathname || '';
  const segment = path.slice(path.lastIndexOf('/') + 1);
  const dot = segment.lastIndexOf('.');
  if (dot <= 0 || dot === segment.length - 1) return '';
  return segment.slice(dot + 1).toLowerCase();
}

export function fileNameFromUrl(url) {
  let parsed;
  try {
    parsed = new URL(url);
  } catch {
    return '';
  }
  const parts = parsed.pathname.split('/').filter(Boolean);
  if (parts.length === 0) return '';
  let last = parts[parts.length - 1];
  try {
    last = decodeURIComponent(last);
  } catch {
    // keep the raw segment when it is not valid percent-encoding
  }
  return cleanName(last);
}

export function contentDispositionName(value) {
  if (typeof value !== 'string' || value === '') return '';
  const extended = /filename\*\s*=\s*([^']*)''([^;]+)/i.exec(value);
  if (extended) {
    let name = extended[2].trim().replace(/^"|"$/g, '');
    try {
      name = decodeURIComponent(name);
    } catch {
      // keep as is
    }
    const cleaned = cleanName(name);
    if (cleaned) return cleaned;
  }
  const plain = /filename\s*=\s*("([^"]*)"|[^;]+)/i.exec(value);
  if (plain) {
    const raw = (plain[2] !== undefined ? plain[2] : plain[1]).trim();
    const cleaned = cleanName(raw);
    if (cleaned) return cleaned;
  }
  return '';
}

export function totalSizeFromHeaders(headers, statusCode) {
  const range = headers['content-range'];
  if (typeof range === 'string' && range !== '') {
    const match = /bytes\s+\d+-\d+\/(\d+)/i.exec(range);
    if (match) {
      const n = Number(match[1]);
      if (Number.isSafeInteger(n) && n >= 0) return n;
    }
    return null;
  }
  const length = headers['content-length'];
  if (length !== undefined && statusCode !== 206) {
    const n = Number(length);
    if (Number.isFinite(n) && n >= 0) return Math.floor(n);
  }
  return null;
}

function isSegment(contentType, ext) {
  if (SEGMENT_EXTS.has(ext)) return true;
  if (SEGMENT_TYPES.has(contentType)) return true;
  return false;
}

function isHls(contentType, ext, url) {
  if (HLS_TYPES.has(contentType)) return true;
  return ext === 'm3u8' || (ext === 'txt' && /\.m3u8\.txt$/i.test(new URL(url).pathname));
}

function isNonMedia(contentType) {
  if (contentType.startsWith('text/')) return true;
  return NON_MEDIA_TYPES.has(contentType);
}

function mediaKind(contentType, ext) {
  if (contentType.startsWith('video/')) return 'video';
  if (contentType.startsWith('audio/')) return 'audio';
  if (VIDEO_EXTS.has(ext)) return 'video';
  if (AUDIO_EXTS.has(ext)) return 'audio';
  return null;
}

/**
 * Classify one observed HTTP response.
 * Returns `{ url, kind, contentType, size, name }` or null when the response is
 * not something the popup should offer.
 */
export function sniffResponse({ url, responseHeaders, statusCode } = {}) {
  if (typeof url !== 'string' || !/^https?:\/\//i.test(url)) return null;
  if (typeof statusCode === 'number' && statusCode >= 400) return null;
  const headers = normalizeHeaders(responseHeaders);
  const contentType = baseContentType(headers['content-type']);
  const ext = extensionOf(url);
  const name = contentDispositionName(headers['content-disposition']) || fileNameFromUrl(url) || null;

  // One whole track read in ranges, unlike the numbered pieces of a stream.
  const whole = ext === 'm4s' && statusCode === 206 && !SEGMENT_TYPES.has(contentType);
  if (!whole && isSegment(contentType, ext)) return null;

  if (isHls(contentType, ext, url)) {
    return { url, kind: 'hls', contentType: contentType || null, size: null, name };
  }

  const kind = mediaKind(contentType, ext) || (whole ? 'video' : null);
  if (!kind) return null;
  // A login or error page behind a media-looking URL is not media.
  if (contentType && isNonMedia(contentType)) return null;

  const size = totalSizeFromHeaders(headers, statusCode);
  if (whole ? !(size >= MIN_MEDIA_BYTES) : size !== null && size < MIN_MEDIA_BYTES) return null;

  return { url, kind, contentType: contentType || null, size, name, ...(whole ? { track: true } : {}) };
}

/**
 * Classify a DOM media URL (<video src> or <source src>) before any HTTP
 * response is observed (e.g. preload="none"). Accepts only http(s) URLs with
 * a recognized video or HLS manifest extension.
 */
export function sniffDomMediaUrl(url) {
  if (typeof url !== 'string' || !/^https?:\/\//i.test(url)) return null;
  let parsed;
  try {
    parsed = new URL(url);
  } catch {
    return null;
  }
  if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') return null;
  const ext = extensionOf(parsed.href);
  if (!ext || SEGMENT_EXTS.has(ext) || AUDIO_EXTS.has(ext)) return null;
  const name = fileNameFromUrl(parsed.href) || null;
  if (isHls('', ext, parsed.href)) {
    return { url, kind: 'hls', name };
  }
  if (VIDEO_EXTS.has(ext)) {
    return { url, kind: 'video', name };
  }
  return null;
}

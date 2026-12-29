// Pure formatting and label helpers. No chrome.* APIs.

export function formatBytes(n) {
  if (typeof n !== 'number' || !Number.isFinite(n) || n < 0) return '';
  if (n < 1024) return `${Math.round(n)} B`;
  const units = ['KB', 'MB', 'GB', 'TB'];
  let value = n;
  let unit = -1;
  do {
    value /= 1024;
    unit += 1;
  } while (value >= 1024 && unit < units.length - 1);
  const rounded = value >= 100 ? value.toFixed(0) : value.toFixed(1);
  return `${rounded.replace(/\.0$/, '')} ${units[unit]}`;
}

export function formatDuration(seconds) {
  if (typeof seconds !== 'number' || !Number.isFinite(seconds) || seconds <= 0) return '';
  const total = Math.max(1, Math.round(seconds));
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  const pad = (n) => String(n).padStart(2, '0');
  return h > 0 ? `${h}:${pad(m)}:${pad(s)}` : `${m}:${pad(s)}`;
}

export function formatResolution(width, height) {
  const w = typeof width === 'number' && Number.isFinite(width) && width > 0 ? Math.round(width) : 0;
  const h = typeof height === 'number' && Number.isFinite(height) && height > 0 ? Math.round(height) : 0;
  if (!w && !h) return '';
  if (w > 0 && h > 0) {
    return w > h ? `${h}p` : `${w}×${h}`;
  }
  return `${h || w}p`;
}

const KIND_LABEL_KEYS = {
  hls: 'typeHls',
  video: 'typeVideo',
  audio: 'typeAudio',
};

export function kindLabelKey(kind) {
  return KIND_LABEL_KEYS[kind] || '';
}

export function hostOf(url) {
  try {
    const parsed = new URL(url);
    return parsed.host || '';
  } catch {
    return '';
  }
}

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

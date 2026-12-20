// Short-lived observations from webRequest: method, Referer, User-Agent and
// size for URLs that are about to become browser downloads. Kept in memory and
// mirrored to chrome.storage.session so a service-worker restart loses nothing.

const REQUESTS_KEY = 'requests';
const REQUEST_TTL_MS = 120 * 1000;
const MAX_REQUESTS = 80;

const cache = new Map();
let loaded = false;
let flushTimer = null;

async function load() {
  if (loaded) return;
  loaded = true;
  try {
    const stored = await chrome.storage.session.get(REQUESTS_KEY);
    const data = stored && stored[REQUESTS_KEY];
    if (!data || typeof data !== 'object') return;
    const now = Date.now();
    for (const [url, value] of Object.entries(data)) {
      if (value && typeof value === 'object' && now - (value.ts || 0) <= REQUEST_TTL_MS) {
        if (!cache.has(url)) cache.set(url, value);
      }
    }
  } catch {
    // the cache is an optimization; capture still works without it
  }
}

function prune(now = Date.now()) {
  const sorted = [...cache.entries()].sort((a, b) => (b[1].ts || 0) - (a[1].ts || 0));
  cache.clear();
  for (const [url, value] of sorted) {
    if (now - (value.ts || 0) > REQUEST_TTL_MS) continue;
    if (cache.size >= MAX_REQUESTS) break;
    cache.set(url, value);
  }
}

function scheduleFlush() {
  if (flushTimer !== null) return;
  flushTimer = setTimeout(() => {
    flushTimer = null;
    prune();
    chrome.storage.session.set({ [REQUESTS_KEY]: Object.fromEntries(cache) }).catch(() => {});
  }, 300);
}

export function recordRequest(url, patch) {
  if (typeof url !== 'string' || !/^https?:\/\//i.test(url)) return;
  const prev = cache.get(url) || {};
  const merged = { ...prev, ...patch, ts: Date.now() };
  cache.delete(url);
  cache.set(url, merged);
  scheduleFlush();
}

export async function lookupRequest(url) {
  await load();
  const info = cache.get(url);
  if (!info) return null;
  if (Date.now() - (info.ts || 0) > REQUEST_TTL_MS) return null;
  return info;
}

export function forgetRequests() {
  cache.clear();
  loaded = true;
  if (flushTimer !== null) clearTimeout(flushTimer);
  flushTimer = null;
}

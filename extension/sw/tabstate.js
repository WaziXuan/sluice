// Per-tab state kept in chrome.storage.session so nothing important lives only
// in service-worker memory: sniffed entries, DRM protection, Alt+click marks,
// the last send error, and the site preferences for the in-page button.

import { addEntry, countNew, markProtected } from '../lib/entries.js';
import { safeTitle } from '../lib/groups.js';

const ENTRIES_PREFIX = 'tabs:';
const PROTECTED_PREFIX = 'protected:';
const ALT_PREFIX = 'alt:';
const ERROR_PREFIX = 'error:';
const GEN_PREFIX = 'gen:';
const PLAYERS_PREFIX = 'players:';
const ACTIVE_PLAYER_PREFIX = 'activePlayer:';
const TITLE_PREFIX = 'title:';
const PAGE_PREFIX = 'page:';
// A single-page site often asks for the next video just before it changes its address.
const NEW_ENOUGH_MS = 5000;
const HIDDEN_SITES_KEY = 'hiddenSites';
const SAFE_THUMB_DATA_RE = /^data:image\/(?:webp|jpeg|png);base64,[A-Za-z0-9+/=]{16,16384}$/;

const session = chrome.storage.session;
const local = chrome.storage.local;

// --- serial read-modify-write for entry lists --------------------------------

let chain = Promise.resolve();

export function serialize(fn) {
  const next = chain.then(fn, fn);
  chain = next.then(() => undefined, () => undefined);
  return next;
}

export function i18n(key, fallback = '') {
  try {
    // Chrome drops a $1 that nothing is given for; the caller fills it in.
    const value = chrome.i18n.getMessage(key, ['$1']);
    return value || fallback;
  } catch {
    return fallback;
  }
}

function entriesKey(tabId) {
  return `${ENTRIES_PREFIX}${tabId}`;
}

export async function readEntries(tabId) {
  if (typeof tabId !== 'number' || tabId < 0) return [];
  try {
    const stored = await session.get(entriesKey(tabId));
    const list = stored && stored[entriesKey(tabId)];
    return Array.isArray(list) ? list : [];
  } catch {
    return [];
  }
}

export async function isTabProtected(tabId) {
  if (typeof tabId !== 'number' || tabId < 0) return false;
  try {
    const key = `${PROTECTED_PREFIX}${tabId}`;
    const stored = await session.get(key);
    return stored[key] === true;
  } catch {
    return false;
  }
}

function refreshBadge(tabId, count) {
  try {
    chrome.action.setBadgeBackgroundColor({ tabId, color: '#0F6256' }).catch(() => {});
    chrome.action.setBadgeTextColor({ tabId, color: '#FFFFFF' }).catch(() => {});
    chrome.action.setBadgeText({ tabId, text: count > 0 ? String(count) : '' }).catch(() => {});
  } catch {
    // tab gone
  }
}

export function setBadgeCount(tabId, count) {
  refreshBadge(tabId, count);
}

export function flashBadgeError(tabId, count) {
  try {
    chrome.action.setBadgeBackgroundColor({ tabId, color: '#9E2E2B' }).catch(() => {});
    chrome.action.setBadgeTextColor({ tabId, color: '#FFFFFF' }).catch(() => {});
    chrome.action.setBadgeText({ tabId, text: '!' }).catch(() => {});
    setTimeout(() => refreshBadge(tabId, count || 0), 3000);
  } catch {
    // tab gone
  }
}

export function updateTabEntries(tabId, updater) {
  if (typeof tabId !== 'number' || tabId < 0) return Promise.resolve([]);
  return serialize(async () => {
    const current = await readEntries(tabId);
    let next = await updater(current);
    if (!Array.isArray(next)) next = current;
    await session.set({ [entriesKey(tabId)]: next });
    refreshBadge(tabId, countNew(next));
    return next;
  });
}

export async function addTabEntry(tabId, entry) {
  // Enqueue before the first await so a later navigation cannot overtake this write.
  return updateTabEntries(tabId, async (list) => {
    const protectedTab = await isTabProtected(tabId);
    const next = addEntry(list, entry);
    return protectedTab ? markProtected(next) : next;
  });
}

export function markTabProtected(tabId) {
  if (typeof tabId !== 'number' || tabId < 0) return Promise.resolve();
  return serialize(async () => {
    await session.set({ [`${PROTECTED_PREFIX}${tabId}`]: true });
    const current = await readEntries(tabId);
    await session.set({ [entriesKey(tabId)]: markProtected(current) });
  });
}

export async function getTabGen(tabId) {
  if (typeof tabId !== 'number' || tabId < 0) return '1';
  try {
    const key = `${GEN_PREFIX}${tabId}`;
    const stored = await session.get(key);
    const n = typeof stored[key] === 'number' && stored[key] > 0 ? stored[key] : 1;
    return String(n);
  } catch {
    return '1';
  }
}

export async function readPlayers(tabId) {
  if (typeof tabId !== 'number' || tabId < 0) return [];
  try {
    const key = `${PLAYERS_PREFIX}${tabId}`;
    const stored = await session.get(key);
    return Array.isArray(stored[key]) ? stored[key] : [];
  } catch {
    return [];
  }
}

export async function readActivePlayerId(tabId) {
  if (typeof tabId !== 'number' || tabId < 0) return null;
  try {
    const key = `${ACTIVE_PLAYER_PREFIX}${tabId}`;
    const stored = await session.get(key);
    return typeof stored[key] === 'string' && stored[key] ? stored[key] : null;
  } catch {
    return null;
  }
}

export async function readPageTitle(tabId) {
  if (typeof tabId !== 'number' || tabId < 0) return '';
  try {
    const key = `${TITLE_PREFIX}${tabId}`;
    const stored = await session.get(key);
    return typeof stored[key] === 'string' ? stored[key] : '';
  } catch {
    return '';
  }
}

export function writeFramePlayers(tabId, { gen, frameId = 0, players = [], activePlayerId = null, pageTitle = '' } = {}) {
  if (typeof tabId !== 'number' || tabId < 0) return Promise.resolve(false);
  return serialize(async () => {
    const currentGen = await getTabGen(tabId);
    if (gen !== undefined && gen !== null && String(gen) !== '' && String(gen) !== currentGen) {
      return false;
    }
    const safeFrame = typeof frameId === 'number' ? frameId : 0;
    const existing = await readPlayers(tabId);
    const kept = existing.filter((p) => p && p.frameId !== safeFrame);
    const normalized = (Array.isArray(players) ? players : []).slice(0, 24).map((p, index) => ({
      playerId: typeof p.playerId === 'string' ? p.playerId.slice(0, 64) : '',
      frameId: safeFrame,
      title: safeTitle(p.title, 120),
      contextTitle: safeTitle(p.contextTitle, 120),
      posterTokens: Array.isArray(p.posterTokens)
        ? p.posterTokens.filter((t) => typeof t === 'string' && /^[A-Za-z0-9_-]{10,36}$/.test(t)).slice(0, 8)
        : [],
      thumbData: index < 12 && typeof p.thumbData === 'string' && SAFE_THUMB_DATA_RE.test(p.thumbData)
        ? p.thumbData
        : '',
      duration: typeof p.duration === 'number' && Number.isFinite(p.duration) && p.duration > 0 ? p.duration : null,
      videoWidth: typeof p.videoWidth === 'number' && Number.isFinite(p.videoWidth) && p.videoWidth > 0 ? Math.trunc(p.videoWidth) : null,
      videoHeight: typeof p.videoHeight === 'number' && Number.isFinite(p.videoHeight) && p.videoHeight > 0 ? Math.trunc(p.videoHeight) : null,
      srcHint: typeof p.srcHint === 'string' && /^https?:\/\//i.test(p.srcHint) ? p.srcHint.slice(0, 2048) : '',
      sources: Array.isArray(p.sources)
        ? p.sources.filter((s) => typeof s === 'string' && /^https?:\/\//i.test(s)).slice(0, 8).map((s) => s.slice(0, 2048))
        : [],
      playing: p.playing === true,
      area: typeof p.area === 'number' && Number.isFinite(p.area) ? Math.max(0, p.area) : 0,
      isBlob: p.isBlob === true,
      isCrossOrigin: safeFrame !== 0 || p.isCrossOrigin === true,
      playTs: typeof p.playTs === 'number' && Number.isFinite(p.playTs) ? p.playTs : 0,
    })).filter((p) => p.playerId);
    const patch = { [`${PLAYERS_PREFIX}${tabId}`]: [...kept, ...normalized].slice(-48) };
    // The page's own player comes first; one in a frame counts while the page has none.
    const stored = await readActivePlayerId(tabId);
    const elsewhere = !!stored && kept.some((p) => p.playerId === stored);
    if (typeof activePlayerId === 'string' && normalized.some((p) => p.playerId === activePlayerId)
      && (safeFrame === 0 || !elsewhere)) {
      patch[`${ACTIVE_PLAYER_PREFIX}${tabId}`] = activePlayerId.slice(0, 64);
    } else if (!elsewhere) {
      patch[`${ACTIVE_PLAYER_PREFIX}${tabId}`] = '';
    }
    if (safeFrame === 0) {
      const cleanedPageTitle = safeTitle(pageTitle, 120);
      if (cleanedPageTitle) {
        patch[`${TITLE_PREFIX}${tabId}`] = cleanedPageTitle;
      }
    }
    await session.set(patch);
    return true;
  });
}

function addressOf(url) {
  try {
    const { origin, pathname } = new URL(url);
    return origin === 'null' ? '' : origin + pathname;
  } catch {
    return '';
  }
}

/** The document last seen in a tab, or '' when none was noted. */
export function readDocument(tabId) {
  return serialize(async () => {
    const key = `${PAGE_PREFIX}${tabId}`;
    try {
      return (await session.get(key))[key]?.document || '';
    } catch {
      return '';
    }
  });
}

export function noteDocument(tabId, document, url) {
  return serialize(async () => {
    const key = `${PAGE_PREFIX}${tabId}`;
    const page = (await session.get(key))[key] || {};
    await session.set({ [key]: { document, address: page.address || addressOf(url) } });
  });
}

/**
 * The page changed its own address without loading anything. What was found stays, because
 * it may not be requested again; behind another path it counts as old from now on.
 */
export function noteAddress(tabId, url, now = Date.now()) {
  if (typeof tabId !== 'number' || tabId < 0) return Promise.resolve();
  return serialize(async () => {
    const key = `${PAGE_PREFIX}${tabId}`;
    const page = (await session.get(key))[key] || {};
    const address = addressOf(url);
    await session.set({ [key]: { ...page, address } });
    if (!page.address || page.address === address) return;
    const entries = await readEntries(tabId);
    await session.set({
      [entriesKey(tabId)]: entries.map((e) => (e.ts >= now - NEW_ENOUGH_MS ? e : { ...e, old: true })),
    });
    await session.remove(`${PROTECTED_PREFIX}${tabId}`);
  });
}

/** Forgets a tab's page; only what was found at `since` or later stays, and is returned. */
export function clearTab(tabId, since = 0) {
  if (typeof tabId !== 'number' || tabId < 0) return Promise.resolve([]);
  return serialize(async () => {
    let kept = [];
    try {
      if (since > 0) kept = (await readEntries(tabId)).filter((e) => e.ts >= since);
      const genKey = `${GEN_PREFIX}${tabId}`;
      const stored = await session.get(genKey);
      const nextGen = (typeof stored[genKey] === 'number' && stored[genKey] > 0 ? stored[genKey] : 1) + 1;
      await session.remove([
        entriesKey(tabId),
        `${PROTECTED_PREFIX}${tabId}`,
        `${ALT_PREFIX}${tabId}`,
        `${ERROR_PREFIX}${tabId}`,
        `${PLAYERS_PREFIX}${tabId}`,
        `${ACTIVE_PLAYER_PREFIX}${tabId}`,
        `${TITLE_PREFIX}${tabId}`,
        `${PAGE_PREFIX}${tabId}`,
      ]);
      await session.set({ [genKey]: nextGen, ...(kept.length ? { [entriesKey(tabId)]: kept } : {}) });
    } catch {
      // nothing to clear
    }
    try {
      chrome.action.setBadgeText({ tabId, text: '' }).catch(() => {});
    } catch {
      // tab gone
    }
    altMemory.delete(tabId);
    return kept;
  });
}

// --- Alt+click suppression ---------------------------------------------------

const altMemory = new Map();

export async function noteAltClick(tabId, windowMs) {
  if (typeof tabId !== 'number' || tabId < 0) return;
  const until = Date.now() + windowMs;
  altMemory.set(tabId, until);
  try {
    await session.set({ [`${ALT_PREFIX}${tabId}`]: until });
  } catch {
    // the memory copy still covers the usual case
  }
}

// Headers must decide synchronously, before onCreated can claim a handoff.
export function recentAltClick(tabId) {
  return altMemory.get(tabId) > Date.now();
}

export async function isAltSkip(tabId) {
  if (typeof tabId !== 'number' || tabId < 0) return false;
  const now = Date.now();
  if (recentAltClick(tabId)) return true;
  try {
    const key = `${ALT_PREFIX}${tabId}`;
    const stored = await session.get(key);
    return typeof stored[key] === 'number' && stored[key] > now;
  } catch {
    return false;
  }
}

// --- last send error shown in the popup --------------------------------------

export async function setTabError(tabId, message) {
  if (typeof tabId !== 'number' || tabId < 0) return;
  try {
    const key = `${ERROR_PREFIX}${tabId}`;
    if (message) await session.set({ [key]: message });
    else await session.remove(key);
  } catch {
    // optional
  }
}

export async function getTabError(tabId) {
  if (typeof tabId !== 'number' || tabId < 0) return '';
  try {
    const key = `${ERROR_PREFIX}${tabId}`;
    const stored = await session.get(key);
    return typeof stored[key] === 'string' ? stored[key] : '';
  } catch {
    return '';
  }
}

// --- per-site preference for the in-page button ------------------------------

export async function readHiddenSites() {
  try {
    const stored = await local.get(HIDDEN_SITES_KEY);
    const list = stored && stored[HIDDEN_SITES_KEY];
    return Array.isArray(list) ? list.filter((h) => typeof h === 'string') : [];
  } catch {
    return [];
  }
}

export async function setSiteHidden(host, hidden) {
  if (!host) return;
  const set = new Set(await readHiddenSites());
  if (hidden) set.add(host);
  else set.delete(host);
  try {
    await local.set({ [HIDDEN_SITES_KEY]: [...set] });
  } catch {
    // best effort
  }
}

export function hostFromUrl(url) {
  try {
    return new URL(url).hostname || '';
  } catch {
    return '';
  }
}

// --- cleanup after a browser restart -----------------------------------------

export async function clearStaleTabs(liveTabIds) {
  try {
    const all = await session.get(null);
    const remove = [];
    for (const key of Object.keys(all || {})) {
      if (
        key.startsWith(ENTRIES_PREFIX)
        || key.startsWith(PROTECTED_PREFIX)
        || key.startsWith(ALT_PREFIX)
        || key.startsWith(ERROR_PREFIX)
        || key.startsWith(GEN_PREFIX)
        || key.startsWith(PLAYERS_PREFIX)
        || key.startsWith(ACTIVE_PLAYER_PREFIX)
        || key.startsWith(TITLE_PREFIX)
        || key.startsWith(PAGE_PREFIX)
      ) {
        const id = Number(key.slice(key.indexOf(':') + 1));
        if (!liveTabIds.has(id)) remove.push(key);
      }
    }
    if (remove.length > 0) await session.remove(remove);
  } catch {
    // best effort
  }
}

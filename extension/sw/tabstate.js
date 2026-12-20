// Per-tab state kept in chrome.storage.session so nothing important lives only
// in service-worker memory: sniffed entries, DRM protection, Alt+click marks,
// the last send error, and the site preferences for the in-page button.

import { addEntry, markProtected } from '../lib/entries.js';

const ENTRIES_PREFIX = 'tabs:';
const PROTECTED_PREFIX = 'protected:';
const ALT_PREFIX = 'alt:';
const ERROR_PREFIX = 'error:';
const HIDDEN_SITES_KEY = 'hiddenSites';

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
    const value = chrome.i18n.getMessage(key);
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
    chrome.action.setBadgeBackgroundColor({ tabId, color: '#1F6F63' }).catch(() => {});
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
    chrome.action.setBadgeBackgroundColor({ tabId, color: '#B3261E' }).catch(() => {});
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
    refreshBadge(tabId, next.length);
    return next;
  });
}

export async function addTabEntry(tabId, entry) {
  const protectedTab = await isTabProtected(tabId);
  return updateTabEntries(tabId, (list) => {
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

export function clearTab(tabId) {
  if (typeof tabId !== 'number' || tabId < 0) return Promise.resolve();
  return serialize(async () => {
    try {
      await session.remove([
        entriesKey(tabId),
        `${PROTECTED_PREFIX}${tabId}`,
        `${ALT_PREFIX}${tabId}`,
        `${ERROR_PREFIX}${tabId}`,
      ]);
    } catch {
      // nothing to clear
    }
    try {
      chrome.action.setBadgeText({ tabId, text: '' }).catch(() => {});
    } catch {
      // tab gone
    }
    altMemory.delete(tabId);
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

export async function isAltSkip(tabId) {
  if (typeof tabId !== 'number' || tabId < 0) return false;
  const now = Date.now();
  const mem = altMemory.get(tabId);
  if (mem && mem > now) return true;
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

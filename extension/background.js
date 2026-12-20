// Sluice MV3 service worker: captures browser downloads, sniffs media
// responses, keeps per-tab lists in chrome.storage.session, owns the badge,
// context menu and the native messaging conversation with sluice-host.

import { ALT_SKIP_MS, buildCapture, decideCapture, runCapture } from './lib/capture.js';
import { findEntry, isDownloadable, newEntryId, publicEntry } from './lib/entries.js';
import { isProtectedPlaylist, parseMasterPlaylist, qualitySummary } from './lib/m3u8.js';
import { sniffResponse } from './lib/sniff.js';
import { hello, sendCapture } from './host.js';
import {
  addTabEntry,
  clearStaleTabs,
  clearTab,
  flashBadgeError,
  getTabError,
  hostFromUrl,
  i18n as msg,
  isAltSkip,
  markTabProtected,
  noteAltClick,
  readEntries,
  readHiddenSites,
  setSiteHidden,
  setTabError,
  updateTabEntries,
} from './sw/tabstate.js';
import { forgetRequests, lookupRequest, recordRequest } from './sw/requests.js';
import { isAllowed, openWelcome, setAllowed, whenAllowed } from './sw/consent.js';

const MENU_ID = 'sluice-download';
const REQUEST_TYPES = ['main_frame', 'sub_frame', 'media', 'xmlhttprequest', 'object', 'other'];
const lastCounts = new Map();

// --- small helpers -----------------------------------------------------------

async function getTab(tabId) {
  if (typeof tabId !== 'number' || tabId < 0) return null;
  try {
    return await chrome.tabs.get(tabId);
  } catch {
    return null;
  }
}

function notifyTab(tabId, message = { type: 'entriesChanged' }) {
  if (typeof tabId !== 'number' || tabId < 0) return;
  try {
    chrome.tabs.sendMessage(tabId, message).catch(() => {});
  } catch {
    // no content script in this tab
  }
}

function pageUrlOf(tab) {
  if (tab && typeof tab.url === 'string' && /^https?:\/\//i.test(tab.url)) return tab.url;
  return '';
}

async function publicEntriesForTab(tabId) {
  const entries = await readEntries(tabId);
  lastCounts.set(tabId, entries.length);
  return entries.map(publicEntry);
}

async function cookieHeaderFor(url) {
  try {
    const cookies = await chrome.cookies.getAll({ url });
    if (!Array.isArray(cookies) || cookies.length === 0) return '';
    // Only the header line goes to the host; it is never logged or stored.
    return cookies.map((c) => `${c.name}=${c.value}`).join('; ');
  } catch {
    return '';
  }
}

// --- HLS playlist inspection (quality + DRM/SAMPLE-AES protection) ----------

const inspectedPlaylists = new Map();

async function applyPlaylistInfo(tabId, url, info) {
  if (!info || (!info.quality && !info.protectedPlaylist)) return;
  await updateTabEntries(tabId, (list) => list.map((entry) => {
    if (!entry || entry.url !== url) return entry;
    const next = { ...entry };
    if (info.quality) next.quality = info.quality;
    if (info.protectedPlaylist) next.protected = true;
    return next;
  }));
  notifyTab(tabId);
}

async function inspectPlaylist(tabId, url) {
  let pending = inspectedPlaylists.get(url);
  if (!pending) {
    if (inspectedPlaylists.size > 200) inspectedPlaylists.clear();
    pending = (async () => {
      try {
        const response = await fetch(url, { credentials: 'include', cache: 'no-store', redirect: 'follow' });
        if (!response.ok) return null;
        const length = Number(response.headers.get('content-length') || '0');
        if (length > 2 * 1024 * 1024) return null;
        const text = await response.text();
        if (text.length > 2 * 1024 * 1024) return null;
        return {
          quality: qualitySummary(parseMasterPlaylist(text)),
          protectedPlaylist: isProtectedPlaylist(text),
        };
      } catch {
        return null;
      }
    })();
    inspectedPlaylists.set(url, pending);
  }
  const info = await pending;
  if (!info) {
    if (inspectedPlaylists.get(url) === pending) inspectedPlaylists.delete(url);
    return;
  }
  await applyPlaylistInfo(tabId, url, info);
}

// --- capture flow for browser downloads --------------------------------------

/** Chrome may put the redirect target in `finalUrl`; the backend should fetch that. */
function resolvedDownloadUrl(item) {
  if (typeof item.finalUrl === 'string' && /^https?:\/\//i.test(item.finalUrl)) return item.finalUrl;
  return item.url;
}

async function handleDownload(item) {
  const resolvedUrl = resolvedDownloadUrl(item);
  const workItem = resolvedUrl === item.url ? item : { ...item, url: resolvedUrl };
  const quick = decideCapture(workItem, {});
  if (!quick.take) return;

  const reqInfo = await lookupRequest(resolvedUrl);
  const sourceTabId = typeof item.tabId === 'number' && item.tabId >= 0
    ? item.tabId
    : (reqInfo && typeof reqInfo.tabId === 'number' && reqInfo.tabId >= 0 ? reqInfo.tabId : -1);
  const tab = await getTab(sourceTabId);
  if (tab && tab.incognito) return;
  // In an incognito window the extension runs in a split context; never capture there.
  if (chrome.extension && chrome.extension.inIncognitoContext) return;

  const initialCtx = {
    incognito: !!(tab && tab.incognito),
    altHeld: await isAltSkip(sourceTabId),
  };
  if (initialCtx.incognito) return;

  const io = {
    enrich: async () => {
      const requestMethod = reqInfo && typeof reqInfo.method === 'string'
        ? reqInfo.method.toUpperCase()
        : '';
      let size = null;
      if (reqInfo && typeof reqInfo.size === 'number' && reqInfo.size >= 0) size = reqInfo.size;
      if (size === null) {
        const entries = await readEntries(sourceTabId);
        const known = entries.find((e) => e && e.url === resolvedUrl);
        if (known && typeof known.size === 'number' && known.size > 0) size = known.size;
      }
      let referrer = '';
      if (typeof item.referrer === 'string' && /^https?:\/\//i.test(item.referrer)) referrer = item.referrer;
      if (!referrer && reqInfo && typeof reqInfo.referrer === 'string') referrer = reqInfo.referrer;
      if (!referrer) referrer = pageUrlOf(tab);
      const cookie = await cookieHeaderFor(resolvedUrl);
      return {
        postRequest: requestMethod !== '' && requestMethod !== 'GET',
        cookie,
        referrer,
        userAgent: (reqInfo && reqInfo.ua) || navigator.userAgent,
        size,
        pageTitle: tab && typeof tab.title === 'string' && tab.title !== '' ? tab.title : null,
      };
    },
    send: async (capture) => {
      const result = await sendCapture(capture);
      return result.outcome;
    },
    // Reached only after runCapture saw an explicit `ok` or `task` reply.
    cancel: async (id) => {
      await chrome.downloads.cancel(id);
    },
  };

  return runCapture(workItem, initialCtx, io);
}

// --- explicit capture (popup, page panel, context menu) ----------------------

function failureMessage(outcome) {
  if (outcome === 'timeout' || outcome === 'disconnect' || outcome === 'error') return msg('hostMissing');
  return msg('sendFail');
}

/**
 * Send one URL the user picked (`explicit: true`). When the backend does not
 * take it, the browser downloads the file itself so nothing is lost.
 */
async function captureExplicit({ url, tabId, referrer, pageTitle }) {
  if (typeof url !== 'string' || !/^https?:\/\//i.test(url)) {
    return { ok: false, outcome: 'invalid', message: msg('sendFail') };
  }
  const reqInfo = await lookupRequest(url);
  const capture = buildCapture(
    { url },
    {
      cookie: await cookieHeaderFor(url),
      referrer: (reqInfo && reqInfo.referrer) || referrer || '',
      userAgent: (reqInfo && reqInfo.ua) || navigator.userAgent,
      size: reqInfo && typeof reqInfo.size === 'number' ? reqInfo.size : null,
      pageTitle: pageTitle || null,
      explicit: true,
    },
  );
  const result = await sendCapture(capture);
  if (result.outcome === 'accept') {
    await setTabError(tabId, '');
    return { ok: true, outcome: 'accept', message: msg('sendOk') };
  }
  let fallback = false;
  try {
    // byExtensionId marks this as ours, so the downloads.onCreated listener skips it.
    await chrome.downloads.download({ url, saveAs: false });
    fallback = true;
  } catch {
    fallback = false;
  }
  const message = failureMessage(result.outcome);
  await setTabError(tabId, fallback ? message : msg('sendFail'));
  return { ok: false, outcome: result.outcome, message };
}

// --- tab lifecycle -----------------------------------------------------------

async function startupCleanup() {
  try {
    const tabs = await chrome.tabs.query({});
    await clearStaleTabs(new Set(tabs.map((t) => t.id)));
  } catch {
    // best effort
  }
}

/** Drops everything noted about pages so far. */
async function forgetAll() {
  inspectedPlaylists.clear();
  forgetRequests();
  const tabs = await chrome.tabs.query({}).catch(() => []);
  await Promise.all(tabs.map((tab) => clearTab(tab.id).catch(() => {})));
  await chrome.storage.session.clear().catch(() => {});
}

// --- listeners ---------------------------------------------------------------

chrome.tabs.onUpdated.addListener((tabId, changeInfo) => {
  if (changeInfo.url) clearTab(tabId).catch(() => {});
});

chrome.tabs.onRemoved.addListener((tabId) => {
  clearTab(tabId).catch(() => {});
});

chrome.tabs.onReplaced.addListener((addedTabId, removedTabId) => {
  clearTab(removedTabId).catch(() => {});
  clearTab(addedTabId).catch(() => {});
});

chrome.downloads.onCreated.addListener(whenAllowed((item) => {
  handleDownload(item).catch(() => {});
}));

chrome.webRequest.onBeforeRequest.addListener(
  whenAllowed((details) => {
    const patch = {};
    const method = typeof details.method === 'string' ? details.method.toUpperCase() : 'GET';
    if (method !== 'GET') patch.method = method;
    if (typeof details.tabId === 'number' && details.tabId >= 0) patch.tabId = details.tabId;
    if (Object.keys(patch).length > 0) recordRequest(details.url, patch);
  }),
  { urls: ['<all_urls>'], types: REQUEST_TYPES },
);

chrome.webRequest.onBeforeSendHeaders.addListener(
  whenAllowed((details) => {
    if (typeof details.url !== 'string' || !/^https?:\/\//i.test(details.url)) return;
    let referer = '';
    let ua = '';
    for (const header of details.requestHeaders || []) {
      const name = (header.name || '').toLowerCase();
      if (name === 'referer') referer = header.value || '';
      else if (name === 'user-agent') ua = header.value || '';
    }
    const patch = {};
    if (referer) patch.referrer = referer;
    if (ua) patch.ua = ua;
    if (typeof details.method === 'string') patch.method = details.method.toUpperCase();
    if (typeof details.tabId === 'number' && details.tabId >= 0) patch.tabId = details.tabId;
    if (Object.keys(patch).length > 0) recordRequest(details.url, patch);
  }),
  { urls: ['<all_urls>'], types: REQUEST_TYPES },
  ['requestHeaders'],
);

chrome.webRequest.onHeadersReceived.addListener(
  whenAllowed((details) => {
    const tabId = details.tabId;
    if (typeof tabId !== 'number' || tabId < 0) return;
    const sniffed = sniffResponse({
      url: details.url,
      responseHeaders: details.responseHeaders,
      statusCode: details.statusCode,
    });
    if (!sniffed) return;
    recordRequest(details.url, { size: sniffed.size, contentType: sniffed.contentType, tabId });
    const entry = {
      id: newEntryId(),
      url: sniffed.url,
      kind: sniffed.kind,
      name: sniffed.name || null,
      size: sniffed.size,
      contentType: sniffed.contentType,
      quality: null,
      ts: Date.now(),
    };
    addTabEntry(tabId, entry)
      .then(() => {
        notifyTab(tabId);
        if (sniffed.kind === 'hls') inspectPlaylist(tabId, sniffed.url).catch(() => {});
      })
      .catch(() => {});
  }),
  { urls: ['<all_urls>'], types: REQUEST_TYPES },
  ['responseHeaders'],
);

// --- context menu ------------------------------------------------------------

function createMenus() {
  try {
    chrome.contextMenus.removeAll(() => {
      chrome.contextMenus.create({
        id: MENU_ID,
        title: msg('downloadWith', 'Sluice'),
        contexts: ['link', 'image', 'video', 'audio'],
      }, () => {
        void chrome.runtime.lastError;
      });
    });
  } catch {
    // menus are optional
  }
}

chrome.runtime.onInstalled.addListener((details) => {
  if (details && details.reason === 'install') openWelcome().catch(() => {});
  createMenus();
  startupCleanup().catch(() => {});
});

chrome.runtime.onStartup.addListener(() => {
  createMenus();
  startupCleanup().catch(() => {});
});

chrome.contextMenus.onClicked.addListener(async (info, tab) => {
  if (!info || info.menuItemId !== MENU_ID) return;
  const url = info.linkUrl || info.srcUrl || '';
  if (!url) return;
  if (!(await isAllowed())) {
    openWelcome().catch(() => {});
    return;
  }
  const tabId = tab && typeof tab.id === 'number' ? tab.id : -1;
  captureExplicit({
    url,
    tabId,
    referrer: info.pageUrl || pageUrlOf(tab),
    pageTitle: tab && tab.title ? tab.title : null,
  }).then((result) => {
    if (tabId < 0) return;
    if (result.ok) notifyTab(tabId);
    else flashBadgeError(tabId, lastCounts.get(tabId) || 0);
  }).catch(() => {});
});

// --- runtime messages --------------------------------------------------------

async function handleMessage(message, sender) {
  if (!message || typeof message !== 'object' || typeof message.type !== 'string') return {};
  const senderTab = sender && sender.tab ? sender.tab : null;
  const senderTabId = senderTab && typeof senderTab.id === 'number' ? senderTab.id : -1;

  // Content scripts run inside web pages; only the extension's own pages may answer.
  const ownPage = !!sender && sender.id === chrome.runtime.id
    && typeof sender.url === 'string' && sender.url.startsWith(chrome.runtime.getURL(''));
  if (message.type === 'consent') return { allowed: await isAllowed() };
  if (message.type === 'setConsent') {
    if (!ownPage || typeof message.allowed !== 'boolean') return { allowed: await isAllowed() };
    await setAllowed(message.allowed);
    if (!message.allowed) await forgetAll();
    return { allowed: message.allowed };
  }
  if (message.type === 'openWelcome') {
    if (ownPage) await openWelcome();
    return {};
  }
  if (!(await isAllowed())) {
    return { entries: [], hidden: false, host: '', error: '', needsConsent: true, ok: false };
  }

  switch (message.type) {
    // Content script: list and site preference for the sender's tab.
    case 'getState': {
      if (senderTabId < 0) return { entries: [], hidden: false, host: '' };
      const entries = await publicEntriesForTab(senderTabId);
      const host = hostFromUrl(senderTab && senderTab.url ? senderTab.url : '');
      const hidden = host ? (await readHiddenSites()).includes(host) : false;
      return { entries, hidden, host };
    }
    // Content script: pick an entry by id; the URL never comes from the page.
    case 'downloadEntry': {
      return captureFromTab(senderTabId, message.id);
    }
    case 'altClick': {
      if (senderTabId >= 0) await noteAltClick(senderTabId, ALT_SKIP_MS);
      return {};
    }
    case 'eme': {
      if (senderTabId >= 0) {
        await markTabProtected(senderTabId);
        notifyTab(senderTabId);
      }
      return {};
    }
    case 'setHidden': {
      if (senderTabId < 0) return {};
      const host = hostFromUrl(senderTab && senderTab.url ? senderTab.url : '');
      // The page button stores its own preference in chrome.storage.local; this
      // keeps the background copy (used by the popup footer) in step.
      await setSiteHidden(host, message.hidden !== false);
      return { hidden: message.hidden !== false };
    }
    // Popup: its own tab id, because the popup is not a content script.
    case 'popupState': {
      const tabId = typeof message.tabId === 'number' ? message.tabId : -1;
      if (tabId < 0) return { entries: [], error: '', hidden: false, host: '' };
      const entries = await publicEntriesForTab(tabId);
      const tab = await getTab(tabId);
      const host = hostFromUrl(pageUrlOf(tab));
      const hidden = host ? (await readHiddenSites()).includes(host) : false;
      const error = await getTabError(tabId);
      return { entries, hidden, error, host };
    }
    case 'popupDownload': {
      const tabId = typeof message.tabId === 'number' ? message.tabId : -1;
      return captureFromTab(tabId, message.id);
    }
    case 'popupSetHidden': {
      const tabId = typeof message.tabId === 'number' ? message.tabId : -1;
      const tab = await getTab(tabId);
      const host = hostFromUrl(pageUrlOf(tab));
      await setSiteHidden(host, message.hidden !== false);
      if (tabId >= 0) notifyTab(tabId, { type: 'refresh' });
      return { host };
    }
    default:
      return {};
  }
}

/** Shared by the page panel and the popup: resolve an entry id in one tab's stored list. */
async function captureFromTab(tabId, id) {
  if (tabId < 0) return { ok: false, message: msg('sendFail') };
  const entries = await readEntries(tabId);
  const entry = findEntry(entries, id);
  if (!entry || !isDownloadable(entry)) return { ok: false, message: msg('sendFail') };
  const tab = await getTab(tabId);
  const result = await captureExplicit({
    url: entry.url,
    tabId,
    referrer: pageUrlOf(tab),
    pageTitle: tab && tab.title ? tab.title : null,
  });
  return { ok: result.ok, message: result.message };
}

chrome.runtime.onMessage.addListener((message, sender, sendResponse) => {
  handleMessage(message, sender)
    .then((result) => sendResponse(result || {}))
    .catch(() => sendResponse({ ok: false, message: msg('sendFail') }));
  return true;
});

// Query the host once on worker start so a missing host is noticed early;
// failures are expected and ignored here.
hello().catch(() => {});

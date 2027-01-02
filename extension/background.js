// Sluice MV3 service worker: captures browser downloads, sniffs media
// responses, keeps per-tab lists in chrome.storage.session, owns the badge,
// context menu and the native messaging conversation with sluice-host.

import { ALT_SKIP_MS, attachment, autoDecision, cancelAccepted, quietWindow, buildCapture, createHandovers, decideCapture, runCapture } from './lib/capture.js';
import { countNew, findEntry, isDownloadable, newEntryId, publicEntry, soundEntries } from './lib/entries.js';
import {
  bestPlayerTitle,
  buildGroups,
  canMergeSameVersion,
  isOpaqueMediaFilename,
  matchPlayerToEntry,
  rootEntriesForMatch,
  safeTitle,
  sanitizeMediaTitleForFile,
} from './lib/groups.js';
import { inspectMasterPlaylist, isProtectedPlaylist, parseMediaPlaylistInfo } from './lib/m3u8.js';
import { attachTrackOptions, isRestrictedChild, readPlaylistText, trackCatalog, visibleTrackOptions } from './lib/tracks.js';
import { allowsYouTube, followFolder } from './lib/edition.js';
import { isYouTube } from './lib/youtube.js';
import { contentDispositionName, fileNameFromUrl, normalizeHeaders, sniffDomMediaUrl, sniffResponse } from './lib/sniff.js';
import { checkHost, hello, sendCapture } from './host.js';
import { FEEDBACK_TTL_MS, createFeedbackRouter } from './sw/feedback.js';
import { createRecoveryManager, isTrustedRecoverySender } from './sw/recovery.js';
import { createCheckTracker, hasFeature } from './lib/connection.js';
import { createDiagService } from './sw/diag.js';
import {
  addTabEntry,
  clearStaleTabs,
  clearTab,
  getTabError,
  getTabGen,
  hostFromUrl,
  i18n as msg,
  isAltSkip,
  markTabProtected,
  noteAddress,
  noteAltClick,
  noteDocument,
  recentAltClick,
  readActivePlayerId,
  readDocument,
  readEntries,
  readHiddenSites,
  readPageTitle,
  readPlayers,
  setSiteHidden,
  setTabError,
  updateTabEntries,
  writeFramePlayers,
} from './sw/tabstate.js';
import { captureReceiptFromResult, forgetRequests, lookupRequest, recordRequest } from './sw/requests.js';
import { createSiteService } from './sw/sites.js';
import { isAllowed, openWelcome, setAllowed, whenAllowed } from './sw/consent.js';
import { cookieGoesAlong } from './lib/cookies.js';
import {
  POLL_INTERVAL_MS,
  TASK_PORT_NAME,
  badgeCounts,
  computeBadge,
  createTaskStore,
  isOwnPopupSender,
} from './sw/tasks.js';

const MENU_ID = 'sluice-download';
const REQUEST_TYPES = ['main_frame', 'sub_frame', 'media', 'xmlhttprequest', 'object', 'other'];
const lastCounts = new Map();
const CLICK_DEDUPE_MS = 300;
const recentExplicitClicks = new Map();
const copyGrants = new Map();
const quiet = quietWindow((enabled) => chrome.downloads.setUiOptions({ enabled }));
const handovers = createHandovers();
const popupPorts = new Set();
let pollTimer = null;
let pollBusy = false;

const taskStore = createTaskStore({
  storage: chrome.storage.local,
  connectNative: (name) => chrome.runtime.connectNative(name),
  onChange: () => { syncActiveBadge().catch(() => {}); },
});

const feedback = createFeedbackRouter({
  session: chrome.storage.session,
  local: chrome.storage.local,
  isAllowed,
  // `documentId` is the tab's load number: a page loaded since then gets nothing.
  sendToDocument: async (t, m) => {
    if (await getTabGen(t.tabId) !== t.documentId) return false;
    return chrome.tabs.sendMessage(t.tabId, m, { frameId: t.frameId }).then(() => true, () => false);
  },
  setBadge: async (b) => {
    // The task list keeps the number of downloads waiting for an answer.
    if (b.kind === 'awaiting' || b.kind === 'clear') return syncActiveBadge();
    await chrome.action.setBadgeText({ ...(b.tabId >= 0 ? { tabId: b.tabId } : {}), text: b.text });
    setTimeout(() => { (b.tabId >= 0 ? syncBadge(b.tabId) : syncActiveBadge()).catch(() => {}); }, FEEDBACK_TTL_MS);
    return undefined;
  },
  getMessage: msg,
  desktopQuietSupported: () => hasFeature(connTracker.current(), 'quiet'),
});

const recoveryManager = createRecoveryManager({ session: chrome.storage.session });
const recoveryReady = recoveryManager.restoreAfterRestart().catch(() => {});
let boundRelink = null;
let startingRelink = false;

// Site rules (task 07): exact-host preferences and the global temporary pause.
const sites = createSiteService({
  local: chrome.storage.local,
  getConnState: () => connTracker.current(),
  isAllowed,
  getTab,
});

// Recover even if the previous worker was stopped during a handoff.
isAllowed().then((yes) => { if (yes) quiet.restore(); });

async function applyBadge(tabId, summaries) {
  const entries = typeof tabId === 'number' && tabId >= 0 ? await readEntries(tabId) : [];
  const badge = computeBadge(badgeCounts(summaries, countNew(entries)));
  const target = typeof tabId === 'number' && tabId >= 0 ? { tabId } : {};
  try {
    chrome.action.setBadgeBackgroundColor?.({ ...target, color: badge.color })?.catch?.(() => {});
    chrome.action.setBadgeTextColor?.({ ...target, color: '#FFFFFF' })?.catch?.(() => {});
    chrome.action.setBadgeText?.({ ...target, text: badge.text })?.catch?.(() => {});
    const title = msg(badge.titleKey, 'Sluice');
    chrome.action.setTitle?.({ ...target, title })?.catch?.(() => {});
  } catch {
    // tab gone
  }
}

async function syncBadge(tabId) {
  const summaries = await taskStore.list();
  await applyBadge(tabId, summaries);
}

async function syncActiveBadge() {
  const summaries = await taskStore.list();
  try {
    const tabs = await chrome.tabs.query({ active: true });
    if (Array.isArray(tabs) && tabs.length > 0) {
      await Promise.all(tabs.map((t) => applyBadge(t.id, summaries)));
      return;
    }
  } catch {
    // fallback below
  }
  await applyBadge(-1, summaries);
}

async function recordAcceptedCapture(result) {
  const task = result?.message?.task;
  if (!task || !Number.isSafeInteger(task.id)) return;
  const recorded = await taskStore.recordCaptured({ correlation: result.correlation, id: task.id, task }).catch(() => null);
  result.ref = recorded?.ref;
  const candidate = result.message.candidate;
  if (Number.isSafeInteger(candidate) && candidate !== task.id) {
    result.candidateSummary = await taskStore.capturedSummary(candidate).catch(() => null);
  }
}

function broadcastPopupStatus(payload) {
  for (const port of popupPorts) {
    try {
      port.postMessage({ type: 'taskStatus', ...payload });
    } catch {
      popupPorts.delete(port);
    }
  }
}

function stopTaskPolling() {
  if (pollTimer !== null) {
    clearTimeout(pollTimer);
    pollTimer = null;
  }
  taskStore.closePort();
}

async function pollTasksOnce() {
  if (pollBusy || popupPorts.size === 0) return;
  if (!(await isAllowed())) {
    stopTaskPolling();
    return;
  }
  pollBusy = true;
  try {
    const status = await taskStore.refreshAll();
    broadcastPopupStatus(status);
    if (popupPorts.size > 0 && status.hasPollable) {
      pollTimer = setTimeout(() => {
        pollTimer = null;
        pollTasksOnce().catch(() => {});
      }, POLL_INTERVAL_MS);
    } else if (popupPorts.size === 0) {
      taskStore.closePort();
    }
  } finally {
    pollBusy = false;
  }
}

function ownPopup(sender) {
  return isOwnPopupSender(sender, chrome.runtime.id, chrome.runtime.getURL(''));
}

/** Whether one of these addresses belongs to a site this edition leaves alone. */
async function leftAlone(...addresses) {
  return addresses.some(isYouTube) && !(await allowsYouTube());
}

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
    if (message.type === 'entriesChanged') {
      chrome.runtime.sendMessage?.({ type: 'entriesChanged', tabId }).catch(() => {});
    }
  } catch {
    // no content script in this tab
  }
}

function pageUrlOf(tab) {
  if (tab && typeof tab.url === 'string' && /^https?:\/\//i.test(tab.url)) return tab.url;
  return '';
}

async function sendBrowserCapture(capture, tabId, page, options = {}) {
  const quietDesktop = (await feedback.getMode()) !== 'standard';
  const result = await handOver(capture, tabId, page, {
    ...options,
    quiet: quietDesktop,
    // It may have waited for its turn, and the user may have changed their mind meanwhile.
    wanted: async () => await isAllowed() && (!options.wanted || await options.wanted()),
  });
  if (result.outcome === 'accept') await recordAcceptedCapture(result);
  // Best effort, and never in the way of the download itself.
  tellPage(result, tabId, page).catch(() => {});
  return result;
}

/** Says on the page what became of a download that Sluice may have taken. */
async function tellPage(result, tabId, page) {
  if (!['accept', 'unknown'].includes(result.outcome)) return;
  const receipt = captureReceiptFromResult(result.correlation ?? crypto.randomUUID(), result);
  const task = result.message?.task;
  await feedback.recordCapture({
    correlation: receipt.correlation,
    tabId,
    documentId: await getTabGen(tabId),
    frameId: 0,
    url: page,
    incognito: false,
  }, receipt.outcome === 'reused' ? { ...result, outcome: 'reused', ref: receipt.ref } : result,
  task ? { name: task.file_name, state: receipt.outcome === 'awaiting' ? 'awaiting' : task.state } : null);
}

let handing = 0;
let handedAt = 0;
async function handOver(...args) {
  handing += 1;
  let holdReload = false;
  try {
    const out = await handOverNow(...args);
    holdReload = ['accept', 'unknown', 'candidate'].includes(out?.outcome);
    return out;
  } finally {
    handing -= 1;
    if (holdReload) handedAt = Date.now();
  }
}

async function handOverNow(capture, tabId, page, options) {
  const site = hostFromUrl(page);
  const binding = boundRelink;
  // A chosen sound asks for a file of its own, not for a new link of a waiting task.
  if (!binding || options.sound) return sendCapture(capture, undefined, { ...options, site });
  const attempt = recoveryManager.matchCandidate({
    sessionRef: binding.sessionRef, sourceSite: page, tabId,
  });
  if (!attempt.matched) {
    if (attempt.reason === 'attempt_in_flight' && tabId === binding.tabId) {
      return { outcome: 'busy', relinkBound: true };
    }
    if (attempt.reason === 'expired' || attempt.reason === 'no_waiting_session') boundRelink = null;
    return sendCapture(capture, undefined, { ...options, site });
  }
  const result = await sendCapture(capture, undefined, { site, relink: binding.token, wanted: options.wanted });
  await recoveryManager.finishAttempt({
    ...attempt, outcome: result.outcome === 'accept' ? 'continued' : 'kept_progress',
  });
  if (result.outcome === 'accept' && boundRelink === binding) boundRelink = null;
  return { ...result, relinkBound: true };
}

let hostFeatures = { until: 0, list: [] };
/** What the app can do. Kept for a moment, because every change on a page asks again. */
async function featuresOfHost() {
  if (hostFeatures.until < Date.now()) {
    const answer = await hello();
    hostFeatures = { until: Date.now() + 20_000, list: Array.isArray(answer?.features) ? answer.features : [] };
  }
  return hostFeatures.list;
}

/** Players number themselves per frame, so the frame becomes part of the name here. */
function playerIn(frameId, playerId) {
  if (!(frameId > 0) || typeof playerId !== 'string' || !playerId) return playerId;
  const prefix = `f${frameId}:`;
  return playerId.startsWith(prefix) ? playerId : `${prefix}${playerId}`;
}

/** An embedded page gets only what it asked for itself, or what nobody can be named for. */
function seenInFrame(entry, frameId) {
  return !(frameId > 0) || !(entry.frameId >= 0) || entry.frameId === frameId;
}

function offerSound(groups, entries) {
  for (const group of groups) {
    const entry = findEntry(entries, group.entryId);
    if (!isDownloadable(entry) || group.protected || entry.kind === 'audio') continue;
    group.soundOnly = true;
    const mates = soundEntries(entries, entry).filter((e) => !isRestrictedChild(entries, e.url));
    group.sounds = mates.map((e) => {
      const { id, name, sizeLabel } = publicEntry(e);
      return { id, label: [safeTitle(name, 40), sizeLabel].filter(Boolean).join(' · ') };
    });
  }
}

async function groupsForTab(tabId, activePlayerId = null, pageTitleOverride = '', frameId = 0) {
  const [all, players, storedActive, docGen, storedTitle] = await Promise.all([
    readEntries(tabId),
    readPlayers(tabId),
    readActivePlayerId(tabId),
    getTabGen(tabId),
    readPageTitle(tabId),
  ]);
  const mine = all.filter((entry) => seenInFrame(entry, frameId));
  const barred = await leftAlone(...mine.map((entry) => entry.url));
  const entries = barred ? mine.filter((entry) => !isYouTube(entry.url)) : mine;
  const effectiveActive = (typeof activePlayerId === 'string' && activePlayerId)
    ? activePlayerId.slice(0, 64)
    : storedActive;
  const groups = buildGroups({
    entries,
    players,
    activePlayerId: effectiveActive,
    docGen,
    pageTitle: pageTitleOverride || storedTitle || '',
  });
  const features = entries.some((entry) => isDownloadable(entry) && entry.kind !== 'audio') ? await featuresOfHost() : [];
  attachTrackOptions(groups.groups, entries, features.includes('track'));
  if (features.includes('sound')) offerSound(groups.groups, entries);
  if (!(frameId > 0)) lastCounts.set(tabId, groups.groups.length);
  return { groups, docGen };
}

/** `page` is the top page the file was asked for from, or the file itself when it was opened there. */
async function cookieHeaderFor(url, page) {
  try {
    // Chrome 116 to 118 cannot be asked for cookies kept per page.
    const cookies = await chrome.cookies.getAll({ url, partitionKey: {} })
      .then((all) => all.filter((c) => cookieGoesAlong(c, url, page)), () => chrome.cookies.getAll({ url }));
    if (!Array.isArray(cookies) || cookies.length === 0) return '';
    // Only the header line goes to the host; it is never logged or stored.
    return cookies.map((c) => `${c.name}=${c.value}`).join('; ');
  } catch {
    return '';
  }
}

// --- HLS playlist inspection (quality + DRM/SAMPLE-AES protection) ----------

// Object identity separates successive loads even when the tab URL is identical.
// Keep only in-flight request owners, never request URLs, in the request index.
const pages = new Map();
const owners = new Map();
const highlightedFrames = new Map();

function pageFor(tabId) {
  if (!pages.has(tabId)) pages.set(tabId, { token: Symbol(), playlists: new Map() });
  return pages.get(tabId);
}

function clearClicksForTab(tabId) {
  const prefix = `${tabId}:`;
  for (const key of recentExplicitClicks.keys()) {
    if (key.startsWith(prefix)) recentExplicitClicks.delete(key);
  }
  for (const key of copyGrants.keys()) {
    if (key.startsWith(prefix)) copyGrants.delete(key);
  }
}

// Tabs for which Chrome asked for a new page, and its address.
const navigating = new Map();

/** Forgets a tab's page. What was found at `since` or later already belongs to the next one. */
function resetPage(tabId, since = 0) {
  if (!since) {
    pages.get(tabId)?.playlists.clear();
    pages.delete(tabId);
  }
  highlightedFrames.delete(tabId);
  lastCounts.delete(tabId);
  clearClicksForTab(tabId);
  feedback.onTabReset(tabId);
  const cleared = clearTab(tabId, since);
  return cleared.then((kept) => {
    for (const { kind, url } of kept) {
      if (kind === 'hls') inspectPlaylist(tabId, url, pageFor(tabId)).catch(() => {});
    }
    notifyTab(tabId);
    return syncBadge(tabId).catch(() => {});
  });
}

/**
 * A page answered by its own service worker, or taken back from Chrome's memory, loads
 * without a request that could be seen here. Its script tells which document it is in.
 */
async function sawDocument({ tab, frameId, documentId, documentLifecycle, url }) {
  if (!tab || !(tab.id >= 0) || frameId !== 0 || !documentId
    || (documentLifecycle && documentLifecycle !== 'active')) return;
  const page = pageFor(tab.id);
  if (page.document === documentId) return;
  const known = page.document || await readDocument(tab.id);
  if (pages.get(tab.id) !== page || page.document === documentId) return;
  if (known && known !== documentId) resetPage(tab.id, page.since).catch(() => {});
  pageFor(tab.id).document = documentId;
  await noteDocument(tab.id, documentId, url);
}

async function applyPlaylistInfo(tabId, url, info, expectedGen = '', page = null) {
  const hasPayload = info && (
    info.choices?.length
    || info.protectedPlaylist
    || info.autoOnlyReason
    || info.childUrls?.length
    || info.resolutions?.length
    || info.durationSec != null
    || info.live
  );
  if (!hasPayload) return;
  if (!(await isAllowed()) || (page && pages.get(tabId) !== page)) return;
  if (expectedGen && (await getTabGen(tabId)) !== expectedGen) return;
  let changed = false;
  await updateTabEntries(tabId, async (list) => {
    if (!(await isAllowed()) || (page && pages.get(tabId) !== page)) return list;
    if (!Array.isArray(list) || !list.some((entry) => entry && entry.url === url)) return list;
    return list.map((entry) => {
      if (!entry || entry.url !== url) return entry;
      changed = true;
      const next = { ...entry };
      if (info.choices !== undefined) next.choices = info.choices;
      if (Array.isArray(info.childUrls)) next.childUrls = info.childUrls;
      if (Array.isArray(info.resolutions) && info.resolutions.length) next.resolutions = info.resolutions;
      if (info.durationSec != null) next.durationSec = info.durationSec;
      if (info.live) next.live = true;
      if (info.autoOnlyReason !== undefined) next.autoOnlyReason = info.autoOnlyReason || null;
      if (info.trackOptions !== undefined) next.trackOptions = info.trackOptions;
      if (info.nativeChoices !== undefined) next.nativeChoices = info.nativeChoices;
      if (info.protectedPlaylist) next.protected = true;
      return next;
    });
  });
  if (!changed || !(await isAllowed()) || (page && pages.get(tabId) !== page)) return;
  if (expectedGen && (await getTabGen(tabId)) !== expectedGen) return;
  notifyTab(tabId);
}

async function inspectChildDuration(tabId, masterUrl, childUrl, page, expectedGen) {
  try {
    const masterOrigin = new URL(masterUrl).origin;
    if (new URL(childUrl).origin !== masterOrigin) return;
    const response = await fetch(childUrl, {
      credentials: 'include',
      cache: 'no-store',
      redirect: 'error',
      referrerPolicy: 'no-referrer',
    });
    if (!response.ok || pages.get(tabId) !== page) return;
    if (new URL(response.url || childUrl).origin !== masterOrigin) return;
    const text = await readPlaylistText(response);
    if (text == null || pages.get(tabId) !== page) return;
    const mediaInfo = parseMediaPlaylistInfo(text);
    const protectedChild = isProtectedPlaylist(text);
    if (mediaInfo.durationSec == null && !mediaInfo.live && !protectedChild) return;
    await applyPlaylistInfo(tabId, masterUrl, {
      durationSec: mediaInfo.durationSec,
      live: mediaInfo.live,
      protectedPlaylist: protectedChild,
    }, expectedGen, page);
  } catch {
    // Variant playlist duration is opportunistic; master choices already applied.
  }
}

async function inspectPlaylist(tabId, url, page) {
  const startGen = getTabGen(tabId);
  const inspectedPlaylists = page.playlists;
  let pending = inspectedPlaylists.get(url);
  if (!pending) {
    if (inspectedPlaylists.size > 200) inspectedPlaylists.clear();
    pending = (async () => {
      try {
        const response = await fetch(url, { credentials: 'include', cache: 'no-store', redirect: 'follow' });
        if (!response.ok) return null;
        const text = await readPlaylistText(response);
        if (text == null) return null;
        const finalUrl = response.url || url;
        const inspected = inspectMasterPlaylist(text, finalUrl);
        const catalog = await trackCatalog(text, finalUrl);
        return {
          choices: inspected.choices.map((choice) => ({
            ...choice, id: newEntryId(),
          })),
          childUrls: inspected.childUrls,
          resolutions: inspected.resolutions,
          firstMediaUrl: inspected.firstMediaUrl,
          durationSec: inspected.durationSec,
          live: inspected.live,
          trackOptions: visibleTrackOptions(catalog),
          nativeChoices: catalog?.nativeChoices,
          autoOnlyReason: inspected.autoOnlyReason,
          protectedPlaylist: isProtectedPlaylist(text),
        };
      } catch {
        return null;
      }
    })();
    inspectedPlaylists.set(url, pending);
  }
  const [info, expectedGen] = await Promise.all([pending, startGen]);
  if (!info) {
    if (inspectedPlaylists.get(url) === pending) inspectedPlaylists.delete(url);
    return;
  }
  // The freshness check and enqueue are synchronous with respect to resetPage.
  if (pages.get(tabId) === page) {
    await applyPlaylistInfo(tabId, url, info, expectedGen, page);
    if (info.durationSec == null && !info.live && info.firstMediaUrl && info.firstMediaUrl !== url) {
      inspectChildDuration(tabId, url, info.firstMediaUrl, page, expectedGen).catch(() => {});
    }
  }
}

// --- capture flow for browser downloads --------------------------------------

/** Chrome may put the redirect target in `finalUrl`; the backend should fetch that. */
function resolvedDownloadUrl(item) {
  if (typeof item.finalUrl === 'string' && /^https?:\/\//i.test(item.finalUrl)) return item.finalUrl;
  return item.url;
}

/** The download as it is now: undefined when it is gone, null when Chrome does not say. */
async function downloadNow(id) {
  try {
    return (await chrome.downloads.search({ id }))[0];
  } catch {
    return null;
  }
}

async function handleDownload(created) {
  // The event leaves out which extension started the download; Chrome knows it already.
  const current = await downloadNow(created.id);
  if (current === undefined) return undefined;
  const item = current ? { ...created, ...current } : created;
  diagService.noteDownload(item);
  const resolvedUrl = resolvedDownloadUrl(item);
  const workItem = resolvedUrl === item.url ? item : { ...item, url: resolvedUrl };
  const quick = decideCapture(workItem, {});
  if (!quick.take || await leftAlone(resolvedUrl)) return undefined;

  const reqInfo = await lookupRequest(resolvedUrl);
  const sourceTabId = typeof item.tabId === 'number' && item.tabId >= 0
    ? item.tabId
    : (reqInfo && typeof reqInfo.tabId === 'number' && reqInfo.tabId >= 0 ? reqInfo.tabId : -1);
  const tab = await getTab(sourceTabId);
  if (tab && tab.incognito) return undefined;
  // In an incognito window the extension runs in a split context; never capture there.
  if (chrome.extension && chrome.extension.inIncognitoContext) return undefined;

  const initialCtx = {
    incognito: !!(tab && tab.incognito),
    altHeld: await isAltSkip(sourceTabId),
  };
  if (initialCtx.incognito) return undefined;
  // The top-level page decides the site; the file's own host (often a CDN) is
  // never used when a page is known.
  const observedReferrer = (typeof item.referrer === 'string' && /^https?:\/\//i.test(item.referrer))
    ? item.referrer
    : (reqInfo && typeof reqInfo.referrer === 'string' ? reqInfo.referrer : '');
  const origin = sites.originFor({ tab, referrer: observedReferrer, fileUrl: resolvedUrl });
  Object.assign(initialCtx, await sites.captureContext(origin.site, { altHeld: initialCtx.altHeld }));
  const siteCheck = autoDecision(initialCtx);
  if (!siteCheck.take) return { taken: false, reason: siteCheck.reason, canceled: false };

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
      const cookie = await cookieHeaderFor(resolvedUrl, reqInfo?.top ? resolvedUrl : pageUrlOf(tab) || resolvedUrl);
      return {
        postRequest: requestMethod !== '' && requestMethod !== 'GET',
        cookie,
        referrer,
        userAgent: (reqInfo && reqInfo.ua) || navigator.userAgent,
        size,
        fileName: reqInfo?.name,
        pageTitle: tab && typeof tab.title === 'string' && tab.title !== '' ? tab.title : null,
      };
    },
    send: async (capture) => {
      const result = await sendBrowserCapture(capture, sourceTabId, pageUrlOf(tab) || observedReferrer, {
        siteMode: initialCtx.siteMode,
        // Chrome may have finished the file while this waited; then one copy is enough.
        wanted: async () => {
          const current = await downloadNow(item.id);
          return current === null || current?.state === 'in_progress';
        },
      });
      return result.outcome;
    },
    // Reached only after runCapture saw an explicit `ok` or `task` reply.
    cancel: async (id) => {
      await cancelAccepted(chrome.downloads, id);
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
async function captureExplicit({ url, tabId, referrer, page, pageTitle, fileName, kind, selection, saveAnyway, sound }) {
  if (typeof url !== 'string' || !/^https?:\/\//i.test(url)) {
    return { ok: false, outcome: 'invalid', message: msg('sendFail') };
  }
  if (await leftAlone(url, sound?.url)) return { ok: false, outcome: 'unavailable', message: msg('siteUnavailable') };
  const describe = async (link, ownFileName) => {
    const reqInfo = await lookupRequest(link);
    return buildCapture(
      { url: link },
      {
        kind,
        cookie: await cookieHeaderFor(link, page || referrer),
        referrer: (reqInfo && reqInfo.referrer) || referrer || '',
        userAgent: (reqInfo && reqInfo.ua) || navigator.userAgent,
        size: reqInfo && typeof reqInfo.size === 'number' ? reqInfo.size : null,
        fileName: ownFileName || (reqInfo && reqInfo.name) || undefined,
        pageTitle: pageTitle || null,
        explicit: true,
      },
    );
  };
  const capture = await describe(url, fileName);
  if (sound) capture.size = null;
  const wanted = sound?.url ? { from: (await describe(sound.url)).request } : sound;
  if (!(await isAllowed())) return { ok: false, message: msg('sendFail') };
  const result = await sendBrowserCapture(capture, tabId, page || referrer, { selection, saveAnyway, sound: wanted });
  if (result.outcome === 'accept') {
    await setTabError(tabId, '');
    const receipt = captureReceiptFromResult(result.correlation, result);
    if (receipt.outcome === 'reused') {
      return { ok: true, outcome: 'reused', correlated: !!result.correlation, message: msg('dupReused') };
    }
    return { ok: true, outcome: 'accept', message: msg(receipt.possibleDuplicate ? 'dupPossible' : 'sendOk') };
  }
  if (result.outcome === 'candidate') {
    result.candidateSummary = await taskStore.capturedSummary(result.message.candidate).catch(() => null);
    const receipt = captureReceiptFromResult(result.correlation, result);
    return { ok: false, outcome: receipt.outcome, correlated: true, message: msg('dupPossible') };
  }
  if (result.outcome === 'unknown' || result.relinkBound || selection || saveAnyway || sound) {
    return { ok: false, outcome: result.outcome, message: msg(result.outcome === 'unknown' ? 'captureUnknown' : 'sendFail') };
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
  pages.clear();
  navigating.clear();
  owners.clear();
  highlightedFrames.clear();
  lastCounts.clear();
  recentExplicitClicks.clear();
  copyGrants.clear();
  boundRelink = null;
  await recoveryManager.clear();
  forgetRequests();
  const tabs = await chrome.tabs.query({}).catch(() => []);
  await Promise.all(tabs.map((tab) => clearTab(tab.id).catch(() => {})));
  stopTaskPolling();
  await taskStore.clear().catch(() => {});
  await chrome.storage.session.clear().catch(() => {});
  try {
    chrome.action.setBadgeText({ text: '' }).catch?.(() => {});
    chrome.action.setTitle?.({ title: msg('actionTitle', 'Sluice') })?.catch?.(() => {});
  } catch {
    // ignore
  }
  await Promise.all(tabs.map((tab) => {
    try {
      chrome.action.setBadgeText({ tabId: tab.id, text: '' }).catch?.(() => {});
      chrome.action.setTitle?.({ tabId: tab.id, title: msg('actionTitle', 'Sluice') })?.catch?.(() => {});
    } catch {
      // tab gone
    }
    return undefined;
  }));
}

// --- listeners ---------------------------------------------------------------

chrome.tabs.onUpdated.addListener(whenAllowed((tabId, { status, url }) => {
  if (status !== 'loading' && !url) return;
  // Chrome reports a page that only writes to its own address in the same words as a new one.
  if (navigating.delete(tabId) || !/^https?:/i.test(url || '')) resetPage(tabId).catch(() => {});
  pageFor(tabId).since = Date.now();
  if (url) {
    noteAddress(tabId, url).then(() => {
      notifyTab(tabId);
      return syncBadge(tabId);
    }).catch(() => {});
  }
}));

chrome.tabs.onRemoved.addListener((tabId) => {
  if (boundRelink?.tabId === tabId) {
    const { sessionRef } = boundRelink;
    boundRelink = null;
    recoveryManager.cancel(sessionRef, Date.now()).catch(() => {});
  }
  navigating.delete(tabId);
  resetPage(tabId).catch(() => {});
});

chrome.tabs.onReplaced.addListener((addedTabId, removedTabId) => {
  resetPage(removedTabId).catch(() => {});
  resetPage(addedTabId).catch(() => {});
});

chrome.downloads.onCreated.addListener(whenAllowed((item) => {
  const finish = quiet.claim(resolvedDownloadUrl(item));
  // This request became a file; the page stays.
  for (const [tabId, url] of navigating) if (url === resolvedDownloadUrl(item)) navigating.delete(tabId);
  handovers.begin(item.id, handleDownload(item).catch(() => {}).finally(() => finish?.()));
}));

// Comes after onCreated. Without an opinion on the name, only the moment of the answer counts.
chrome.downloads.onDeterminingFilename?.addListener((item, suggest) => {
  isAllowed().then((yes) => (yes ? handovers.over(item.id) : undefined)).finally(() => {
    try {
      suggest();
    } catch {
      // the download is gone
    }
  });
  return true;
});

function releaseRequest(details) {
  owners.delete(details.requestId);
  // No page came of it.
  if (details.type === 'main_frame' && (details.error || [204, 205].includes(details.statusCode))) {
    navigating.delete(details.tabId);
  }
}
const requestFilter = { urls: ['<all_urls>'], types: REQUEST_TYPES };
const ownRequest = (details) => typeof chrome.runtime.id === 'string'
  && details.initiator === `chrome-extension://${chrome.runtime.id}`;
chrome.webRequest.onCompleted.addListener(whenAllowed(releaseRequest), requestFilter);
chrome.webRequest.onErrorOccurred.addListener(whenAllowed(releaseRequest), requestFilter);

chrome.webRequest.onBeforeRequest.addListener(
  whenAllowed((details) => {
    if (ownRequest(details)) return;
    if (details.tabId >= 0 && details.type === 'main_frame') navigating.set(details.tabId, details.url);
    // Redirect hops keep the initial owner. Main-frame navigation starts before
    // the new page is loaded, so only bind subresources to their initiating page.
    if (details.tabId >= 0 && details.type !== 'main_frame' && details.requestId
      && !owners.has(details.requestId)) owners.set(details.requestId, pageFor(details.tabId).token);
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
    if (ownRequest(details)) return;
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
    if (details.type) patch.top = details.type === 'main_frame';
    if (typeof details.method === 'string') patch.method = details.method.toUpperCase();
    if (typeof details.tabId === 'number' && details.tabId >= 0) patch.tabId = details.tabId;
    if (Object.keys(patch).length > 0) recordRequest(details.url, patch);
  }),
  { urls: ['<all_urls>'], types: REQUEST_TYPES },
  ['requestHeaders'],
);

chrome.webRequest.onHeadersReceived.addListener(
  whenAllowed((details) => {
    if (ownRequest(details)) return;
    const tabId = details.tabId;
    if (typeof tabId !== 'number' || tabId < 0) return;
    if (!details.incognito && !chrome.extension?.inIncognitoContext && !recentAltClick(tabId)
      && attachment(details)) {
      quiet.prepare(details.url);
    }
    // The site's own name for the file; the address often says something else.
    const name = contentDispositionName(normalizeHeaders(details.responseHeaders)['content-disposition']);
    if (name && !name.includes('\uFFFD')) recordRequest(details.url, { name });
    const owner = owners.get(details.requestId);
    if (owner && owner !== pages.get(tabId)?.token) return;
    const sniffed = sniffResponse({
      url: details.url,
      responseHeaders: details.responseHeaders,
      statusCode: details.statusCode,
    });
    if (!sniffed) return;
    recordRequest(details.url, { size: sniffed.size, contentType: sniffed.contentType, tabId });
    let etag = '';
    let lastModified = '';
    for (const h of details.responseHeaders || []) {
      const k = (h.name || '').toLowerCase();
      if (k === 'etag') etag = String(h.value || '').slice(0, 128);
      else if (k === 'last-modified') lastModified = String(h.value || '').slice(0, 128);
    }
    const entry = {
      id: newEntryId(),
      url: sniffed.url,
      kind: sniffed.kind,
      name: sniffed.name || null,
      ...(sniffed.track ? { track: true } : {}),
      size: sniffed.size,
      contentType: sniffed.contentType,
      etag,
      lastModified,
      frameId: typeof details.frameId === 'number' ? details.frameId : 0,
      quality: null,
      ts: Date.now(),
    };
    const page = pageFor(tabId);
    // Decided at once for all others, so that they stay in order.
    const added = [details.url, details.initiator, details.documentUrl].some(isYouTube)
      ? allowsYouTube().then((yes) => yes && pages.get(tabId) === page && addTabEntry(tabId, entry).then(() => true))
      : addTabEntry(tabId, entry).then(() => true);
    added
      .then((yes) => {
        if (!yes || pages.get(tabId) !== page) return;
        notifyTab(tabId);
        syncBadge(tabId).catch(() => {});
        if (sniffed.kind === 'hls') inspectPlaylist(tabId, sniffed.url, page).catch(() => {});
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
    page: pageUrlOf(tab),
    pageTitle: tab && tab.title ? tab.title : null,
  }).then((result) => {
    if (tabId < 0) return;
    if (result.ok) notifyTab(tabId);
    else {
      try {
        chrome.action.setBadgeBackgroundColor?.({ tabId, color: '#9E2E2B' })?.catch?.(() => {});
        chrome.action.setBadgeTextColor?.({ tabId, color: '#FFFFFF' })?.catch?.(() => {});
        chrome.action.setBadgeText?.({ tabId, text: '!' })?.catch?.(() => {});
        setTimeout(() => { syncBadge(tabId).catch(() => {}); }, 3000);
      } catch {
        // tab gone
      }
    }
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
    const op = ++consentOp;
    inFlightCheck = null;
    if (!message.allowed) {
      connTracker.setConsent(false, { extensionVersion: extensionVersion() });
      diagService.setConsent(false);
    }
    await setAllowed(message.allowed);
    if (op === consentOp) {
      connTracker.setConsent(message.allowed, { extensionVersion: extensionVersion() });
    }
    if (!message.allowed) { await quiet.restore(); await feedback.revokeConsent().catch(() => {}); await forgetAll(); }
    return { allowed: message.allowed };
  }
  if (message.type === 'openWelcome') {
    if (ownPage) await openWelcome();
    return {};
  }
  if (message.type === 'getFeedbackMode' || message.type === 'setFeedbackMode') {
    return ownPage ? feedback.handleModeMessage(message, { ownPage }) : {};
  }
  if (message.type === 'connectionStatus') {
    if (!ownPage) return {};
    const op = consentOp;
    const allowed = await isAllowed();
    const extVer = extensionVersion();
    if (op !== consentOp) return connTracker.current();
    return connTracker.setConsent(allowed, { extensionVersion: extVer });
  }
  if (message.type === 'connectionCheck') {
    if (!ownPage) return {};
    return runConnectionCheck();
  }
  if (message.type === 'diagStatus') {
    if (!ownPage) return {};
    return diagService.status();
  }
  if (message.type === 'diagCheck') {
    if (!ownPage) return {};
    return diagService.check();
  }
  if (!(await isAllowed())) {
    return { entries: [], hidden: false, host: '', error: '', needsConsent: true, ok: false };
  }
  await sawDocument(sender ?? {});

  switch (message.type) {
    case 'reportPlayers': {
      if (senderTabId < 0) return { ok: false };
      const gen = await getTabGen(senderTabId);
      if (typeof message.docGen === 'string' && message.docGen && message.docGen !== gen) {
        return { ok: false, stale: true, docGen: gen };
      }
      const safeFrame = typeof sender.frameId === 'number' ? sender.frameId : 0;
      const pageTitle = safeFrame === 0 && senderTab && typeof senderTab.title === 'string' ? senderTab.title : '';
      const reportedPlayers = (Array.isArray(message.players) ? message.players : [])
        .map((p) => ({ ...p, playerId: playerIn(safeFrame, p?.playerId) }));
      const page = pageFor(senderTabId);
      const ok = await writeFramePlayers(senderTabId, {
        gen,
        frameId: safeFrame,
        players: reportedPlayers,
        activePlayerId: playerIn(safeFrame, message.activePlayerId),
        pageTitle,
      });
      if (ok && pages.get(senderTabId) === page) {
        const existing = await readEntries(senderTabId);
        const seen = new Set();
        const seededHls = [];
        let seededCount = 0;
        for (const p of reportedPlayers) {
          const rawUrls = [];
          if (typeof p?.srcHint === 'string' && p.srcHint) rawUrls.push(p.srcHint);
          if (Array.isArray(p?.sources)) {
            for (const s of p.sources) {
              if (typeof s === 'string' && s) rawUrls.push(s);
            }
          }
          for (const rawUrl of rawUrls.slice(0, 8)) {
            const sniffed = sniffDomMediaUrl(rawUrl);
            if (!sniffed || seen.has(sniffed.url)) continue;
            seen.add(sniffed.url);
            if (await leftAlone(sniffed.url)) continue;
            if (pages.get(senderTabId) !== page || (await getTabGen(senderTabId)) !== gen) break;
            const probe = { url: sniffed.url, kind: sniffed.kind, frameId: safeFrame };
            const dup = existing.some((entry) => entry && (
              entry.url === sniffed.url || canMergeSameVersion(entry, probe).merge
            ));
            if (dup) continue;
            const entry = {
              id: newEntryId(),
              url: sniffed.url,
              kind: sniffed.kind,
              name: sniffed.name,
              size: null,
              contentType: null,
              etag: '',
              lastModified: '',
              frameId: safeFrame,
              quality: null,
              ts: Date.now(),
            };
            await addTabEntry(senderTabId, entry);
            existing.push(entry);
            seededCount += 1;
            if (sniffed.kind === 'hls') seededHls.push(sniffed.url);
          }
        }
        if (seededCount > 0 && pages.get(senderTabId) === page) {
          notifyTab(senderTabId);
          syncBadge(senderTabId).catch(() => {});
          for (const hlsUrl of seededHls) {
            inspectPlaylist(senderTabId, hlsUrl, page).catch(() => {});
          }
        }
      }
      return { ok, docGen: gen };
    }
    // Content script: list and site preference for the sender's tab.
    case 'getState': {
      if (senderTabId < 0) return { entries: [], hidden: false, host: '', docGen: '' };
      const pageTitle = senderTab && typeof senderTab.title === 'string' ? senderTab.title : '';
      const { groups, docGen } = await groupsForTab(senderTabId, playerIn(sender.frameId, message.playerId), pageTitle, sender.frameId);
      const host = hostFromUrl(senderTab && senderTab.url ? senderTab.url : '');
      const hidden = host ? (await readHiddenSites()).includes(host) : false;
      const site = await sites.viewFor(host);
      return {
        entries: groups.groups,
        groups,
        current: groups.current,
        others: groups.others,
        confirmed: groups.confirmed,
        docGen,
        hidden,
        host,
        site,
      };
    }
    // Content script: pick an entry by id; the URL never comes from the page.
    case 'downloadEntry': {
      return captureFromTab(senderTabId, message.id, message.choice, {
        docGen: message.docGen,
        playerId: playerIn(sender.frameId, message.playerId),
        frameId: sender.frameId,
        sound: typeof message.sound === 'string' ? message.sound : '',
      });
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
      if (!ownPage) return { entries: [], error: '', hidden: false, host: '', docGen: '' };
      const tabId = typeof message.tabId === 'number' ? message.tabId : -1;
      if (tabId < 0) return { entries: [], error: '', hidden: false, host: '', docGen: '' };
      const tab = await getTab(tabId);
      const pageTitle = tab && typeof tab.title === 'string' ? tab.title : '';
      const { groups, docGen } = await groupsForTab(tabId, null, pageTitle);
      const host = hostFromUrl(pageUrlOf(tab));
      const hidden = host ? (await readHiddenSites()).includes(host) : false;
      const error = await getTabError(tabId);
      const site = await sites.viewFor(host);
      return {
        entries: groups.groups,
        groups,
        current: groups.current,
        others: groups.others,
        confirmed: groups.confirmed,
        docGen,
        hidden,
        error,
        unavailable: await leftAlone(pageUrlOf(tab)),
        host,
        site,
      };
    }
    // Site rules (task 07): own popup only, and only after the consent gate above.
    case 'siteSetRule': {
      if (!ownPage) return { ok: false };
      return sites.setRuleForTab(message.tabId, message.mode);
    }
    case 'siteDeleteRule': {
      if (!ownPage) return { ok: false };
      return sites.deleteRuleForTab(message.tabId);
    }
    case 'sitePause': {
      if (!ownPage) return { ok: false };
      return sites.pause(message.tabId);
    }
    case 'siteResume': {
      if (!ownPage) return { ok: false };
      return sites.resume(message.tabId);
    }
    case 'siteClearPreferences': {
      if (!ownPage) return { ok: false };
      return sites.clearPreferences();
    }
    case 'popupDownload': {
      if (!ownPage) return { ok: false, message: msg('sendFail') };
      const tabId = typeof message.tabId === 'number' ? message.tabId : -1;
      return captureFromTab(tabId, message.id, message.choice, {
        docGen: message.docGen, popup: true, saveAnyway: message.saveAnyway === true,
        sound: typeof message.sound === 'string' ? message.sound : '',
      });
    }
    case 'popupHighlight': {
      if (!ownPage) return { ok: false };
      const tabId = typeof message.tabId === 'number' ? message.tabId : -1;
      if (tabId < 0) return { ok: false };
      const raw = typeof message.playerId === 'string' ? message.playerId.slice(0, 64) : '';
      if (!raw) {
        highlightedFrames.delete(tabId);
        try {
          await chrome.tabs.sendMessage(tabId, { type: 'highlightPlayer', playerId: '' });
        } catch {
          // Tab may have closed.
        }
        return { ok: true };
      }
      const m = /^f(\d+):(.+)$/.exec(raw);
      const frameId = m ? Number(m[1]) : 0;
      const localId = m ? m[2] : raw;
      const prevFrame = highlightedFrames.get(tabId);
      if (prevFrame !== undefined && prevFrame !== frameId) {
        chrome.tabs.sendMessage(tabId, { type: 'highlightPlayer', playerId: '' }, { frameId: prevFrame }).catch(() => {});
      }
      highlightedFrames.set(tabId, frameId);
      try {
        await chrome.tabs.sendMessage(tabId, { type: 'highlightPlayer', playerId: localId }, { frameId });
      } catch {
        // Tab or frame may have closed.
      }
      return { ok: true };
    }
    case 'popupSetHidden': {
      if (!ownPage) return { host: '' };
      const tabId = typeof message.tabId === 'number' ? message.tabId : -1;
      const tab = await getTab(tabId);
      const host = hostFromUrl(pageUrlOf(tab));
      await setSiteHidden(host, message.hidden !== false);
      if (tabId >= 0) notifyTab(tabId, { type: 'refresh' });
      return { host };
    }
    case 'taskList': {
      if (!ownPopup(sender)) return { ok: false, outcome: 'forbidden', tasks: [] };
      return taskStore.status();
    }
    case 'taskRefresh': {
      if (!ownPopup(sender)) return { ok: false, outcome: 'forbidden', tasks: [] };
      const status = await taskStore.refreshAll();
      broadcastPopupStatus(status);
      return status;
    }
    case 'taskAction': {
      if (!ownPopup(sender)) return { ok: false, outcome: 'forbidden' };
      const result = await taskStore.runAction(message);
      const status = await taskStore.status();
      broadcastPopupStatus(status);
      return result;
    }
    case 'taskOpenDesktop': {
      if (!ownPopup(sender)) return { ok: false, outcome: 'forbidden' };
      return taskStore.openDesktop();
    }
    case 'recoveryStatus': {
      if (!isTrustedRecoverySender(sender, chrome.runtime.id, chrome.runtime.getURL(''))) {
        return { ok: false, outcome: 'forbidden', session: null };
      }
      await recoveryReady;
      const features = (await hello())?.features;
      return { ok: true, session: recoveryManager.status(), supported: Array.isArray(features) && features.includes('relink') };
    }
    case 'recoveryStart': {
      if (!ownPopup(sender) || startingRelink) return { ok: false };
      startingRelink = true;
      try {
        await recoveryReady;
        if (boundRelink && (recoveryManager.status()?.deadline ?? 0) > Date.now()) return { ok: false };
        boundRelink = null;
        const tab = await getTab(message.tabId);
        const page = pageUrlOf(tab);
        if (!tab || tab.incognito || !hostFromUrl(page)) return { ok: false };
        const result = await taskStore.awaitLink(message.ref);
        if (!result || !(await isAllowed())) return { ok: false };
        const current = await getTab(tab.id);
        if (!current || pageUrlOf(current) !== page || current.incognito) return { ok: false };
        const session = await recoveryManager.start({
          taskRef: result.summary.ref, taskRev: result.summary.rev,
          sourceSite: page, tabId: tab.id, savedBytes: result.summary.received, fileName: result.summary.name,
        });
        boundRelink = { sessionRef: session.sessionRef, tabId: tab.id, token: result.token };
        return { ok: true, session };
      } finally {
        startingRelink = false;
      }
    }
    case 'recoveryStop': {
      if (!isTrustedRecoverySender(sender, chrome.runtime.id, chrome.runtime.getURL(''))) {
        return { ok: false, outcome: 'forbidden' };
      }
      await recoveryReady;
      const stopped = await recoveryManager.cancel(message.sessionRef, Date.now());
      if (stopped && boundRelink?.sessionRef === message.sessionRef) boundRelink = null;
      return { ok: stopped, session: recoveryManager.status() };
    }
    default:
      return {};
  }
}

/** Shared by the page panel and the popup: resolve an entry id in one tab's stored list. */
async function captureFromTab(tabId, id, choice, { docGen, playerId, popup, saveAnyway, sound = '', frameId = 0 } = {}) {
  if (tabId < 0) return { ok: false, message: msg('sendFail') };
  const hasDocGen = typeof docGen === 'string' && docGen !== '';
  const hasPlayerId = typeof playerId === 'string' && playerId !== '';
  const [currentGen, players, entries, storedActive] = await Promise.all([
    getTabGen(tabId),
    readPlayers(tabId),
    readEntries(tabId),
    readActivePlayerId(tabId),
  ]);
  if (hasDocGen) {
    if (docGen !== currentGen) return { ok: false, message: msg('sendFail') };
  } else if (Number(currentGen) > 1 || players.length > 1 || hasPlayerId) {
    return { ok: false, message: msg('sendFail') };
  }
  const entry = findEntry(entries, id);
  if (!entry || !isDownloadable(entry) || !seenInFrame(entry, frameId)) return { ok: false, message: msg('sendFail') };
  // Only 'only' or the id of an entry offered for this one; never an address.
  const soundFrom = (list, main) => soundEntries(list, main).find((e) => e.id === sound && !isRestrictedChild(list, e.url));
  const mate = sound && sound !== 'only' ? soundFrom(entries, entry) : null;
  if (sound && (sound === 'only' ? entry.kind === 'audio' : !mate)) return { ok: false, message: msg('sendFail') };
  if (isRestrictedChild(entries, entry.url)) {
    return { ok: false, message: msg('sendFail') };
  }
  const rootEntries = rootEntriesForMatch(entries);
  const matchCtx = { allPlayers: players, allEntries: rootEntries };
  if (hasPlayerId) {
    const player = players.find((p) => p && p.playerId === playerId);
    if (!player) return { ok: false, message: msg('sendFail') };
    const matchesClaimed = matchPlayerToEntry(player, entry, matchCtx).reliable;
    const matchesOther = players.some((p) => p && p.playerId !== playerId && matchPlayerToEntry(p, entry, matchCtx).reliable);
    if (!matchesClaimed && matchesOther) return { ok: false, message: msg('sendFail') };
  }
  let url = entry.url;
  const native = entry.nativeChoices?.find((item) => item.id === choice);
  if (choice !== undefined && choice !== '') {
    if (!native && entry.autoOnlyReason) return { ok: false, message: msg('sendFail') };
    const selected = native || (entry.kind === 'hls' && findEntry(entry.choices, choice));
    if (!selected || entries.some((e) => e.url === selected.url && e.protected)) {
      return { ok: false, message: msg('sendFail') };
    }
    if (!native) url = selected.url;
  }
  const dedupeKey = `${tabId}:${id}:${choice || ''}:${sound}`;
  const now = Date.now();
  if (saveAnyway) {
    const grant = copyGrants.get(dedupeKey);
    if (!popup || grant?.generation !== currentGen || !(grant.expires > now)) {
      return { ok: false, message: msg('sendFail') };
    }
    copyGrants.delete(dedupeKey);
  }
  const prevClick = recentExplicitClicks.get(dedupeKey);
  if (!saveAnyway && typeof prevClick === 'number' && now - prevClick < CLICK_DEDUPE_MS) {
    return { ok: false, duplicate: true, message: msg('groupDuplicate', msg('sendFail')) };
  }
  if (recentExplicitClicks.size >= 100) {
    for (const [k, ts] of recentExplicitClicks.entries()) {
      if (now - ts >= CLICK_DEDUPE_MS) recentExplicitClicks.delete(k);
    }
  }
  recentExplicitClicks.set(dedupeKey, now);
  const tab = await getTab(tabId);
  const [latestGen, latestEntries] = await Promise.all([getTabGen(tabId), readEntries(tabId)]);
  const latestEntry = findEntry(latestEntries, id);
  if ((hasDocGen && docGen !== latestGen) || (!hasDocGen && Number(latestGen) > 1)
    || !latestEntry || !isDownloadable(latestEntry) || isRestrictedChild(latestEntries, url)
    || isRestrictedChild(latestEntries, latestEntry.url)
    || (mate && soundFrom(latestEntries, latestEntry)?.url !== mate.url)
    || (native && (latestEntry.url !== url || !latestEntry.nativeChoices?.some((item) => item.id === native.id
      && item.variant === native.variant && item.track === native.track)))
    || (!native && choice && !latestEntry.choices?.some((item) => item.id === choice && item.url === url))) {
    recentExplicitClicks.delete(dedupeKey);
    return { ok: false, message: msg('sendFail') };
  }
  const reqInfo = await lookupRequest(url);
  const rawCandidate = (reqInfo && reqInfo.name) || entry.name || fileNameFromUrl(url) || '';
  const opaqueName = isOpaqueMediaFilename(rawCandidate);
  const claimedPlayer = hasPlayerId ? players.find((p) => p && p.playerId === playerId) : null;
  const activePlayer = storedActive ? players.find((p) => p && p.playerId === storedActive) : null;
  const matchedPlayer = (claimedPlayer && matchPlayerToEntry(claimedPlayer, entry, matchCtx).reliable ? claimedPlayer : null)
    || (activePlayer && matchPlayerToEntry(activePlayer, entry, matchCtx).reliable ? activePlayer : null)
    || players.find((p) => p && matchPlayerToEntry(p, entry, matchCtx).reliable)
    || null;
  const cardTitle = opaqueName ? bestPlayerTitle(matchedPlayer) : '';
  const canUsePageTitle = matchedPlayer
    ? players.length <= 1
    : (players.length === 0 && rootEntries.length <= 1);
  const singlePageTitle = (!cardTitle && opaqueName && canUsePageTitle && tab && tab.title)
    ? safeTitle(tab.title, 120)
    : '';
  const chosenTitle = sanitizeMediaTitleForFile(cardTitle || singlePageTitle, 120);
  const result = await captureExplicit({
    url,
    kind: entry.kind === 'hls' ? 'hls' : undefined,
    tabId,
    referrer: pageUrlOf(tab),
    page: pageUrlOf(tab),
    fileName: chosenTitle || undefined,
    pageTitle: chosenTitle || (tab && tab.title ? tab.title : null),
    selection: native ? { variant: native.variant, ...(native.track ? { track: native.track } : {}) } : undefined,
    saveAnyway,
    sound: mate ? { url: mate.url } : sound || undefined,
  });
  const canSaveAnyway = popup && ['reused', 'candidate'].includes(result.outcome) && result.correlated;
  if (canSaveAnyway) {
    if (copyGrants.size >= 100) copyGrants.delete(copyGrants.keys().next().value);
    copyGrants.set(dedupeKey, { generation: currentGen, expires: Date.now() + 60_000 });
  }
  return { ok: result.ok, message: result.message, ...(canSaveAnyway ? { canSaveAnyway: true } : {}) };
}

const connTracker = createCheckTracker();
let consentOp = 0;
let inFlightCheck = null;
const diagService = createDiagService({
  storage: chrome.storage.session,
  isAllowed,
  getExtensionVersion: extensionVersion,
  getRuntimeId: () => chrome.runtime.id || null,
  now: () => Date.now(),
});

function extensionVersion() {
  try {
    return chrome.runtime.getManifest().version || null;
  } catch {
    return null;
  }
}

async function runConnectionCheck() {
  const extVer = extensionVersion();
  const op = consentOp;
  if (inFlightCheck && inFlightCheck.op === op) return inFlightCheck.promise;
  const allowed = await isAllowed();
  if (op !== consentOp) return connTracker.current();
  if (!allowed) {
    return connTracker.setConsent(false, { extensionVersion: extVer });
  }
  if (inFlightCheck && inFlightCheck.op === op) return inFlightCheck.promise;
  const token = connTracker.beginCheck({ consent: true, extensionVersion: extVer });
  const promise = (async () => {
    const raw = await checkHost();
    const stillAllowed = await isAllowed();
    if (op !== consentOp || !stillAllowed) {
      return stillAllowed
        ? connTracker.current()
        : connTracker.setConsent(false, { extensionVersion: extVer });
    }
    const result = connTracker.applyResult(token, raw, {
      consent: true,
      extensionVersion: extVer,
      now: Date.now(),
    });
    return result.state;
  })().finally(() => {
    if (inFlightCheck && inFlightCheck.promise === promise) inFlightCheck = null;
  });
  inFlightCheck = { op, promise };
  return promise;
}

chrome.runtime.onMessage.addListener((message, sender, sendResponse) => {
  handleMessage(message, sender)
    .then((result) => sendResponse(result || {}))
    .catch(() => sendResponse({ ok: false, message: msg('sendFail') }));
  return true;
});

const lookInFolder = followFolder({
  busy: () => handing > 0 || Date.now() - handedAt < 10_000 || handovers.busy()
    || popupPorts.size > 0 || startingRelink || boundRelink !== null,
});
// Check on window focus transitions (both blur and return from Sluice Settings) while idle.
chrome.windows?.onFocusChanged.addListener(() => { lookInFolder(); });

// No native handshake runs on worker start: nothing is read before consent,
// and no background polling/heartbeat is started.

chrome.tabs.onActivated?.addListener(whenAllowed(({ tabId }) => {
  syncBadge(tabId).catch(() => {});
}));

chrome.runtime.onConnect?.addListener((port) => {
  if (!port || port.name !== TASK_PORT_NAME) return;
  if (!ownPopup(port.sender)) {
    try { port.disconnect(); } catch { /* ignore */ }
    return;
  }
  popupPorts.add(port);
  port.onDisconnect.addListener(() => {
    popupPorts.delete(port);
    if (popupPorts.size === 0) stopTaskPolling();
  });
  if (pollTimer === null && !pollBusy) {
    pollTasksOnce().catch(() => {});
  }
});

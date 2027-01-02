// Sluice popup: lists what the service worker sniffed for the active tab,
// and provides a Tasks tab for downloads handed over by this browser profile.
// Every dynamic string goes in through textContent; the page URL is never shown
// or sent from here — only entry ids and opaque task refs.

import { createStatusGate, createTasksView } from './tasks.js';
import { createRecoveryBanner } from './recovery.js';
import { TASK_PORT_NAME } from '../sw/tasks.js';

import { initConnectionBar } from './connection.js';
import { initDiagPanel } from './diag.js';
import { addOptions } from '../lib/edition.js';
import { fillSiteLabels, initSiteSection } from './sites.js';

const $ = (id) => document.getElementById(id);

function msg(key, fallback = '') {
  try {
    // Chrome drops a $1 that nothing is given for; the caller fills it in.
    const value = chrome.i18n.getMessage(key, ['$1']);
    return value || fallback;
  } catch {
    return fallback;
  }
}

let activeTabId = -1;
let currentEntries = [];
let currentState = null;
let buttonHidden = false;
let floating = true;
let noticeTimer = null;
const connBar = initConnectionBar({
  getEl: $,
  msg,
  getExtensionVersion: () => { try { return chrome.runtime.getManifest().version || ''; } catch { return ''; } },
  sendMessage: (m) => chrome.runtime.sendMessage(m),
  onOpenFailed: () => showNotice(msg('startFailed')),
});
const diagPanel = initDiagPanel({
  getEl: $,
  msg,
  createEl: (tag) => document.createElement(tag),
  sendMessage: (m) => chrome.runtime.sendMessage(m),
});

let activePanel = 'page';
let taskPort = null;
let tasksView = null;
let recoveryBanner = null;
let relinkSupported = false;
const siteSection = initSiteSection({
  getEl: $,
  msg,
  sendMessage: (m) => chrome.runtime.sendMessage(m),
  getTabId: () => activeTabId,
  onChanged: (result) => {
    if (result && result.ok === false) showNotice(msg('sendFail'));
  },
});

/** A message over the status line. `tone` is ok, warn or danger; an action keeps it open. */
function showNotice(text, tone = 'danger', action = null) {
  const el = $('notice');
  if (noticeTimer !== null) clearTimeout(noticeTimer);
  noticeTimer = null;
  el.textContent = '';
  el.hidden = !text;
  if (!text) return;
  el.dataset.tone = tone;
  const add = (tag, className, words) => {
    const node = document.createElement(tag);
    node.className = className;
    node.textContent = words;
    el.appendChild(node);
    return node;
  };
  add('span', 'notice-text', text);
  if (action) {
    const button = add('button', 'task-btn', msg('dupSaveAnyway'));
    button.type = 'button';
    button.addEventListener('click', () => { showNotice(''); action(); }, { once: true });
  }
  const close = add('button', 'notice-close', '');
  close.type = 'button';
  close.title = msg('close');
  close.setAttribute('aria-label', close.title);
  close.addEventListener('click', () => showNotice(''));
  if (!action) hideNoticeLater(tone === 'ok' ? 3500 : 7000);
}

function hideNoticeLater(ms) {
  noticeTimer = setTimeout(() => {
    // Not while it is being read or its button has the focus.
    if ($('notice').matches(':hover, :focus-within')) hideNoticeLater(1000);
    else showNotice('');
  }, ms);
}

/** How a new download is announced; the worker keeps the choice. */
async function initFeedbackMode() {
  const select = $('feedbackMode');
  $('feedbackModeLabel').textContent = msg('feedbackModeLabel');
  const names = { standard: 'feedbackModeStandard', quiet: 'feedbackModeQuiet', silent: 'feedbackModeSilent' };
  for (const option of select.options) option.textContent = msg(names[option.value]);
  const show = (state) => { select.value = state?.mode in names ? state.mode : 'standard'; };
  let kept = null;
  const keep = (state) => { kept = state; show(state); };
  select.addEventListener('change', () => {
    chrome.runtime.sendMessage({ type: 'setFeedbackMode', mode: select.value })
      .then(keep, () => { show(kept); showNotice(msg('settingFail')); });
  });
  keep(await chrome.runtime.sendMessage({ type: 'getFeedbackMode' }).catch(() => null));
}

function renderFooter() {
  const foot = $('foot');
  const toggle = $('toggleButton');
  $('floatingLabel').textContent = msg('floatingLabel');
  $('floating').checked = floating;
  toggle.hidden = !floating;
  toggle.textContent = buttonHidden ? msg('showButton') : msg('panelHide');
  $('privacyButton').textContent = msg('privacy');
  foot.hidden = false;
}

function highlightOnPage(playerId) {
  if (activeTabId < 0) return;
  chrome.runtime.sendMessage({ type: 'popupHighlight', tabId: activeTabId, playerId: playerId || '' }).catch(() => {});
}

window.addEventListener('pagehide', () => highlightOnPage(''));

let shown = '';
let shownThumbs = '';
function render() {
  const total = currentEntries.length;
  $('count').textContent = String(total);
  $('count').hidden = total === 0;
  syncTabThumb();
  $('empty').textContent = msg(currentState?.unavailable ? 'siteUnavailable' : 'empty');
  $('empty').hidden = total > 0;
  const media = globalThis.sluiceMedia;
  const state = Array.isArray(currentState?.current) ? currentState : { current: [], others: currentEntries };
  const view = { docGen: state.docGen, current: state.current, others: state.others };
  const now = JSON.stringify([media.stripThumbs(view), media.sendsChanged()]);
  const nowFull = JSON.stringify([view, media.sendsChanged()]);
  if (now === shown) {
    if (nowFull !== shownThumbs && total > 0) {
      shownThumbs = nowFull;
      media.patchThumbs($('list'), view);
    }
    return;
  }
  media.redraw($('list'), document, () => {
    shown = now;
    shownThumbs = nowFull;
    if (total === 0) $('list').textContent = '';
    else {
      media.renderGroupedList($('list'), view, {
        msg,
        onDownload: (group, choice, _button, sound, finish) => sendDownload(group, choice, sound, finish),
        onHover: (group) => highlightOnPage(group?.playerId || ''),
      });
    }
  });
}

let refreshRevision = 0;
async function refresh() {
  const revision = ++refreshRevision;
  if (activeTabId < 0) {
    currentEntries = [];
    buttonHidden = false;
    render();
    $('foot').hidden = true;
    return;
  }
  let state = { entries: [], hidden: false, error: '' };
  try {
    state = await chrome.runtime.sendMessage({ type: 'popupState', tabId: activeTabId });
  } catch {
    state = { entries: [], hidden: false, error: msg('sendFail') };
  }
  if (revision !== refreshRevision) return;
  if (state && state.needsConsent) {
    disconnectTaskPort();
    setActivePanel('page', true);
    document.body.dataset.panel = 'consent';
    $('tabs').hidden = true;
    syncTabThumb(true);
    $('list').textContent = '';
    shown = '';
    $('empty').textContent = msg('needsConsent');
    $('empty').hidden = false;
    $('askButton').textContent = msg('needsConsentOpen');
    $('ask').hidden = false;
    $('foot').hidden = true;
    siteSection.paint(null);
    return;
  }
  $('ask').hidden = true;
  const tabsWasHidden = $('tabs').hidden;
  $('tabs').hidden = false;
  document.body.dataset.panel = activePanel;
  syncTabThumb(tabsWasHidden);
  currentState = state;
  currentEntries = Array.isArray(state.entries) ? state.entries : [];
  buttonHidden = state.hidden === true;
  if (state.error) showNotice(state.error);
  render();
  renderFooter();
  if (state.site) siteSection.paint(state.site);
  else siteSection.paint(null);
  connectTaskPort();
  await refreshTasksState();
}

async function sendDownload(group, choice, sound, finish, saveAnyway = false) {
  const tabId = activeTabId;
  const docGen = group.docGen || currentState?.docGen || '';
  let result = null;
  try {
    const payload = { type: 'popupDownload', tabId, id: group.entryId || group.groupId || group.id, choice };
    if (saveAnyway) payload.saveAnyway = true;
    if (docGen) payload.docGen = docGen;
    if (sound) payload.sound = sound;
    result = await chrome.runtime.sendMessage(payload);
  } catch {
    // Said below: it may not have started.
  }
  const ok = result?.ok === true;
  finish(ok);
  render();
  const again = result?.canSaveAnyway && (() => {
    const next = globalThis.sluiceMedia.begin(group, sound);
    if (!next) return;
    render();
    sendDownload(group, choice, sound, next, true);
  });
  showNotice(result?.message || msg(ok ? 'sendOk' : 'sendFail'), ok ? 'ok' : again || result?.outcome === 'unknown' ? 'warn' : 'danger', again || null);
  refresh();
}

async function togglePageButton() {
  const wanted = !buttonHidden;
  const toggle = $('toggleButton');
  toggle.disabled = true;
  try {
    await chrome.runtime.sendMessage({ type: 'popupSetHidden', tabId: activeTabId, hidden: wanted });
    buttonHidden = wanted;
  } catch {
    showNotice(msg('settingFail'));
  }
  toggle.disabled = false;
  renderFooter();
}

const PANELS = { page: ['tabPage', 'panelPage'], tasks: ['tabTasks', 'panelTasks'], options: ['tabOptions', 'panelOptions'] };
let tabThumbObserver = null;
let tabThumbMeasured = false;
let tabThumbReady = false;
let tabThumbFrame = 0;

function cancelTabThumbFrame() {
  if (tabThumbFrame && typeof cancelAnimationFrame === 'function') {
    cancelAnimationFrame(tabThumbFrame);
  }
  tabThumbFrame = 0;
}

function syncTabThumb(reset = false) {
  const tabs = $('tabs');
  if (!tabs || tabs.hidden) {
    if (tabs) {
      tabs.removeAttribute('data-tab-ready');
      tabs.removeAttribute('data-tab-measured');
    }
    tabThumbMeasured = false;
    tabThumbReady = false;
    cancelTabThumbFrame();
    return;
  }
  const names = Object.keys(PANELS);
  const index = Math.max(0, names.indexOf(activePanel));
  const activeTab = $(PANELS[activePanel][0]);
  tabs.style.setProperty('--tab-index', String(index));
  tabs.dataset.tabIndex = String(index);
  if (!activeTab) return;
  const width = activeTab.offsetWidth;
  if (!(width > 0)) return;
  if (reset) {
    tabThumbMeasured = false;
    tabThumbReady = false;
    tabs.removeAttribute('data-tab-ready');
    cancelTabThumbFrame();
  }
  tabs.style.setProperty('--tab-x', `${activeTab.offsetLeft}px`);
  tabs.style.setProperty('--tab-w', `${width}px`);
  tabs.dataset.tabMeasured = 'true';
  if (!tabThumbMeasured) {
    tabThumbMeasured = true;
    const arm = () => {
      tabThumbFrame = 0;
      if (!tabs.hidden && tabThumbMeasured) {
        tabThumbReady = true;
        tabs.dataset.tabReady = 'true';
      }
    };
    if (typeof requestAnimationFrame === 'function') tabThumbFrame = requestAnimationFrame(arm);
    else queueMicrotask(arm);
  } else if (!tabThumbReady && !tabThumbFrame) {
    tabThumbReady = true;
    tabs.dataset.tabReady = 'true';
  }
}

function setActivePanel(name, instant = false) {
  activePanel = name in PANELS ? name : 'page';
  document.body.dataset.panel = activePanel;
  for (const [key, [tab, panel]] of Object.entries(PANELS)) {
    const on = key === activePanel;
    $(tab).setAttribute('aria-selected', String(on));
    $(tab).tabIndex = on ? 0 : -1;
    $(panel).hidden = !on;
  }
  syncTabThumb(instant);
  if (activePanel === 'tasks') refreshTasksState();
}

function updateTaskTabBadge(status) {
  const tasks = Array.isArray(status && status.tasks) ? status.tasks : [];
  const awaitingCount = tasks.filter((t) => t.state === 'awaiting').length;
  const attentionCount = tasks.filter((t) => t.state === 'failed' || t.state === 'unknown').length;
  const hasRecentReceipt = !!(status && status.recentReceipt && status.recentReceipt.ref);
  const badge = $('tabTasksBadge');
  const tab = $('tabTasks');
  const highlight = awaitingCount > 0 || attentionCount > 0 || (hasRecentReceipt && activePanel !== 'tasks');
  tab.className = highlight ? 'tab tab-highlight' : 'tab';
  const n = awaitingCount || attentionCount || tasks.length;
  badge.textContent = n > 99 ? '99+' : (n > 0 ? String(n) : '');
  badge.hidden = n === 0;
  syncTabThumb();
}

const isNewer = createStatusGate();
let taskCount = 0;
function applyTaskStatus(status) {
  if (!isNewer(status)) return;
  taskCount = Array.isArray(status.tasks) ? status.tasks.length : 0;
  if (tasksView) tasksView.render({ ...status, relinkSupported });
  updateTaskTabBadge(status);
}

async function refreshTasksState() {
  try {
    const status = await chrome.runtime.sendMessage({ type: 'taskList' });
    applyTaskStatus(status);
  } catch {
    // keep last known state
  }
}

async function triggerTaskRefresh() {
  try {
    const status = await chrome.runtime.sendMessage({ type: 'taskRefresh' });
    applyTaskStatus(status);
  } catch {
    showNotice(msg('taskConnInterrupted'));
  }
}

function outcomeNotice(result) {
  if (!result || typeof result !== 'object') return msg('taskActionFail');
  if (result.outcome === 'canceled') return msg('taskActionCanceled');
  if (result.outcome === 'duplicate') return msg('taskActionDuplicate');
  if (result.outcome === 'already_done') return msg('taskActionDone');
  if (result.outcome === 'unknown') return msg('taskActionUnknown');
  if (result.outcome === 'unreachable') return msg('taskConnInterrupted');
  if (result.outcome === 'unsupported') return msg('taskOldHost');
  if (result.ok) return '';
  return msg('taskActionFail');
}

async function sendTaskAction(ref, action) {
  try {
    const result = action === 'await_link'
      ? await chrome.runtime.sendMessage({ type: 'recoveryStart', tabId: activeTabId, ref })
      : await chrome.runtime.sendMessage({ type: 'taskAction', ref, action });
    if (action === 'await_link' && result?.ok) recoveryBanner?.render(result.session);
    const text = outcomeNotice(result);
    if (text) showNotice(text, result?.ok || result?.outcome === 'already_done' ? 'ok' : result?.outcome === 'duplicate' ? 'warn' : 'danger');
  } catch {
    showNotice(msg('taskActionFail'));
  }
  await refreshTasksState();
}

function connectTaskPort() {
  if (taskPort || typeof chrome.runtime.connect !== 'function') return;
  try {
    taskPort = chrome.runtime.connect({ name: TASK_PORT_NAME });
    taskPort.onMessage.addListener((message) => {
      if (message && message.type === 'taskStatus') applyTaskStatus(message);
    });
    taskPort.onDisconnect.addListener(() => {
      taskPort = null;
    });
  } catch {
    taskPort = null;
  }
}

function disconnectTaskPort() {
  if (!taskPort) return;
  const port = taskPort;
  taskPort = null;
  try {
    port.disconnect();
  } catch {
    // already closed
  }
}

async function init() {
  try { document.documentElement.lang = chrome.i18n.getUILanguage(); } catch { /* keep the default */ }
  document.title = msg('actionTitle', 'Sluice');
  fillSiteLabels({ getEl: $, msg });
  $('tabPageLabel').textContent = msg('taskTabPage', 'This page');
  $('tabTasksLabel').textContent = msg('taskTabTasks', 'Tasks');
  $('tabOptionsLabel').textContent = msg('tabOptions', 'Options');
  tasksView = createTasksView({
    container: $('taskList'),
    emptyEl: $('taskEmpty'),
    bannerEl: $('taskBanner'),
    desktopButton: $('taskOpenDesktop'),
    msg,
    onAction: sendTaskAction,
    onRefresh: triggerTaskRefresh,
    onOpenDesktop: () => {
      const button = $('taskOpenDesktop');
      button.disabled = true;
      chrome.runtime.sendMessage({ type: 'taskOpenDesktop' }).catch(() => null).then((result) => {
        button.disabled = false;
        if (!result?.ok) showNotice(msg('startFailed'));
      });
    },
  });
  recoveryBanner = createRecoveryBanner({
    container: $('recoveryBanner'),
    msg,
    onStop: (sessionRef) => {
      chrome.runtime.sendMessage({ type: 'recoveryStop', sessionRef })
        .then((res) => recoveryBanner && recoveryBanner.render(res ? res.session : null))
        .catch(() => {});
    },
  });
  chrome.runtime.sendMessage({ type: 'recoveryStatus' })
    .then((res) => {
      relinkSupported = res?.supported === true;
      recoveryBanner?.render(res?.session);
      refreshTasksState();
    })
    .catch(() => {});
  let chosen = false;
  const go = (name, focus = false) => {
    chosen = true;
    setActivePanel(name);
    if (focus) $(PANELS[activePanel][0]).focus();
  };
  const names = Object.keys(PANELS);
  for (const name of names) $(PANELS[name][0]).addEventListener('click', () => go(name));
  $('connLine').addEventListener('click', () => go('options', true));
  $('tabs').addEventListener('keydown', (ev) => {
    const at = names.indexOf(activePanel);
    const next = { ArrowRight: at + 1, ArrowLeft: at - 1, Home: 0, End: names.length - 1 }[ev.key];
    if (next === undefined) return;
    ev.preventDefault();
    go(names[(next + names.length) % names.length], true);
  });
  window.addEventListener('pagehide', () => {
    disconnectTaskPort();
    siteSection.stop();
    if (tabThumbObserver) { tabThumbObserver.disconnect(); tabThumbObserver = null; }
    cancelTabThumbFrame();
  });
  if (typeof ResizeObserver === 'function') {
    tabThumbObserver = new ResizeObserver(() => syncTabThumb());
    tabThumbObserver.observe($('tabs'));
    for (const name of names) tabThumbObserver.observe($(PANELS[name][0]));
  }
  floating = (await chrome.storage.local.get('floating')).floating !== false;
  $('floating').addEventListener('change', async () => {
    const wanted = $('floating').checked;
    try {
      await chrome.storage.local.set({ floating: wanted });
      floating = wanted;
    } catch {
      showNotice(msg('settingFail'));
    }
    renderFooter();
  });
  chrome.runtime.onMessage.addListener((message) => {
    if (message.type === 'entriesChanged' && message.tabId === activeTabId) refresh();
  });
  chrome.storage.onChanged.addListener((changes, area) => {
    if (area !== 'local' || !changes.consent) return;
    siteSection.paint(null);
    refresh();
  });
  initFeedbackMode().catch(() => {});
  addOptions($('editionOptions'), () => showNotice(msg('settingFail'))).catch(() => {});
  const toggle = $('toggleButton');
  toggle.addEventListener('click', togglePageButton);
  try {
    const tabs = await chrome.tabs.query({ active: true, currentWindow: true });
    if (tabs.length > 0 && typeof tabs[0].id === 'number') activeTabId = tabs[0].id;
  } catch {
    activeTabId = -1;
  }
  await refresh();
  // Nothing to download here, but something is on its way: that is what the click was for.
  if (!chosen && !currentEntries.length && taskCount > 0 && document.body.dataset.panel === 'page') setActivePanel('tasks', true);
  const conn = await connBar.sync();
  if (conn && conn.status === 'unchecked') {
    await connBar.check();
    // The global mode (and with it the site view) comes from the hello reply.
    await refresh();
  }
  try {
    const diag = await chrome.runtime.sendMessage({ type: 'diagStatus' });
    if (diag && typeof diag === 'object') diagPanel.render(diag);
  } catch {
    // diagnostics stay hidden if the worker cannot answer
  }
}

init();

function openWelcome() {
  chrome.runtime.sendMessage({ type: 'openWelcome' }).catch(() => {}).then(() => window.close());
}
$('askButton').addEventListener('click', openWelcome);
$('privacyButton').addEventListener('click', openWelcome);

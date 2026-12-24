// Sluice popup: lists what the service worker sniffed for the active tab,
// and provides a Tasks tab for downloads handed over by this browser profile.
// Every dynamic string goes in through textContent; the page URL is never shown
// or sent from here — only entry ids and opaque task refs.

import { createTasksView } from './tasks.js';
import { createRecoveryBanner } from './recovery.js';
import { TASK_PORT_NAME } from '../sw/tasks.js';

import { initConnectionBar } from './connection.js';
import { initDiagPanel } from './diag.js';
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
let floating = false;
let noticeTimer = null;
const connBar = initConnectionBar({
  getEl: $,
  msg,
  getExtensionVersion: () => { try { return chrome.runtime.getManifest().version || ''; } catch { return ''; } },
  sendMessage: (m) => chrome.runtime.sendMessage(m),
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

function typeLabel(entry) {
  if (entry.typeKey) return msg(entry.typeKey, entry.kind || '');
  return entry.kind || '';
}

function showNotice(text, action) {
  const el = $('notice');
  if (!text) {
    el.hidden = true;
    el.textContent = '';
    return;
  }
  el.textContent = text;
  el.hidden = false;
  if (noticeTimer !== null) clearTimeout(noticeTimer);
  if (action) {
    const button = document.createElement('button');
    button.type = 'button';
    button.className = 'action';
    button.textContent = msg('dupSaveAnyway');
    button.addEventListener('click', () => {
      button.disabled = true;
      action();
    }, { once: true });
    el.appendChild(button);
    return;
  }
  noticeTimer = setTimeout(() => {
    noticeTimer = null;
    el.hidden = true;
  }, 4000);
}

/** How a new download is announced; the worker keeps the choice. */
async function initFeedbackMode() {
  const select = $('feedbackMode');
  $('feedbackModeLabel').textContent = msg('feedbackModeLabel');
  const names = { standard: 'feedbackModeStandard', quiet: 'feedbackModeQuiet', silent: 'feedbackModeSilent' };
  for (const option of select.options) option.textContent = msg(names[option.value]);
  const show = (state) => { select.value = state?.mode in names ? state.mode : 'standard'; };
  select.addEventListener('change', () => {
    chrome.runtime.sendMessage({ type: 'setFeedbackMode', mode: select.value }).then(show, () => {});
  });
  show(await chrome.runtime.sendMessage({ type: 'getFeedbackMode' }).catch(() => null));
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

function render() {
  const list = $('list');
  const empty = $('empty');
  const count = $('count');
  list.textContent = '';
  const total = currentEntries.length;
  count.textContent = String(total);
  count.hidden = total === 0;
  if (total === 0) {
    empty.textContent = msg('empty');
    empty.hidden = false;
    return;
  }
  empty.hidden = true;

  if (globalThis.sluiceMedia?.renderGroupedList && currentState && (Array.isArray(currentState.current) || Array.isArray(currentState.others))) {
    globalThis.sluiceMedia.renderGroupedList(list, currentState, {
      msg,
      onDownload: (group, choice, action, sound) => {
        action.disabled = true;
        sendDownload(group.entryId || group.groupId || group.id, choice, group.docGen || currentState.docGen || '', false, sound);
      },
    });
    return;
  }

  for (const entry of currentEntries) {
    const row = document.createElement('div');
    row.className = entry.protected ? 'item item-protected' : 'item';

    const meta = document.createElement('div');
    meta.className = 'meta';

    const name = document.createElement('div');
    name.className = 'name';
    name.textContent = entry.name || entry.host || '';
    name.title = name.textContent;
    meta.appendChild(name);

    const tags = document.createElement('div');
    tags.className = 'tags';

    const type = document.createElement('span');
    type.className = 'badge';
    type.textContent = typeLabel(entry);
    tags.appendChild(type);

    if (entry.sizeLabel) {
      const size = document.createElement('span');
      size.textContent = entry.sizeLabel;
      tags.appendChild(size);
    }

    const quality = globalThis.sluiceMedia.picker(entry, msg);
    if (quality) tags.appendChild(quality);

    if (entry.protected) {
      const prot = document.createElement('span');
      prot.className = 'badge badge-protected';
      prot.textContent = msg('protected');
      prot.title = msg('protectedHint');
      tags.appendChild(prot);
    }

    meta.appendChild(tags);
    row.appendChild(meta);

    const action = document.createElement('button');
    action.type = 'button';
    action.className = 'action';
    action.textContent = msg('download');
    if (entry.protected) {
      action.disabled = true;
      action.title = msg('protectedHint');
    } else {
      action.addEventListener('click', () => {
        action.disabled = true;
        action.textContent = msg('download');
        sendDownload(entry.id, quality?.value);
      });
    }
    row.appendChild(action);
    list.appendChild(row);
  }
}

let refreshRevision = 0;
async function refresh() {
  const revision = ++refreshRevision;
  if (activeTabId < 0) {
    currentEntries = [];
    buttonHidden = false;
    render();
    $('foot').hidden = true;
    $('empty').textContent = msg('empty');
    $('empty').hidden = false;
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
    $('tabs').hidden = true;
    $('panelPage').hidden = false;
    $('panelTasks').hidden = true;
    $('count').hidden = true;
    $('list').textContent = '';
    $('empty').textContent = msg('needsConsent');
    $('empty').hidden = false;
    $('askButton').textContent = msg('needsConsentOpen');
    $('ask').hidden = false;
    $('foot').hidden = true;
    siteSection.paint(null);
    return;
  }
  $('ask').hidden = true;
  $('tabs').hidden = false;
  currentState = state;
  currentEntries = Array.isArray(state.entries) ? state.entries : [];
  buttonHidden = state.hidden === true;
  if (state.error) showNotice(state.error);
  render();
  renderFooter();
  if (state.site) siteSection.paint(state.site);
  else siteSection.paint(null);
  connectTaskPort();
  refreshTasksState();
}

async function sendDownload(id, choice, docGen = '', saveAnyway = false, sound = '') {
  const tabId = activeTabId;
  let result = { ok: false, message: msg('sendFail') };
  try {
    const payload = { type: 'popupDownload', tabId, id, choice };
    if (saveAnyway) payload.saveAnyway = true;
    if (docGen) payload.docGen = docGen;
    if (sound) payload.sound = sound;
    result = await chrome.runtime.sendMessage(payload);
  } catch {
    result = { ok: false, message: msg('sendFail') };
  }
  if (activeTabId !== tabId) return;
  showNotice(result?.message || msg(result?.ok ? 'sendOk' : 'sendFail'),
    result?.canSaveAnyway && (() => {
      if (activeTabId === tabId) sendDownload(id, choice, docGen, true, sound);
    }));
  refresh();
}

async function togglePageButton() {
  buttonHidden = !buttonHidden;
  try {
    await chrome.runtime.sendMessage({ type: 'popupSetHidden', tabId: activeTabId, hidden: buttonHidden });
  } catch {
    // preference is best effort
  }
  renderFooter();
}

function setActivePanel(name) {
  activePanel = name === 'tasks' ? 'tasks' : 'page';
  const onPage = activePanel === 'page';
  $('tabPage').setAttribute('aria-selected', onPage ? 'true' : 'false');
  $('tabPage').tabIndex = onPage ? 0 : -1;
  $('tabTasks').setAttribute('aria-selected', onPage ? 'false' : 'true');
  $('tabTasks').tabIndex = onPage ? -1 : 0;
  $('panelPage').hidden = !onPage;
  $('panelTasks').hidden = onPage;
  if (!onPage) refreshTasksState();
}

function updateTaskTabBadge(status) {
  const tasks = Array.isArray(status && status.tasks) ? status.tasks : [];
  const awaitingCount = tasks.filter((t) => t.state === 'awaiting').length;
  const attentionCount = tasks.filter((t) => t.state === 'failed' || t.state === 'unknown').length;
  const hasRecentReceipt = !!(status && status.recentReceipt && status.recentReceipt.ref);
  const badge = $('tabTasksBadge');
  const tab = $('tabTasks');
  const highlight = awaitingCount > 0 || attentionCount > 0 || (hasRecentReceipt && activePanel === 'page');
  tab.className = highlight ? 'tab tab-highlight' : 'tab';
  const n = awaitingCount || attentionCount || tasks.length;
  badge.textContent = n > 99 ? '99+' : (n > 0 ? String(n) : '');
  badge.hidden = n === 0;
}

function applyTaskStatus(status) {
  if (!status || typeof status !== 'object') return;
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
    if (text) showNotice(text);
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
  $('title').textContent = msg('actionTitle', 'Sluice');
  $('version').textContent = 'v' + chrome.runtime.getManifest().version;
  document.title = msg('actionTitle', 'Sluice');
  fillSiteLabels({ getEl: $, msg });
  $('tabPage').textContent = msg('taskTabPage', 'This page');
  $('tabTasksLabel').textContent = msg('taskTabTasks', 'Tasks');
  tasksView = createTasksView({
    container: $('taskList'),
    emptyEl: $('taskEmpty'),
    bannerEl: $('taskBanner'),
    desktopButton: $('taskOpenDesktop'),
    msg,
    onAction: sendTaskAction,
    onRefresh: triggerTaskRefresh,
    onOpenDesktop: () => {
      chrome.runtime.sendMessage({ type: 'taskOpenDesktop' }).catch(() => null)
        .then((result) => { if (!result?.ok) showNotice(msg('hostMissing')); });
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
  $('tabPage').addEventListener('click', () => setActivePanel('page'));
  $('tabTasks').addEventListener('click', () => setActivePanel('tasks'));
  $('tabs').addEventListener('keydown', (ev) => {
    if (ev.key === 'ArrowRight' || ev.key === 'ArrowLeft') {
      ev.preventDefault();
      const next = activePanel === 'page' ? 'tasks' : 'page';
      setActivePanel(next);
      $(next === 'page' ? 'tabPage' : 'tabTasks').focus();
    } else if (ev.key === 'Home') {
      ev.preventDefault();
      setActivePanel('page');
      $('tabPage').focus();
    } else if (ev.key === 'End') {
      ev.preventDefault();
      setActivePanel('tasks');
      $('tabTasks').focus();
    }
  });
  window.addEventListener('pagehide', () => { disconnectTaskPort(); siteSection.stop(); });
  floating = (await chrome.storage.local.get('floating')).floating === true;
  $('floating').addEventListener('change', async () => {
    floating = $('floating').checked;
    await chrome.storage.local.set({ floating });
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
  const toggle = $('toggleButton');
  toggle.addEventListener('click', togglePageButton);
  try {
    const tabs = await chrome.tabs.query({ active: true, currentWindow: true });
    if (tabs.length > 0 && typeof tabs[0].id === 'number') activeTabId = tabs[0].id;
  } catch {
    activeTabId = -1;
  }
  await refresh();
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

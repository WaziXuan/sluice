// Sluice popup: lists what the service worker sniffed for the active tab.
// Every dynamic string goes in through textContent; the page URL is never shown
// or sent from here — only entry ids.

const $ = (id) => document.getElementById(id);

function msg(key, fallback = '') {
  try {
    const value = chrome.i18n.getMessage(key);
    return value || fallback;
  } catch {
    return fallback;
  }
}

let activeTabId = -1;
let currentEntries = [];
let buttonHidden = false;
let noticeTimer = null;

function typeLabel(entry) {
  if (entry.typeKey) return msg(entry.typeKey, entry.kind || '');
  return entry.kind || '';
}

function showNotice(text) {
  const el = $('notice');
  if (!text) {
    el.hidden = true;
    el.textContent = '';
    return;
  }
  el.textContent = text;
  el.hidden = false;
  if (noticeTimer !== null) clearTimeout(noticeTimer);
  noticeTimer = setTimeout(() => {
    noticeTimer = null;
    el.hidden = true;
  }, 4000);
}

function renderFooter() {
  const foot = $('foot');
  const toggle = $('toggleButton');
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

    if (entry.quality) {
      const quality = document.createElement('span');
      quality.textContent = `${msg('qualityLabel')} ${entry.quality}`;
      tags.appendChild(quality);
    }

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
        sendDownload(entry.id);
      });
    }
    row.appendChild(action);
    list.appendChild(row);
  }
}

async function refresh() {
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
  if (state && state.needsConsent) {
    $('count').hidden = true;
    $('list').textContent = '';
    $('empty').textContent = msg('needsConsent');
    $('empty').hidden = false;
    $('askButton').textContent = msg('needsConsentOpen');
    $('ask').hidden = false;
    $('foot').hidden = true;
    return;
  }
  $('ask').hidden = true;
  currentEntries = Array.isArray(state.entries) ? state.entries : [];
  buttonHidden = state.hidden === true;
  if (state.error) showNotice(state.error);
  render();
  renderFooter();
}

async function sendDownload(id) {
  let result = { ok: false, message: msg('sendFail') };
  try {
    result = await chrome.runtime.sendMessage({ type: 'popupDownload', tabId: activeTabId, id });
  } catch {
    result = { ok: false, message: msg('sendFail') };
  }
  showNotice(result && result.ok ? msg('sendOk') : (result && result.message) || msg('sendFail'));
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

async function init() {
  $('title').textContent = msg('actionTitle', 'Sluice');
  document.title = msg('actionTitle', 'Sluice');
  const toggle = $('toggleButton');
  toggle.addEventListener('click', togglePageButton);
  try {
    const tabs = await chrome.tabs.query({ active: true, currentWindow: true });
    if (tabs.length > 0 && typeof tabs[0].id === 'number') activeTabId = tabs[0].id;
  } catch {
    activeTabId = -1;
  }
  await refresh();
}

init();

function openWelcome() {
  chrome.runtime.sendMessage({ type: 'openWelcome' }).catch(() => {}).then(() => window.close());
}
$('askButton').addEventListener('click', openWelcome);
$('privacyButton').addEventListener('click', openWelcome);

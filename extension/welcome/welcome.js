// First page after installing: says what is used and asks. Also the place to take it back.

const $ = (id) => document.getElementById(id);
const msg = (key) => chrome.i18n.getMessage(key) || '';

document.documentElement.lang = chrome.i18n.getUILanguage();
document.title = msg('extName');
for (const el of document.querySelectorAll('[data-msg]')) el.textContent = msg(el.dataset.msg);

function show(allowed, answered) {
  $('allow').hidden = allowed;
  $('refuse').hidden = !allowed && answered;
  $('refuse').textContent = msg(allowed ? 'welcomeStop' : 'welcomeRefuse');
  $('status').textContent = allowed ? msg('welcomeOn') : answered ? msg('welcomeOff') : '';
}

function showFloating(enabled) {
  $('floatingYes').checked = enabled;
  $('floatingNo').checked = !enabled;
}
showFloating((await chrome.storage.local.get('floating')).floating === true);
for (const id of ['floatingYes', 'floatingNo']) {
  $(id).addEventListener('change', () => chrome.storage.local.set({ floating: $('floatingYes').checked }));
}
chrome.storage.onChanged.addListener((changes, area) => {
  if (area === 'local' && changes.floating) showFloating(changes.floating.newValue === true);
});

async function answer(allowed) {
  for (const id of ['allow', 'refuse']) $(id).disabled = true;
  try {
    const result = await chrome.runtime.sendMessage({ type: 'setConsent', allowed });
    show(!!(result && result.allowed), true);
  } catch {
    $('status').textContent = msg('settingFail');
  }
  for (const id of ['allow', 'refuse']) $(id).disabled = false;
}

$('allow').addEventListener('click', () => answer(true));
$('refuse').addEventListener('click', () => answer(false));
chrome.runtime.sendMessage({ type: 'consent' }).then((r) => show(!!(r && r.allowed), false));

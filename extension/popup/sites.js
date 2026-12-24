// Popup site-rules section (task 07). Shows the current host, the effective
// mode and the reason, and lets the user choose follow global / direct / ask /
// leave to Chrome, pause automatic takeover for 15 minutes, resume, delete the
// site preference. The floating-button control stays a separate choice.
// Every dynamic string goes through textContent; no URL is shown or sent.

const MODE_KEYS = Object.freeze({
  ask: 'siteModeAsk',
  direct: 'siteModeDirect',
  browser: 'siteModeBrowser',
  off: 'siteModeOff',
});

const SOURCE_KEYS = Object.freeze({
  global: 'siteSourceGlobal',
  site: 'siteSourceSite',
  'temporary-pause': 'siteSourcePause',
});

const REASON_KEYS = Object.freeze({
  'no-consent': 'siteReasonNoConsent',
  'global-off': 'siteReasonGlobalOff',
  pause: 'siteReasonPause',
  'site-browser': 'siteReasonSiteBrowser',
  'origin-unknown-restricted': 'siteReasonUnknownRestricted',
  'override-unsupported': 'siteReasonOverrideUnsupported',
});

export function formatRemaining(ms, msg) {
  if (typeof ms !== 'number' || !Number.isFinite(ms) || ms <= 0) return '';
  const totalSeconds = Math.ceil(ms / 1000);
  const minutes = Math.floor(totalSeconds / 60);
  const seconds = totalSeconds % 60;
  const pad = String(seconds).padStart(2, '0');
  return msg('sitePauseRemaining', `${minutes}:${pad}`).replace('{time}', `${minutes}:${pad}`);
}

export function siteViewText(site, msg) {
  const info = site && typeof site === 'object' ? site : {};
  const mode = MODE_KEYS[info.effectiveMode] ? info.effectiveMode : 'ask';
  const source = SOURCE_KEYS[info.ruleSource] || SOURCE_KEYS.global;
  const reasonKey = info.bypassReason && REASON_KEYS[info.bypassReason]
    ? REASON_KEYS[info.bypassReason]
    : '';
  return {
    modeText: `${msg(MODE_KEYS[mode])} · ${msg(source)}`,
    reasonText: reasonKey ? msg(reasonKey) : '',
    paused: info.paused === true,
    remainingText: info.paused === true ? formatRemaining(info.pauseRemainingMs, msg) : '',
    canDelete: info.canDelete === true,
    overrideSupported: info.overrideSupported === true,
  };
}

export function initSiteSection({ getEl, msg, sendMessage, getTabId, onChanged, getNow = () => Date.now() }) {
  const section = getEl('siteSection');
  const hostEl = getEl('siteHost');
  const modeEl = getEl('siteMode');
  const reasonEl = getEl('siteReason');
  const select = getEl('siteRule');
  const pauseBtn = getEl('sitePause');
  const resumeBtn = getEl('siteResume');
  const deleteBtn = getEl('siteDelete');
  const pauseInfo = getEl('sitePauseInfo');
  // The same pause above the other tabs: it changes what a click on a file does.
  const strip = getEl('pauseStrip');
  const stripText = getEl('pauseStripText');
  const stripResume = getEl('pauseStripResume');
  const options = [
    ['follow', 'siteRuleFollow'],
    ['direct', 'siteRuleDirect'],
    ['ask', 'siteRuleAsk'],
    ['browser', 'siteRuleBrowser'],
  ];
  let current = null;
  let busy = false;
  let ticker = null;
  let deadline = 0;
  let revision = 0;

  function setText(el, text) {
    if (el) el.textContent = text;
  }
  function showRemaining(text) {
    setText(pauseInfo, text);
    setText(stripText, text && `${msg('siteSourcePause')} · ${text}`);
  }
  function show(el, visible) {
    if (el) el.hidden = !visible;
  }
  // Note: the popup never polls the background; only this local countdown uses
  // a timeout, and only while the popup stays open with an active pause.

  function paint(site) {
    revision++;
    current = site || null;
    const info = site && typeof site === 'object' ? site : null;
    show(section, !!(info && info.host));
    show(strip, !!(info && info.host && info.paused === true));
    if (!info || !info.host) {
      stopTicker();
      for (const el of [hostEl, modeEl, reasonEl, pauseInfo]) setText(el, '');
      if (select) select.value = 'follow';
      return;
    }
    setText(hostEl, info.host);
    const text = siteViewText(info, msg);
    setText(modeEl, text.modeText);
    setText(reasonEl, text.reasonText);
    show(reasonEl, text.reasonText !== '');
    show(pauseBtn, !text.paused);
    show(resumeBtn, text.paused);
    show(pauseInfo, text.paused);
    if (text.paused) {
      deadline = getNow() + (info.pauseRemainingMs || 0);
      showRemaining(text.remainingText);
      startTicker();
    } else {
      stopTicker();
    }
    if (pauseBtn) pauseBtn.disabled = busy;
    if (resumeBtn) resumeBtn.disabled = busy;
    if (stripResume) stripResume.disabled = busy;
    show(deleteBtn, text.canDelete);
    if (deleteBtn) deleteBtn.disabled = busy || !text.canDelete;
    // Ask/direct overrides need backend support; until then the choices stay
    // visible but disabled, labelled as not available yet (never fake them).
    if (select && select.querySelector) {
      for (const [value, key] of options) {
        const opt = select.querySelector(`option[value="${value}"]`);
        if (!opt) continue;
        const pending = !text.overrideSupported && (value === 'direct' || value === 'ask');
        opt.textContent = pending ? `${msg(key)} — ${msg('siteOverridePending')}` : msg(key);
        if ('disabled' in opt) opt.disabled = pending;
      }
      select.value = ['follow', 'direct', 'ask', 'browser'].includes(info.rule) ? info.rule : 'follow';
      select.disabled = busy;
    }
  }

  // One bounded timeout per second while a pause is counting down. The popup
  // is short-lived (it closes with its page), and the chain stops at expiry.
  function stopTicker() {
    if (ticker !== null) {
      clearTimeout(ticker);
      ticker = null;
    }
  }
  function startTicker() {
    stopTicker();
    const tick = () => {
      ticker = null;
      const left = deadline - getNow();
      if (left <= 0) {
        if (current && current.paused) refresh();
        return;
      }
      showRemaining(formatRemaining(left, msg));
      ticker = setTimeout(tick, 1000);
      if (ticker && typeof ticker.unref === 'function') ticker.unref();
    };
    ticker = setTimeout(tick, 1000);
    if (ticker && typeof ticker.unref === 'function') ticker.unref();
  }

  async function send(type, extra = {}) {
    const tabId = getTabId();
    if (typeof tabId !== 'number' || tabId < 0) return null;
    if (busy) return null;
    const started = revision;
    busy = true;
    if (select) select.disabled = true;
    try {
      const result = await sendMessage({ type, tabId, ...extra });
      if (started === revision && result) {
        if (result.needsConsent) paint(null);
        else if (result.site) paint(result.site);
      }
      // Not saved: show what still holds, not what was picked.
      if (!result && started === revision) paint(current);
      if (onChanged) onChanged(result);
      return result;
    } catch {
      if (started === revision) paint(current);
      if (onChanged) onChanged({ ok: false });
      return null;
    } finally {
      busy = false;
      if (select) select.disabled = false;
      const text = siteViewText(current, msg);
      if (pauseBtn) pauseBtn.disabled = false;
      if (resumeBtn) resumeBtn.disabled = false;
      if (stripResume) stripResume.disabled = false;
      if (deleteBtn) deleteBtn.disabled = !text.canDelete;
    }
  }

  async function refresh() {
    const started = ++revision;
    const tabId = getTabId();
    if (typeof tabId !== 'number' || tabId < 0) {
      paint(null);
      return null;
    }
    try {
      const state = await sendMessage({ type: 'popupState', tabId });
      if (started === revision) paint(state && !state.needsConsent ? state.site : null);
      return state;
    } catch {
      if (started === revision) paint(null);
      return null;
    }
  }

  if (select) {
    select.addEventListener('change', () => {
      const mode = select.value;
      if (!['follow', 'direct', 'ask', 'browser'].includes(mode)) return;
      send('siteSetRule', { mode });
    });
  }
  if (pauseBtn) pauseBtn.addEventListener('click', () => send('sitePause'));
  if (resumeBtn) resumeBtn.addEventListener('click', () => send('siteResume'));
  if (stripResume) stripResume.addEventListener('click', () => send('siteResume'));
  if (deleteBtn) deleteBtn.addEventListener('click', () => send('siteDeleteRule'));

  return { paint, refresh, stop: stopTicker };
}

/** Labels for the static elements; called once before the first refresh. */
export function fillSiteLabels({ getEl, msg }) {
  const set = (id, key) => {
    const el = getEl(id);
    if (el) el.textContent = msg(key);
  };
  for (const el of (typeof document !== 'undefined' ? [...document.querySelectorAll('#siteSection [data-msg]')] : [])) {
    el.textContent = msg(el.getAttribute('data-msg') || '');
  }
  set('siteHeading', 'siteHeading');
  set('siteRuleLabel', 'siteRuleLabel');
  set('sitePause', 'sitePause');
  set('siteResume', 'siteResume');
  set('pauseStripResume', 'siteResume');
  set('siteDelete', 'siteDelete');
  set('sitePauseHint', 'sitePauseHint');
}

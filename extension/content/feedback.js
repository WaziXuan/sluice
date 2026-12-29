// Isolated, focus-free download feedback card (MV3 content script).
// Renders in a closed shadow root near the top right; pauses while hovered and
// dismisses on click without taking keyboard focus. Never touches capture,
// downloads, cookies, webRequest or scripting.
(() => {
  'use strict';

  const DEFAULT_TTL_MS = 3000;
  const MIN_TTL_MS = 1000;
  const MAX_TTL_MS = 10000;
  const HOVER_RESUME_MS = 1200;
  const EXIT_MS = 140;
  const MAX_NAME_LEN = 40;
  const MAX_TEXT_LEN = 120;
  const MAX_TRACKED = 300;
  const HOST_TAG = 'sluice-feedback-host';

  const WIN_PATH_RE = /^[a-z]:[\\/]/i;
  const URL_SCHEME_RE = /^(?:[a-z][a-z0-9+.-]*:|\/\/)/i;
  const INLINE_URL_RE = /[a-z][a-z0-9+.-]*:\/\/\S+/gi;
  const UNSAFE_CHARS_RE = /[\u0000-\u001f\u007f\u200e\u200f\u202a-\u202e\u2066-\u2069\ufeff]/g;
  const OUTCOMES = new Set(['accepted', 'awaiting', 'reused', 'refused', 'unknown']);

  const CSS = `
:host {
  all: initial;
  position: fixed;
  top: 12px;
  right: 12px;
  z-index: 2147483647;
  pointer-events: none;
  max-width: min(320px, calc(100vw - 24px));
  font: 13px/1.4 "Segoe UI Variable", "Segoe UI", "Microsoft YaHei UI", system-ui, sans-serif;
  color-scheme: light dark;
  --sf-card: #ffffff;
  --sf-ok: #1d6942;
  --sf-warn: #8c530a;
  --sf-line: #d4dad4;
  --sf-text: #161e1b;
  --sf-muted: #58645f;
  --sf-accent: #0f6256;
  --sf-danger: #9e2e2b;
}
:host {
  opacity: 1;
}
:host([hidden]) {
  display: none;
  opacity: 0;
}
@media (prefers-color-scheme: dark) {
  :host {
    --sf-card: #1f2522;
    --sf-ok: #68c785;
    --sf-warn: #e2a955;
    --sf-line: #2b332f;
    --sf-text: #e7ece9;
    --sf-muted: #96a19c;
    --sf-accent: #63c7ad;
    --sf-danger: #e5807a;
  }
}
.sf-card {
  pointer-events: auto;
  user-select: none;
  cursor: pointer;
  position: relative;
  background: var(--sf-card);
  color: var(--sf-text);
  border: 1px solid var(--sf-line);
  border-radius: 14px;
  padding: 9px 14px 9px 30px;
  box-sizing: border-box;
  box-shadow: 0 6px 20px rgb(0 0 0 / 18%), 0 1px 3px rgb(0 0 0 / 10%);
  font-variant-numeric: tabular-nums;
  opacity: 1;
  transform: translateY(0) scale(1);
  transform-origin: top right;
  transition: opacity 160ms cubic-bezier(0.22, 1, 0.36, 1),
    transform 160ms cubic-bezier(0.22, 1, 0.36, 1),
    border-color 120ms ease,
    box-shadow 120ms ease;
}
@starting-style {
  :host(:not([hidden])) .sf-card {
    opacity: 0;
    transform: translateY(-6px) scale(0.96);
  }
}
.sf-card[data-leaving="1"] {
  pointer-events: none;
  opacity: 0;
  transform: translateY(-4px) scale(0.97);
  transition: opacity 140ms cubic-bezier(0.4, 0, 1, 1),
    transform 140ms cubic-bezier(0.4, 0, 1, 1);
}
/* Crisp outcome indicator dot with a calm tonal halo. */
.sf-card::before {
  content: "";
  position: absolute;
  top: 14px;
  left: 13px;
  width: 8px;
  height: 8px;
  border-radius: 50%;
  background: var(--sf-ok);
  box-shadow: 0 0 0 3px color-mix(in srgb, var(--sf-ok) 16%, transparent);
}
.sf-card[data-outcome="awaiting"]::before,
.sf-card[data-outcome="unknown"]::before {
  background: var(--sf-warn);
  box-shadow: 0 0 0 3px color-mix(in srgb, var(--sf-warn) 18%, transparent);
}
.sf-card[data-outcome="reused"]::before,
.sf-card[data-outcome="refused"]::before {
  background: var(--sf-muted);
  box-shadow: 0 0 0 3px color-mix(in srgb, var(--sf-muted) 16%, transparent);
}
.sf-title {
  font-weight: 600;
  font-size: 13px;
  line-height: 1.35;
  color: var(--sf-text);
  font-variant-numeric: tabular-nums;
  overflow: hidden;
  overflow-wrap: anywhere;
  display: -webkit-box;
  -webkit-box-orient: vertical;
  -webkit-line-clamp: 2;
  line-clamp: 2;
}
.sf-name {
  font-size: 12px;
  line-height: 1.35;
  color: var(--sf-text);
  margin-top: 2px;
  overflow: hidden;
  overflow-wrap: anywhere;
  display: -webkit-box;
  -webkit-box-orient: vertical;
  -webkit-line-clamp: 2;
  line-clamp: 2;
}
.sf-detail {
  font-size: 12px;
  line-height: 1.35;
  color: var(--sf-muted);
  margin-top: 2px;
  font-variant-numeric: tabular-nums;
  overflow-wrap: anywhere;
}
.sf-note {
  font-size: 11px;
  line-height: 1.3;
  color: var(--sf-muted);
  margin-top: 4px;
  font-variant-numeric: tabular-nums;
  overflow-wrap: anywhere;
}
.sf-sr {
  position: absolute;
  width: 1px;
  height: 1px;
  overflow: hidden;
  clip: rect(0 0 0 0);
  white-space: nowrap;
}
@media (prefers-reduced-motion: reduce) {
  :host,
  .sf-card,
  .sf-card[data-leaving="1"] {
    transition: none;
  }
}
`;

  let host = null;
  let cardEl = null;
  let titleEl = null;
  let nameEl = null;
  let detailEl = null;
  let noteEl = null;
  let liveEl = null;
  let hideTimer = null;
  let exitTimer = null;
  let hovered = false;
  let hideDeadline = 0;
  let pausedRemainingMs = 0;
  let lastLiveKey = '';
  let fsBound = false;
  let revoked = false;

  const seenCorrelations = new Set();
  const batchRevs = new Map();

  function getMsg(key, fallback) {
    try {
      const value = chrome && chrome.i18n && typeof chrome.i18n.getMessage === 'function'
        ? chrome.i18n.getMessage(key)
        : '';
      return value || fallback || '';
    } catch {
      return fallback || '';
    }
  }

  function cleanText(raw, maxLen = MAX_TEXT_LEN) {
    if (typeof raw !== 'string') return '';
    const stripped = raw
      .replace(UNSAFE_CHARS_RE, '')
      .replace(INLINE_URL_RE, '')
      .trim();
    if (!stripped) return '';
    if (URL_SCHEME_RE.test(stripped)) return '';
    if (stripped.length <= maxLen) return stripped;
    return `${stripped.slice(0, Math.max(1, maxLen - 1))}\u2026`;
  }

  function cleanName(raw) {
    if (typeof raw !== 'string') return '';
    const cleaned = raw.replace(UNSAFE_CHARS_RE, '').trim();
    if (!cleaned) return '';
    if (new RegExp(INLINE_URL_RE.source, 'i').test(cleaned)) return '';
    if (!WIN_PATH_RE.test(cleaned) && URL_SCHEME_RE.test(cleaned)) return '';
    if (/[\\/]+$/.test(cleaned)) return '';
    const parts = cleaned.split(/[\\/]+/).filter(Boolean);
    let base = parts.length > 0 ? parts[parts.length - 1] : cleaned;
    const qIdx = base.search(/[?#]/);
    if (qIdx >= 0) base = base.slice(0, qIdx);
    base = base.trim();
    if (!base || URL_SCHEME_RE.test(base)) return '';
    if (base.length <= MAX_NAME_LEN) return base;
    const dot = base.lastIndexOf('.');
    if (dot > 0 && dot < base.length - 1) {
      const ext = base.slice(dot);
      if (ext.length <= 12 && MAX_NAME_LEN > ext.length + 2) {
        return `${base.slice(0, MAX_NAME_LEN - ext.length - 1)}\u2026${ext}`;
      }
    }
    return `${base.slice(0, MAX_NAME_LEN - 1)}\u2026`;
  }

  function pruneMap(map) {
    while (map.size > MAX_TRACKED) {
      const oldest = map.keys().next().value;
      if (oldest === undefined) break;
      map.delete(oldest);
    }
  }

  function pruneSet(set) {
    while (set.size > MAX_TRACKED) {
      const oldest = set.values().next().value;
      if (oldest === undefined) break;
      set.delete(oldest);
    }
  }

  function mountParent() {
    return document.fullscreenElement || document.documentElement || null;
  }

  function syncParent() {
    if (!host) return;
    const target = mountParent();
    if (target && host.parentNode !== target) {
      target.appendChild(host);
    }
  }

  function ensureUi() {
    if (host) {
      syncParent();
      return true;
    }
    const parent = mountParent();
    if (!parent || typeof document.createElement !== 'function') return false;

    const el = document.createElement(HOST_TAG);
    el.setAttribute('data-sluice-feedback', '1');
    el.setAttribute('aria-hidden', 'false');
    el.hidden = true;
    const shadow = el.attachShadow({ mode: 'closed' });

    const style = document.createElement('style');
    style.textContent = CSS;
    shadow.appendChild(style);

    const card = document.createElement('div');
    card.className = 'sf-card';
    card.setAttribute('data-outcome', 'unknown');
    if (typeof card.addEventListener === 'function') {
      card.addEventListener('pointerenter', onHoverEnter);
      card.addEventListener('pointerleave', onHoverLeave);
      card.addEventListener('mouseenter', onHoverEnter);
      card.addEventListener('mouseleave', onHoverLeave);
      card.addEventListener('click', onCardClick);
    }

    const title = document.createElement('div');
    title.className = 'sf-title';
    card.appendChild(title);

    const name = document.createElement('div');
    name.className = 'sf-name';
    name.hidden = true;
    card.appendChild(name);

    const detail = document.createElement('div');
    detail.className = 'sf-detail';
    detail.hidden = true;
    card.appendChild(detail);

    const note = document.createElement('div');
    note.className = 'sf-note';
    note.hidden = true;
    card.appendChild(note);

    const live = document.createElement('div');
    live.className = 'sf-sr';
    live.setAttribute('role', 'status');
    live.setAttribute('aria-live', 'polite');
    live.setAttribute('aria-atomic', 'true');
    card.appendChild(live);

    shadow.appendChild(card);
    parent.appendChild(el);

    host = el;
    cardEl = card;
    titleEl = title;
    nameEl = name;
    detailEl = detail;
    noteEl = note;
    liveEl = live;
    if (!fsBound && typeof document.addEventListener === 'function') {
      document.addEventListener('fullscreenchange', syncParent);
      fsBound = true;
    }
    return true;
  }

  function nowMs() {
    return typeof Date !== 'undefined' && typeof Date.now === 'function' ? Date.now() : 0;
  }

  function clearLeaving() {
    if (!cardEl) return;
    if (typeof cardEl.removeAttribute === 'function') cardEl.removeAttribute('data-leaving');
    else if (cardEl.attributes && typeof cardEl.attributes.delete === 'function') cardEl.attributes.delete('data-leaving');
  }

  function clearHideTimer() {
    if (hideTimer !== null) {
      clearTimeout(hideTimer);
      hideTimer = null;
    }
    hideDeadline = 0;
  }

  function clearExitTimer() {
    if (exitTimer !== null) {
      clearTimeout(exitTimer);
      exitTimer = null;
    }
  }

  function beginExit() {
    clearHideTimer();
    if (!host || host.hidden || !cardEl) return;
    if (exitTimer !== null) return;
    cardEl.setAttribute('data-leaving', '1');
    exitTimer = setTimeout(() => {
      exitTimer = null;
      lastLiveKey = '';
      clearLeaving();
      if (host) host.hidden = true;
      if (liveEl) liveEl.textContent = '';
    }, EXIT_MS);
  }

  function scheduleHide(ms) {
    clearHideTimer();
    clearExitTimer();
    clearLeaving();
    hideDeadline = nowMs() + ms;
    hideTimer = setTimeout(() => {
      hideTimer = null;
      hideDeadline = 0;
      if (hovered) {
        pausedRemainingMs = HOVER_RESUME_MS;
        return;
      }
      beginExit();
    }, ms);
  }

  function onHoverEnter() {
    if (hovered || !host || host.hidden) return;
    hovered = true;
    if (exitTimer !== null) {
      clearExitTimer();
      clearLeaving();
      pausedRemainingMs = HOVER_RESUME_MS;
    } else if (hideTimer !== null) {
      pausedRemainingMs = Math.max(0, hideDeadline - nowMs());
      clearHideTimer();
    } else {
      pausedRemainingMs = HOVER_RESUME_MS;
    }
  }

  function onHoverLeave() {
    if (!hovered) return;
    hovered = false;
    if (!host || host.hidden || exitTimer !== null) {
      pausedRemainingMs = 0;
      return;
    }
    const delay = Math.max(HOVER_RESUME_MS, pausedRemainingMs);
    pausedRemainingMs = 0;
    scheduleHide(delay);
  }

  function onCardClick(event) {
    if (event && typeof event.stopPropagation === 'function') event.stopPropagation();
    hovered = false;
    pausedRemainingMs = 0;
    beginExit();
  }

  function clearCard(disable = false) {
    clearHideTimer();
    clearExitTimer();
    hovered = false;
    pausedRemainingMs = 0;
    lastLiveKey = '';
    if (fsBound && typeof document !== 'undefined' && typeof document.removeEventListener === 'function') {
      document.removeEventListener('fullscreenchange', syncParent);
      fsBound = false;
    }
    if (host) {
      if (typeof host.remove === 'function') host.remove();
      else if (host.parentNode && typeof host.parentNode.removeChild === 'function') host.parentNode.removeChild(host);
    }
    host = null;
    cardEl = null;
    titleEl = null;
    nameEl = null;
    detailEl = null;
    noteEl = null;
    liveEl = null;
    if (disable) revoked = true;
  }

  function clampTtl(raw) {
    if (typeof raw !== 'number' || !Number.isFinite(raw)) return DEFAULT_TTL_MS;
    return Math.min(MAX_TTL_MS, Math.max(MIN_TTL_MS, Math.floor(raw)));
  }

  function showNotice(message) {
    const correlation = typeof message.correlation === 'string' ? message.correlation.trim() : '';
    if (!correlation) return;

    const batchKey = typeof message.batchId === 'string' && message.batchId.trim()
      ? message.batchId.trim()
      : correlation;
    const rev = typeof message.rev === 'number' && Number.isFinite(message.rev) && message.rev >= 0
      ? Math.floor(message.rev)
      : 0;

    if (seenCorrelations.has(correlation)) return;
    const prevRev = batchRevs.get(batchKey);
    if (prevRev !== undefined && rev <= prevRev) return;

    const outcome = typeof message.outcome === 'string' && OUTCOMES.has(message.outcome)
      ? message.outcome
      : 'unknown';
    const rawTitleClean = cleanText(message.title);
    if (!rawTitleClean) return;
    const isUnknown = outcome === 'unknown';
    const titleText = isUnknown
      ? cleanText(getMsg('feedbackUnknown', 'Status unknown'))
      : rawTitleClean;
    if (!titleText) return;

    if (!ensureUi()) return;

    seenCorrelations.add(correlation);
    pruneSet(seenCorrelations);
    batchRevs.set(batchKey, rev);
    pruneMap(batchRevs);

    const nameText = isUnknown ? '' : cleanName(message.name);
    const detailText = isUnknown
      ? cleanText(getMsg('feedbackUnknownHint', 'May or may not have started. Check Sluice in the toolbar'))
      : cleanText(message.detail);
    const desktopNote = message.desktopMayShow === true
      ? cleanText(getMsg('feedbackDesktopMayShow', 'Desktop window may still appear on this app version'))
      : '';

    cardEl.setAttribute('data-outcome', outcome);
    titleEl.textContent = titleText;

    nameEl.textContent = nameText;
    nameEl.hidden = !nameText;

    detailEl.textContent = detailText;
    detailEl.hidden = !detailText;

    noteEl.textContent = desktopNote;
    noteEl.hidden = !desktopNote;

    const count = typeof message.count === 'number' && Number.isFinite(message.count) && message.count >= 1
      ? Math.floor(message.count)
      : 1;
    const liveKey = `${outcome}|${titleText}|${count}`;
    if (liveKey !== lastLiveKey) {
      lastLiveKey = liveKey;
      const parts = [titleText];
      if (nameText) parts.push(nameText);
      liveEl.textContent = parts.join(' ');
    }

    clearHideTimer();
    clearExitTimer();
    clearLeaving();
    host.hidden = false;
    const ttl = clampTtl(message.ttlMs);
    if (hovered) {
      pausedRemainingMs = Math.max(pausedRemainingMs, ttl);
    } else {
      scheduleHide(ttl);
    }
  }

  function isTrustedSender(sender) {
    if (!sender || typeof sender !== 'object') return false;
    if (sender.tab !== undefined) return false;
    const runtimeId = chrome && chrome.runtime && chrome.runtime.id;
    if (!runtimeId || sender.id !== runtimeId) return false;
    return true;
  }

  function onMessage(message, sender) {
    if (!isTrustedSender(sender)) return;
    if (!message || typeof message !== 'object') return;
    if (message.type === 'feedbackClear') {
      try {
        clearCard(true);
      } catch {
        revoked = true;
      }
      return;
    }
    if (revoked || message.type !== 'feedbackNotice') return;
    try {
      showNotice(message);
    } catch {
      // Feedback must never disrupt the page or propagate errors.
    }
  }

  if (chrome && chrome.runtime && chrome.runtime.onMessage && typeof chrome.runtime.onMessage.addListener === 'function') {
    chrome.runtime.onMessage.addListener(onMessage);
  }
})();

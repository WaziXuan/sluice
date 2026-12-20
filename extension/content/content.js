// Sluice content script: observes the page without trusting it.
// - Reports EME (`encrypted` events) and Alt+clicks to the service worker.
// - When a video is playing, shows a small button in a closed shadow root.
// - The panel is built from the same per-tab list the popup uses; the page can
//   only pick an entry id, never name a URL.
// - All text from the page or the service worker goes in through textContent.

(() => {
  const watchedMedia = new WeakSet();
  let host = null;
  let shadow = null;
  let ui = null;
  let entries = [];
  let buttonHidden = false;
  let panelOpen = false;
  let currentHost = '';

  function send(message) {
    if (!chrome.runtime || typeof chrome.runtime.sendMessage !== 'function') return Promise.resolve(null);
    try {
      return Promise.resolve(chrome.runtime.sendMessage(message)).catch(() => null);
    } catch {
      return Promise.resolve(null);
    }
  }

  function msg(key, fallback = '') {
    if (!chrome.i18n || typeof chrome.i18n.getMessage !== 'function') return fallback;
    try {
      const value = chrome.i18n.getMessage(key);
      return value || fallback;
    } catch {
      return fallback;
    }
  }

  // --- EME detection ---------------------------------------------------------

  function reportProtected() {
    send({ type: 'eme' });
  }

  function watchMedia(media) {
    if (!media || watchedMedia.has(media)) return;
    // The `encrypted` event fires on the element for both EME and legacy
    // encrypted media. Only listen: never touch MediaKeys, so playback is unchanged.
    media.addEventListener('encrypted', reportProtected);
    watchedMedia.add(media);
  }

  function onEncrypted(event) {
    const target = event && event.target;
    if (target && typeof target.matches === 'function' && target.matches('video, audio')) {
      reportProtected();
    }
  }
  document.addEventListener('encrypted', onEncrypted, true);

  function scanMedia(root) {
    if (!root || typeof root.querySelectorAll !== 'function') return;
    for (const media of root.querySelectorAll('video, audio')) watchMedia(media);
  }

  function observeDom() {
    scanMedia(document);
    const mo = new MutationObserver((mutations) => {
      for (const mutation of mutations) {
        for (const node of mutation.addedNodes) {
          if (node.nodeType !== 1) continue;
          if (node.matches('video, audio')) watchMedia(node);
          else scanMedia(node);
        }
      }
    });
    mo.observe(document.documentElement || document, { childList: true, subtree: true });
  }

  // --- Alt+click --------------------------------------------------------------

  let lastAltReport = 0;
  function reportAlt(event) {
    if (!event || !event.altKey) return;
    const now = Date.now();
    if (now - lastAltReport < 200) return;
    lastAltReport = now;
    send({ type: 'altClick' });
  }
  window.addEventListener('click', reportAlt, true);
  window.addEventListener('auxclick', reportAlt, true);

  // --- playing state ----------------------------------------------------------

  function isPlaying(media) {
    return !media.paused && !media.ended && media.readyState > 2;
  }

  let playingVideoEl = null;

  function trackPlay(event) {
    const media = event && event.target;
    if (!media || !media.matches || !media.matches('video')) return;
    playingVideoEl = media;
    updateVisibility();
  }

  function onMediaStateChange(event) {
    const media = event && event.target;
    if (!media || !media.matches || !media.matches('video')) return;
    if (isPlaying(media)) {
      playingVideoEl = media;
    } else if (playingVideoEl === media) {
      playingVideoEl = null;
      for (const other of document.querySelectorAll('video')) {
        if (isPlaying(other)) {
          playingVideoEl = other;
          break;
        }
      }
    }
    updateVisibility();
  }

  function attachPlayListeners() {
    for (const media of document.querySelectorAll('video, audio')) {
      watchMedia(media);
      if (media.dataset && media.dataset.sluicePlay === '1') continue;
      if (media.dataset) media.dataset.sluicePlay = '1';
      media.addEventListener('play', onMediaStateChange, true);
      media.addEventListener('playing', onMediaStateChange, true);
      media.addEventListener('pause', onMediaStateChange, true);
      media.addEventListener('ended', onMediaStateChange, true);
    }
    if (playingVideoEl && !document.contains(playingVideoEl)) playingVideoEl = null;
  }

  function recomputePlaying() {
    playingVideoEl = null;
    for (const media of document.querySelectorAll('video')) {
      if (isPlaying(media)) {
        playingVideoEl = media;
        break;
      }
    }
    updateVisibility();
  }

  // --- shadow DOM UI ----------------------------------------------------------

  const STYLE = `
    :host {
      all: initial;
      position: fixed;
      top: 12px;
      right: 12px;
      z-index: 2147483647;
      font: 12px/1.4 "Segoe UI Variable", "Segoe UI", "Microsoft YaHei UI", system-ui, sans-serif;
    }
    * { box-sizing: border-box; }
    .wrap {
      --bg: #ffffff;
      --text: #161E1B;
      --muted: #58645F;
      --line: #D4DAD4;
      --accent: #0F6256;
      --accent-text: #ffffff;
      --danger: #9E2E2B;
      color: var(--text);
      display: flex;
      flex-direction: column;
      align-items: flex-end;
      gap: 6px;
    }
    @media (prefers-color-scheme: dark) {
      .wrap {
        --bg: #1A1F1D;
        --text: #E7ECE9;
        --muted: #96A19C;
        --line: #2B332F;
        --accent: #63C7AD;
        --accent-text: #0E1F1B;
        --danger: #E5807A;
      }
    }
    .pill {
      display: inline-flex;
      align-items: center;
      gap: 6px;
      padding: 5px 10px;
      border: 1px solid var(--line);
      border-radius: 999px;
      background: var(--bg);
      color: var(--text);
      font: inherit;
      font-weight: 600;
      cursor: pointer;
    }
    .pill:hover { border-color: var(--accent); }
    .pill:focus-visible, .close:focus-visible, .action:focus-visible, .hide:focus-visible {
      outline: 2px solid var(--accent);
      outline-offset: 2px;
    }
    .dot {
      width: 7px;
      height: 7px;
      border-radius: 50%;
      background: var(--accent);
      display: inline-block;
    }
    .panel {
      width: 320px;
      max-height: 380px;
      display: flex;
      flex-direction: column;
      border: 1px solid var(--line);
      border-radius: 8px;
      background: var(--bg);
      overflow: hidden;
    }
    .head {
      display: flex;
      align-items: center;
      justify-content: space-between;
      padding: 8px 10px 6px;
    }
    .head-title { font-size: 13px; font-weight: 600; }
    .close {
      border: 0;
      background: transparent;
      color: var(--muted);
      font: inherit;
      padding: 2px 6px;
      border-radius: 4px;
      cursor: pointer;
    }
    .close:hover { color: var(--text); }
    .body {
      display: flex;
      flex-direction: column;
      gap: 4px;
      padding: 0 8px 6px;
      overflow-y: auto;
    }
    .item {
      display: flex;
      align-items: center;
      gap: 8px;
      padding: 6px 8px;
      border: 1px solid var(--line);
      border-radius: 6px;
    }
    .item-protected { opacity: 0.72; }
    .meta { min-width: 0; flex: 1; }
    .name {
      font-weight: 500;
      white-space: nowrap;
      overflow: hidden;
      text-overflow: ellipsis;
    }
    .tags {
      display: flex;
      flex-wrap: wrap;
      gap: 5px;
      margin-top: 1px;
      color: var(--muted);
      font-size: 11px;
    }
    .badge {
      border: 1px solid var(--line);
      border-radius: 4px;
      padding: 0 4px;
    }
    .badge-protected { color: var(--danger); border-color: var(--danger); }
    .action {
      flex: none;
      padding: 4px 10px;
      border: 1px solid var(--accent);
      border-radius: 5px;
      background: var(--accent);
      color: var(--accent-text);
      font: inherit;
      font-weight: 600;
      cursor: pointer;
    }
    .action[disabled] {
      background: transparent;
      color: var(--muted);
      border-color: var(--line);
      cursor: default;
    }
    .empty { padding: 8px 4px 10px; color: var(--muted); }
    .foot {
      display: flex;
      align-items: center;
      justify-content: space-between;
      gap: 8px;
      padding: 6px 10px 8px;
      border-top: 1px solid var(--line);
    }
    .notice { color: var(--muted); font-size: 11px; flex: 1; min-width: 0; }
    .hide {
      border: 0;
      background: transparent;
      color: var(--accent);
      font: inherit;
      cursor: pointer;
      padding: 0;
      flex: none;
    }
    .hide:hover { text-decoration: underline; }
  `;

  function el(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined && text !== null) node.textContent = text;
    return node;
  }

  function ensureUi() {
    if (host) return;
    host = document.createElement('div');
    host.id = 'sluice-page-button-host';
    shadow = host.attachShadow({ mode: 'closed' });

    const style = document.createElement('style');
    style.textContent = STYLE;
    shadow.appendChild(style);

    const wrap = el('div', 'wrap');
    const pill = el('button', 'pill');
    pill.type = 'button';
    pill.setAttribute('aria-label', msg('panelLabel', 'Sluice'));
    pill.appendChild(el('span', 'dot'));
    pill.appendChild(el('span', '', msg('panelLabel', 'Sluice')));
    pill.addEventListener('click', () => {
      panelOpen = !panelOpen;
      render();
      updateVisibility();
    });
    wrap.appendChild(pill);

    const panel = el('div', 'panel');
    panel.hidden = true;

    const head = el('div', 'head');
    head.appendChild(el('div', 'head-title', msg('panelLabel', 'Sluice')));
    const close = el('button', 'close', msg('panelHide'));
    close.type = 'button';
    close.addEventListener('click', () => {
      panelOpen = false;
      buttonHidden = true;
      // The service worker owns the per-site preference (chrome.storage.local).
      send({ type: 'setHidden', hidden: true });
      applyHidden();
      updateVisibility();
    });
    head.appendChild(close);
    panel.appendChild(head);

    const body = el('div', 'body');
    panel.appendChild(body);

    const foot = el('div', 'foot');
    const notice = el('span', 'notice');
    foot.appendChild(notice);
    panel.appendChild(foot);

    wrap.appendChild(panel);
    shadow.appendChild(wrap);

    ui = { wrap, pill, panel, body, notice };
    (document.documentElement || document.body).appendChild(host);
    render();
  }

  function applyHidden() {
    if (!ui) return;
    ui.wrap.hidden = buttonHidden && !panelOpen;
  }

  function typeLabel(entry) {
    if (entry.typeKey) return msg(entry.typeKey, entry.kind || '');
    return entry.kind || '';
  }

  function render() {
    if (!ui) return;
    const { panel, body, notice } = ui;
    panel.hidden = !panelOpen;
    if (!panelOpen) return;
    body.textContent = '';
    notice.textContent = '';
    if (!Array.isArray(entries) || entries.length === 0) {
      body.appendChild(el('div', 'empty', msg('empty')));
      return;
    }
    for (const entry of entries) {
      const row = el('div', entry.protected ? 'item item-protected' : 'item');
      const meta = el('div', 'meta');
      const name = el('div', 'name', entry.name || entry.host || '');
      name.title = entry.name || entry.host || '';
      meta.appendChild(name);
      const tags = el('div', 'tags');
      tags.appendChild(el('span', 'badge', typeLabel(entry)));
      if (entry.sizeLabel) tags.appendChild(el('span', '', entry.sizeLabel));
      if (entry.quality) tags.appendChild(el('span', '', `${msg('qualityLabel')} ${entry.quality}`));
      if (entry.protected) {
        const prot = el('span', 'badge badge-protected', msg('protected'));
        prot.title = msg('protectedHint');
        tags.appendChild(prot);
      }
      meta.appendChild(tags);
      row.appendChild(meta);

      const action = el('button', 'action', msg('download'));
      action.type = 'button';
      if (entry.protected) {
        action.disabled = true;
        action.title = msg('protectedHint');
      } else {
        action.addEventListener('click', () => {
          notice.textContent = '';
          send({ type: 'downloadEntry', id: entry.id }).then((result) => {
            if (result && result.ok) notice.textContent = msg('sendOk');
            else notice.textContent = (result && result.message) || msg('sendFail');
            refreshState();
          });
        });
      }
      row.appendChild(action);
      body.appendChild(row);
    }
  }

  function updateVisibility() {
    const shouldShow = !!playingVideoEl || panelOpen;
    if (!shouldShow && !host) return;
    ensureUi();
    applyHidden();
    host.style.display = shouldShow ? 'block' : 'none';
  }

  function setCurrentHost(host) {
    currentHost = typeof host === 'string' ? host : '';
  }

  async function refreshState() {
    const state = await send({ type: 'getState' });
    if (!state || typeof state !== 'object') return;
    entries = Array.isArray(state.entries) ? state.entries : [];
    if (typeof state.host === 'string' && state.host !== '') currentHost = state.host;
    buttonHidden = state.hidden === true;
    updateVisibility();
    render();
  }

  function onRuntimeMessage(message) {
    if (!message || typeof message !== 'object') return;
    if (message.type === 'entriesChanged' || message.type === 'refresh') {
      refreshState();
    }
  }

  if (chrome.runtime && chrome.runtime.onMessage) {
    chrome.runtime.onMessage.addListener(onRuntimeMessage);
  }

  async function start() {
    observeDom();
    attachPlayListeners();
    recomputePlaying();
    document.addEventListener('play', trackPlay, true);
    setCurrentHost(location.hostname);
    await refreshState();
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', start, { once: true });
  } else {
    start();
  }
})();

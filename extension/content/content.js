// Sluice content script: observes the page without trusting it.
// - Reports EME (`encrypted` events) and Alt+clicks to the service worker.
// - When a video is playing, shows a small button in a closed shadow root.
// - The panel is built from the same per-tab list the popup uses; the page can
//   only pick an entry id, never name a URL.
// - All text from the page or the service worker goes in through textContent.

(() => {
  // An embedded player runs in a page of its own; most frames never play anything.
  const embedded = !!window.top && window !== window.top;
  const watchedMedia = new WeakSet();
  let host = null;
  let shadow = null;
  let ui = null;
  let entries = [];
  let currentGroups = null;
  let currentDocGen = '';
  let buttonHidden = false;
  let floating = false;
  let refused = false;
  let panelOpen = false;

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
      // Chrome drops a $1 that nothing is given for; the caller fills it in.
      const value = chrome.i18n.getMessage(key, ['$1']);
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
    if (!media) return;
    if (media.matches('video') && !media.paused && !media.ended) trackPlayer(media);
    if (watchedMedia.has(media)) return;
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

  let observing = false;
  let observer = null;
  function observeDom() {
    if (observing) return;
    observing = true;
    scanMedia(document);
    observer = new MutationObserver((mutations) => {
      let removed = false;
      for (const video of players) {
        if (!video.isConnected) {
          untrack(video);
          removed = true;
        }
      }
      if (removed) reportPlayers();
      if (lastPlayed && !lastPlayed.isConnected) lastPlayed = null;
      if (anchor && !anchor.isConnected) updateVisibility();
      else if (players.size) schedulePlacement();
      for (const mutation of mutations) {
        for (const node of mutation.addedNodes) {
          if (node.nodeType !== 1) continue;
          if (node.matches('video, audio')) watchMedia(node);
          else scanMedia(node);
        }
      }
    });
    observer.observe(document.documentElement || document, { childList: true, subtree: true });
  }

  // --- players inside a shadow root -------------------------------------------

  const MEDIA_EVENTS = ['play', 'playing', 'pause', 'ended', 'emptied'];
  const SEARCH_PAUSE_MS = 2000;
  const openedRoots = new WeakSet();
  let searchTimer = 0;
  let searchedAt = 0;

  function shadowRootOf(node) {
    if (node.shadowRoot) return node.shadowRoot;
    // A closed root is found this way too. Only elements a page defines itself are worth asking about.
    return node.localName.includes('-') ? chrome.dom?.openOrClosedShadowRoot?.(node) ?? null : null;
  }

  /** Media events stay inside a shadow root, so listen in each one that holds a video. */
  function openRoots(from) {
    for (const node of from.querySelectorAll('*')) {
      const root = shadowRootOf(node);
      if (!root) continue;
      openRoots(root);
      if (openedRoots.has(root) || !root.querySelector('video, audio')) continue;
      openedRoots.add(root);
      observeDom();
      root.addEventListener('encrypted', onEncrypted, true);
      for (const event of MEDIA_EVENTS) root.addEventListener(event, onMediaStateChange, true);
      observer.observe(root, { childList: true, subtree: true });
      scanMedia(root);
    }
  }

  /** A file was found but no player is known: look for one where the page keeps it apart. */
  function searchRoots() {
    if (players.size || searchTimer) return;
    searchTimer = setTimeout(() => {
      searchTimer = 0;
      searchedAt = Date.now();
      if (players.size) return;
      openRoots(document);
      if (!players.size) return;
      updateVisibility();
      reportPlayers();
      refreshState();
    }, Math.max(0, searchedAt + SEARCH_PAUSE_MS - Date.now()));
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

  chrome.storage.onChanged.addListener((changes, area) => {
    if (area === 'local' && changes.floating) {
      floating = changes.floating.newValue === true;
      if (embedded) refreshState();
      updateVisibility();
    }
    if (area === 'local' && changes.hiddenSites) refreshState();
    if (area === 'local' && changes.consent) refreshState().then(() => reportPlayers());
  });

  // --- playing state ----------------------------------------------------------

  const players = new Set();
  const playerIds = new WeakMap();
  const playerPlayTs = new WeakMap();
  let nextPlayerSeq = 0;
  let lastInteractedPlayerId = null;
  let lastInteractedVideo = null;
  let lockedPlayerId = null;
  // Paused to open the popup, most likely; still the one that was being watched.
  let lastPlayed = null;
  let anchor = null;
  let resizeObserver;
  let frame = 0;

  function playerIdFor(video) {
    if (!video) return '';
    let id = playerIds.get(video);
    if (!id) {
      id = `p-${++nextPlayerSeq}`;
      playerIds.set(video, id);
    }
    return id;
  }

  function snapshotPlayers() {
    const out = [];
    for (const video of players.size || !lastPlayed ? players : [lastPlayed]) {
      if (!video.isConnected) continue;
      const sources = [];
      if (typeof video.querySelectorAll === 'function') {
        for (const s of video.querySelectorAll('source')) {
          const raw = (typeof s.src === 'string' && s.src) || (typeof s.getAttribute === 'function' ? s.getAttribute('src') : '');
          if (typeof raw === 'string' && /^https?:\/\//i.test(raw)) sources.push(raw.slice(0, 2048));
          if (sources.length >= 8) break;
        }
      }
      const curSrc = typeof video.currentSrc === 'string' ? video.currentSrc : '';
      const rawSrc = typeof video.src === 'string' ? video.src : '';
      const srcHint = /^https?:\/\//i.test(curSrc) ? curSrc : (/^https?:\/\//i.test(rawSrc) ? rawSrc : '');
      const isBlob = curSrc.startsWith('blob:') || rawSrc.startsWith('blob:');
      const rect = typeof video.getBoundingClientRect === 'function' ? video.getBoundingClientRect() : null;
      const area = rect ? Math.max(0, (rect.right - rect.left) * (rect.bottom - rect.top)) : 0;
      const rawTitle = (typeof video.getAttribute === 'function' && (video.getAttribute('aria-label') || video.getAttribute('title')))
        || (typeof video.title === 'string' ? video.title : '');
      out.push({
        playerId: playerIdFor(video),
        title: typeof rawTitle === 'string' ? rawTitle.slice(0, 120) : '',
        srcHint: srcHint.slice(0, 2048),
        sources,
        playing: !video.paused && !video.ended,
        area,
        isBlob,
        isCrossOrigin: false,
        playTs: playerPlayTs.get(video) || 0,
      });
      if (out.length >= 24) break;
    }
    return out;
  }

  function activePlayerIdForRequest() {
    if (panelOpen && lockedPlayerId) return lockedPlayerId;
    if (anchor) return playerIdFor(anchor);
    if (lastInteractedPlayerId) return lastInteractedPlayerId;
    let largest = lastPlayed?.isConnected ? lastPlayed : null;
    let most = -1;
    for (const video of players) {
      const { left, right, top, bottom } = video.getBoundingClientRect();
      const area = (right - left) * (bottom - top);
      if (area > most) [largest, most] = [video, area];
    }
    return largest ? playerIdFor(largest) : '';
  }

  // The popup names the video that plays, with or without the button on the page.
  function reportPlayers(again = false) {
    if (refused) return Promise.resolve(null);
    return send({
      type: 'reportPlayers',
      docGen: currentDocGen,
      activePlayerId: activePlayerIdForRequest(),
      players: snapshotPlayers(),
    }).then((res) => {
      if (res && typeof res.docGen === 'string' && res.docGen !== currentDocGen) {
        currentDocGen = res.docGen;
        globalThis.sluiceMedia?.setDocGen?.(currentDocGen);
      }
      if (res?.stale && !again) return reportPlayers(true);
      return res;
    });
  }

  function schedulePlacement() {
    if (frame || !players.size || !floating || buttonHidden || !entries.length) return;
    frame = requestAnimationFrame(() => {
      frame = 0;
      updateVisibility();
    });
  }

  function trackPlayer(media) {
    if (players.has(media)) return;
    players.add(media);
    playerIdFor(media);
    if (!playerPlayTs.has(media)) playerPlayTs.set(media, Date.now());
    resizeObserver.observe(media);
    schedulePlacement();
  }

  function untrack(media) {
    players.delete(media);
    if (lastInteractedVideo === media) {
      lastInteractedVideo = null;
      lastInteractedPlayerId = null;
    }
    resizeObserver.unobserve(media);
  }

  function onMediaStateChange({ target, type }) {
    if (!target.matches?.('video')) return;
    observeDom();
    if (!target.paused && !target.ended) trackPlayer(target);
    else if (!panelOpen || target !== anchor) {
      untrack(target);
      // Emptied means another video takes its place.
      if (type === 'emptied') lastPlayed = null;
      else if (!players.size) lastPlayed = target;
    }
    updateVisibility();
    reportPlayers();
    if (embedded) refreshState();
  }

  function playerPlacement(video) {
    if (!video.checkVisibility({ checkOpacity: true, checkVisibilityCSS: true })) return null;
    const { left, right, top, bottom } = video.getBoundingClientRect();
    const rect = { left, right, top, bottom };
    const around = (node) => node.assignedSlot || node.parentElement || node.getRootNode?.().host;
    for (let parent = around(video); parent && parent !== document.documentElement; parent = around(parent)) {
      const style = getComputedStyle(parent);
      if (style.overflowX === 'visible' && style.overflowY === 'visible') continue;
      const clip = parent.getBoundingClientRect();
      if (style.overflowX !== 'visible') {
        rect.left = Math.max(rect.left, clip.left);
        rect.right = Math.min(rect.right, clip.right);
      }
      if (style.overflowY !== 'visible') {
        rect.top = Math.max(rect.top, clip.top);
        rect.bottom = Math.min(rect.bottom, clip.bottom);
      }
    }
    return globalThis.sluiceMedia.placement(rect, document.documentElement.clientWidth, window.innerHeight);
  }

  function dismiss(restoreFocus = false) {
    if (!panelOpen) return;
    panelOpen = false;
    lockedPlayerId = null;
    render();
    updateVisibility();
    if (restoreFocus && ui?.pill && typeof ui.pill.focus === 'function') ui.pill.focus();
  }

  // --- shadow DOM UI ----------------------------------------------------------

  const STYLE = `
    :host {
      all: initial;
      position: fixed;
      inset: auto;
      width: max-content;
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
    [hidden] { display: none !important; }
    .tags { align-items: center; }
    .quality {
      font: inherit;
      font-weight: 600;
      color: var(--accent);
      background: var(--bg);
      border: 1px solid var(--line);
      padding: 3px 5px;
      border-radius: 5px;
      cursor: pointer;
    }
    .quality:focus-visible { outline: 2px solid var(--accent); }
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
      color: var(--accent);
      font: 700 16px/1 system-ui;
    }
    .panel {
      position: absolute;
      width: min(320px, calc(100vw - 16px));
      box-shadow: 0 6px 24px #0003;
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
      overflow-wrap: anywhere;
      display: -webkit-box;
      -webkit-line-clamp: 2;
      -webkit-box-orient: vertical;
      overflow: hidden;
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
    .group-heading {
      padding: 6px 4px 2px;
      font-size: 11px;
      font-weight: 600;
      color: var(--muted);
    }
    .group-heading-current { color: var(--text); }
    .item-current { border-color: var(--accent); }
    .group-note {
      margin-top: 2px;
      font-size: 11px;
      color: var(--muted);
    }
    .group-others {
      display: flex;
      flex-direction: column;
      gap: 4px;
    }
    .group-others > summary { cursor: pointer; }
    .group-others > summary:focus-visible {
      outline: 2px solid var(--accent);
      outline-offset: 2px;
    }
    @media (prefers-reduced-motion: reduce) {
      *, *::before, *::after {
        animation: none !important;
        transition: none !important;
        scroll-behavior: auto !important;
      }
    }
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
    .actions { flex: none; display: flex; flex-direction: column; gap: 4px; }
    .action-quiet { background: transparent; color: var(--accent); }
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
    if (host) {
      if (!host.isConnected) (document.documentElement || document.body).appendChild(host);
      return;
    }
    host = document.createElement('div');
    host.id = 'sluice-page-button-host';
    shadow = host.attachShadow({ mode: 'closed' });

    const style = document.createElement('style');
    style.textContent = STYLE;
    shadow.appendChild(style);

    const wrap = el('div', 'wrap');
    const pill = el('button', 'pill');
    pill.type = 'button';
    pill.title = 'Sluice · ' + msg('floatingLabel');
    pill.setAttribute('aria-label', pill.title);
    pill.appendChild(el('span', 'dot', '↓'));
    pill.appendChild(el('span', '', msg('download')));
    pill.addEventListener('click', () => {
      panelOpen = !panelOpen;
      if (panelOpen) {
        lockedPlayerId = anchor ? playerIdFor(anchor) : null;
        ui.notice.textContent = '';
        reportPlayers();
        refreshState();
      } else {
        lockedPlayerId = null;
      }
      render();
      updateVisibility();
    });
    wrap.appendChild(pill);

    const panel = el('div', 'panel');
    panel.hidden = true;
    panel.setAttribute('role', 'region');
    panel.setAttribute('aria-label', msg('panelLabel', 'Sluice'));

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
    ui.pill.setAttribute('aria-expanded', String(panelOpen));
    panel.hidden = !panelOpen;
    if (!panelOpen) return;
    body.textContent = '';
    if (globalThis.sluiceMedia?.renderGroupedList && currentGroups && (Array.isArray(currentGroups.current) || Array.isArray(currentGroups.others))) {
      globalThis.sluiceMedia.renderGroupedList(body, currentGroups, {
        msg,
        onDownload: (group, choice, _action, sound) => {
          notice.textContent = '';
          if (lockedPlayerId && (!anchor || !anchor.isConnected || playerIdFor(anchor) !== lockedPlayerId)) {
            dismiss();
            return;
          }
          send({
            type: 'downloadEntry',
            id: group.entryId || group.groupId || group.id,
            choice,
            docGen: group.docGen || currentDocGen,
            playerId: lockedPlayerId || '',
            ...(sound ? { sound } : {}),
          }).then((result) => {
            if (result && result.ok) notice.textContent = msg('sendOk');
            else notice.textContent = (result && result.message) || msg('sendFail');
            refreshState();
          });
        },
      });
      return;
    }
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
      const quality = globalThis.sluiceMedia.picker(entry, msg);
      if (quality) tags.appendChild(quality);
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
          send({ type: 'downloadEntry', id: entry.id, choice: quality?.value }).then((result) => {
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
    const candidates = [];
    const enabled = globalThis.sluiceMedia.visible(floating, buttonHidden, players.size > 0, panelOpen, entries);
    for (const video of players) {
      if (!video.isConnected || ((video.paused || video.ended) && !(panelOpen && video === anchor))) {
        untrack(video);
        continue;
      }
      if (!enabled || (panelOpen && video !== anchor)) continue;
      const pos = playerPlacement(video);
      if (pos) candidates.push({ playerId: playerIdFor(video), video, pos });
    }
    const best = globalThis.sluiceMedia.chooseAnchor(candidates, {
      panelOpen,
      lockedPlayerId,
      lastInteractedPlayerId,
    });
    if (!best) {
      if (panelOpen && anchor && (anchor.paused || anchor.ended || !anchor.isConnected)) untrack(anchor);
      anchor = null;
      lockedPlayerId = null;
      panelOpen = false;
      if (ui) {
        ui.panel.hidden = true;
        ui.pill.setAttribute('aria-expanded', 'false');
        host.style.display = 'none';
      }
      return;
    }
    anchor = best.video;
    const { x, y, menuX, above, height } = best.pos;
    ensureUi();
    applyHidden();
    Object.assign(host.style, { display: 'block', left: x + 'px', top: y + 'px' });
    Object.assign(ui.panel.style, {
      left: (menuX - x) + 'px',
      top: above ? 'auto' : 'calc(100% + 6px)',
      bottom: above ? 'calc(100% + 6px)' : 'auto',
      maxHeight: height + 'px',
    });
  }

  let stateRevision = 0;
  async function refreshState() {
    if (embedded && !players.size && !panelOpen) return;
    const current = ++stateRevision;
    const state = await send({
      type: 'getState',
      playerId: activePlayerIdForRequest(),
      docGen: currentDocGen,
    });
    if (current !== stateRevision || !state || typeof state !== 'object') return;
    if (typeof state.docGen === 'string') {
      if (state.docGen !== currentDocGen) {
        currentDocGen = state.docGen;
        globalThis.sluiceMedia?.setDocGen?.(currentDocGen);
      }
    }
    currentGroups = state.groups && typeof state.groups === 'object' ? state.groups : null;
    entries = Array.isArray(state.entries) ? state.entries : [];
    buttonHidden = state.hidden === true;
    refused = state.needsConsent === true;
    if (entries.length) searchRoots();
    updateVisibility();
    render();
  }

  function onRuntimeMessage(message) {
    if (!message || typeof message !== 'object') return;
    if (message.type === 'entriesChanged' || message.type === 'refresh') {
      if (embedded) searchRoots();
      refreshState();
    }
  }

  if (chrome.runtime && chrome.runtime.onMessage) {
    chrome.runtime.onMessage.addListener(onRuntimeMessage);
  }

  async function start() {
    floating = (await chrome.storage.local.get('floating')).floating === true;
    resizeObserver = new ResizeObserver(schedulePlacement);
    resizeObserver.observe(document.documentElement);
    if (!embedded || document.querySelector('video, audio')) observeDom();
    if (embedded) window.addEventListener('pagehide', () => { if (players.size) { players.clear(); reportPlayers(); } });
    window.addEventListener('pageshow', (event) => { if (event.persisted) refreshState().then(() => reportPlayers()); });
    window.addEventListener('scroll', schedulePlacement, { capture: true, passive: true });
    window.addEventListener('resize', schedulePlacement, { passive: true });
    document.addEventListener('fullscreenchange', schedulePlacement);
    document.addEventListener('pointerdown', (event) => {
      const path = typeof event.composedPath === 'function' ? event.composedPath() : [];
      if (panelOpen && !path.includes(host)) {
        dismiss();
        return;
      }
      if (event.isTrusted === false) return;
      const video = path.find((node) => node && typeof node.matches === 'function' && node.matches('video'))
        || (event.target && typeof event.target.matches === 'function' && event.target.matches('video') ? event.target : null);
      if (video && video.isConnected && players.has(video)) {
        lastInteractedVideo = video;
        lastInteractedPlayerId = playerIdFor(video);
        updateVisibility();
        reportPlayers();
        refreshState();
      }
    }, true);
    document.addEventListener('keydown', (event) => {
      if (panelOpen && event.key === 'Escape') dismiss(true);
    }, true);
    for (const event of MEDIA_EVENTS) {
      document.addEventListener(event, onMediaStateChange, true);
    }
    await refreshState();
    if (players.size) reportPlayers();
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', start, { once: true });
  } else {
    start();
  }
})();

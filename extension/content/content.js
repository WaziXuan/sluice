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
  let refused = true;
  let panelOpen = false;
  let hostHovered = false;
  let pillFocused = false;
  let sentTimer = null;
  const SENT_CONFIRM_MS = 1200;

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
    if (media.matches('video')) {
      const tokens = posterTokensFor(media);
      if (!media.paused && !media.ended) trackPlayer(media);
      else if (isEligibleKnownVideo(media)) {
        trackKnownVideo(media);
        scheduleMetaReport();
      } else if (tokens.length) {
        scheduleMetaReport();
      }
    }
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
      for (const video of [...knownVideos]) {
        if (!video.isConnected) {
          untrack(video);
          removed = true;
        }
      }
      for (const video of [...players]) {
        if (!video.isConnected) {
          untrack(video);
          removed = true;
        }
      }
      if (lastPlayed && !lastPlayed.isConnected) {
        lastPlayed = null;
        removed = true;
      }
      if (removed) reportPlayers();
      if (anchor && !anchor.isConnected) updateVisibility();
      else if (knownVideos.size || highlightedPlayerId) schedulePlacement();
      for (const mutation of mutations) {
        if (mutation.type === 'attributes') {
          const target = mutation.target;
          const video = target?.matches?.('video') ? target : (target?.matches?.('source') ? target.parentElement : null);
          if (video?.matches?.('video') && video.isConnected) {
            if (hasDirectSource(video) || hasVideoPoster(video) || (typeof video.readyState === 'number' && video.readyState >= 1)) {
              emptiedVideos.delete(video);
            }
            if (isEligibleKnownVideo(video)) {
              trackKnownVideo(video);
              scheduleMetaReport();
            }
          }
          continue;
        }
        for (const node of mutation.addedNodes) {
          if (node.nodeType !== 1) continue;
          if (node.matches('video, audio')) watchMedia(node);
          else scanMedia(node);
        }
      }
    });
    observer.observe(document.documentElement || document, {
      childList: true,
      subtree: true,
      attributes: true,
      attributeFilter: ['src', 'poster'],
    });
  }

  // --- players inside a shadow root -------------------------------------------

  const MEDIA_EVENTS = ['play', 'playing', 'pause', 'ended', 'emptied'];
  const META_EVENTS = ['loadedmetadata', 'loadeddata', 'durationchange', 'seeked'];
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
      for (const event of META_EVENTS) root.addEventListener(event, onMediaMetaChange, true);
      observer.observe(root, { childList: true, subtree: true });
      scanMedia(root);
    }
  }

  /** A file was found but no player is known: look for one where the page keeps it apart. */
  function searchRoots() {
    if (knownVideos.size || searchTimer) return;
    searchTimer = setTimeout(() => {
      searchTimer = 0;
      searchedAt = Date.now();
      if (knownVideos.size) return;
      openRoots(document);
      if (!knownVideos.size) return;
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
      floating = changes.floating.newValue !== false;
      if (embedded) refreshState();
      updateVisibility();
    }
    if (area === 'local' && changes.hiddenSites) refreshState();
    if (area === 'local' && changes.consent) refreshState().then(() => reportPlayers());
  });

  // --- playing state ----------------------------------------------------------

  const players = new Set();
  const knownVideos = new Set();
  const emptiedVideos = new WeakSet();
  const playerIds = new WeakMap();
  const playerPlayTs = new WeakMap();
  const playerCachedTokens = new WeakMap();
  const playerThumbs = new WeakMap();
  const posterLoads = new WeakMap();
  const thumbTimers = new WeakMap();
  let thumbCanvas = null;
  let nextPlayerSeq = 0;
  let lastInteractedPlayerId = null;
  let lastInteractedVideo = null;
  let hoveredPlayerId = null;
  let lockedPlayerId = null;
  let highlightedPlayerId = '';
  let metaReportTimer = 0;
  // Paused to open the popup, most likely; still the one that was being watched.
  let lastPlayed = null;
  let anchor = null;
  let resizeObserver;
  let frame = 0;

  const GENERIC_VIDEO_LABELS = /^(?:video|embedded video|video player|media player|html5 video|player|视频|视频播放器|播放器|内嵌视频)$/i;
  const NON_ID_PATH_WORDS = new Set([
    'amplify_video', 'amplify_video_thumb', 'ext_tw_video', 'ext_tw_video_thumb',
    'tweet_video', 'tweet_video_thumb', 'playlist', 'playlists', 'master', 'index',
    'manifest', 'media', 'video', 'videos', 'audio', 'stream', 'streams', 'thumb',
    'thumbs', 'thumbnail', 'thumbnails', 'poster', 'preview', 'previews', 'hls', 'dash',
  ]);

  function cleanText(raw, maxLen = 90) {
    if (typeof raw !== 'string') return '';
    const text = raw.replace(/\s+/g, ' ').trim();
    return text.length > maxLen ? text.slice(0, maxLen) : text;
  }

  const SAFE_THUMB_DATA_RE = /^data:image\/(?:webp|jpeg|png);base64,[A-Za-z0-9+/=]{16,16384}$/;

  function isRandomAlnumToken(stem) {
    if (!/^[A-Za-z0-9_-]{10,44}$/.test(stem)) return false;
    if (!/[A-Z]/.test(stem) || !/[a-z]/.test(stem)) return false;
    const parts = stem.match(/[A-Z]?[a-z]+|[A-Z]+(?![a-z])|\d+/g) || [];
    if (parts.length < 5) return false;
    const letterParts = parts.filter((p) => /[A-Za-z]/.test(p));
    if (letterParts.every((p) => p.length <= 4)) return true;
    const compactLen = stem.replace(/[_-]/g, '').length;
    return parts.length >= 6 && (compactLen / parts.length) < 2.35;
  }

  function extractMediaTokens(rawUrl) {
    if (typeof rawUrl !== 'string' || !/^https?:\/\//i.test(rawUrl)) return [];
    let pathname = '';
    try { pathname = new URL(rawUrl).pathname; } catch { return []; }
    const out = [];
    for (const seg of pathname.split('/')) {
      if (!seg) continue;
      const stem = seg
        .replace(/(?::[a-z0-9_]+)?$/i, '')
        .replace(/\.(?:jpg|jpeg|png|webp|avif|gif|m3u8|mpd|mp4|webm|m4s|ts)$/i, '');
      if (!stem || NON_ID_PATH_WORDS.has(stem.toLowerCase()) || /^\d{2,5}x\d{2,5}$/i.test(stem)) continue;
      if (/^\d{10,24}$/.test(stem)) {
        if (!out.includes(stem)) out.push(stem);
        continue;
      }
      if (/^[A-Za-z0-9_-]{11,36}$/.test(stem) && (
        (/[A-Z]/.test(stem) && /[a-z]/.test(stem) && /\d/.test(stem))
        || isRandomAlnumToken(stem)
      )) {
        if (!out.includes(stem)) out.push(stem);
      }
    }
    return out.slice(0, 8);
  }

  function firstSourceHttpUrl(video) {
    if (!video) return '';
    if (typeof video.querySelector === 'function') {
      const s = video.querySelector('source[src]');
      const raw = (typeof s?.src === 'string' && s.src) || (typeof s?.getAttribute === 'function' ? s.getAttribute('src') : '');
      const resolved = resolveHttpUrl(raw);
      if (resolved) return resolved;
    }
    if (typeof video.querySelectorAll === 'function') {
      for (const s of video.querySelectorAll('source')) {
        const raw = (typeof s?.src === 'string' && s.src) || (typeof s?.getAttribute === 'function' ? s.getAttribute('src') : '');
        const resolved = resolveHttpUrl(raw);
        if (resolved) return resolved;
      }
    }
    return '';
  }

  function videoSrcKey(video) {
    if (!video) return '';
    const curSrc = typeof video.currentSrc === 'string' && video.currentSrc ? video.currentSrc : '';
    if (curSrc) return curSrc;
    const rawSrc = typeof video.src === 'string' && video.src ? video.src : '';
    if (rawSrc) return rawSrc;
    return firstSourceHttpUrl(video);
  }

  function posterTokensFor(video) {
    const srcKey = videoSrcKey(video);
    const tokens = [];
    const addFrom = (u) => {
      for (const tok of extractMediaTokens(u)) {
        if (!tokens.includes(tok) && tokens.length < 8) tokens.push(tok);
      }
    };
    const poster = (typeof video.poster === 'string' && video.poster)
      || (typeof video.getAttribute === 'function' ? video.getAttribute('poster') : '');
    if (poster) addFrom(poster);
    if (!tokens.length && typeof video.parentElement?.querySelectorAll === 'function') {
      let box = video.parentElement;
      for (let i = 0; i < 5 && box?.parentElement; i += 1) {
        if (typeof box.querySelectorAll === 'function' && box.querySelectorAll('video').length > 1) break;
        for (const img of [...box.querySelectorAll('img')].slice(0, 4)) {
          const src = (typeof img.currentSrc === 'string' && img.currentSrc) || (typeof img.src === 'string' ? img.src : '');
          if (src) addFrom(src);
        }
        if (!tokens.length) {
          for (const styled of [...box.querySelectorAll('[style*="background"]')].slice(0, 6)) {
            const bg = styled?.style?.backgroundImage;
            if (typeof bg === 'string') {
              const m = /url\(["']?(https?:\/\/[^"')]+)["']?\)/i.exec(bg);
              if (m) addFrom(m[1]);
            }
          }
        }
        if (tokens.length) break;
        box = box.parentElement;
      }
    }
    if (tokens.length) {
      playerCachedTokens.set(video, { srcKey, tokens });
      return tokens;
    }
    const prior = playerCachedTokens.get(video);
    if (prior && (!prior.srcKey || (srcKey && prior.srcKey === srcKey))) {
      return [...prior.tokens];
    }
    return [];
  }

  function hasDirectSource(video) {
    if (!video) return false;
    const curSrc = typeof video.currentSrc === 'string' ? video.currentSrc : '';
    const rawSrc = typeof video.src === 'string' ? video.src : '';
    if (curSrc || rawSrc) return true;
    if (typeof video.querySelector === 'function' && video.querySelector('source[src]')) return true;
    if (typeof video.querySelectorAll === 'function') {
      for (const s of video.querySelectorAll('source')) {
        const raw = (typeof s?.src === 'string' && s.src) || (typeof s?.getAttribute === 'function' ? s.getAttribute('src') : '');
        if (raw) return true;
      }
    }
    return false;
  }

  function hasVideoPoster(video) {
    return Boolean(
      (typeof video?.poster === 'string' && video.poster)
      || (typeof video?.getAttribute === 'function' && video.getAttribute('poster')),
    );
  }

  function isDecorativeVideo(video) {
    if (!video) return false;
    return video.loop === true && video.muted === true && !video.controls && !hasVideoPoster(video);
  }

  function isInMediaPlayerBox(video) {
    let node = video?.parentElement || null;
    for (let depth = 0; depth < 6 && node && node !== document.body && node !== document.documentElement; depth += 1) {
      const cls = typeof node.className === 'string' ? node.className : '';
      const role = typeof node.getAttribute === 'function' ? (node.getAttribute('role') || '') : '';
      const testId = typeof node.getAttribute === 'function' ? (node.getAttribute('data-testid') || '') : '';
      if (/\b(?:video-?player|media-?player|player-container|html5-video-player|vjs-tech|video-js|plyr|jwplayer|dplayer|artplayer|shaka-video-container)\b/i.test(cls)
        || /video.?player|media.?player/i.test(role)
        || /videoPlayer|videoComponent/i.test(testId)) {
        return true;
      }
      node = node.parentElement || null;
    }
    return false;
  }

  function isEligibleKnownVideo(video) {
    if (!video || !video.isConnected || emptiedVideos.has(video)) return false;
    if (players.has(video)) return true;
    if (hasDirectSource(video) || hasVideoPoster(video)) return true;
    if (typeof video.readyState === 'number' && video.readyState >= 1) return true;
    if (!video.paused && !video.ended) return true;
    return isInMediaPlayerBox(video);
  }

  function resolveHttpUrl(raw) {
    if (typeof raw !== 'string' || !raw.trim()) return '';
    try {
      const base = document.baseURI || window.location?.href || undefined;
      const parsed = base ? new URL(raw, base) : new URL(raw);
      return parsed.protocol === 'http:' || parsed.protocol === 'https:' ? parsed.href : '';
    } catch {
      return '';
    }
  }

  function isSameOriginUrl(rawUrl) {
    try {
      const origin = window.location?.origin;
      if (!origin || origin === 'null') return false;
      return new URL(rawUrl).origin === origin;
    } catch {
      return false;
    }
  }

  function drawToThumbCanvas(source, vw, vh) {
    if (!(vw > 0 && vh > 0) || typeof document.createElement !== 'function') {
      return { ok: false, tainted: false, data: '' };
    }
    try {
      const tw = 96;
      const th = 64;
      if (!thumbCanvas) {
        const c = document.createElement('canvas');
        if (!c || typeof c.getContext !== 'function' || typeof c.toDataURL !== 'function') {
          return { ok: false, tainted: false, data: '' };
        }
        c.width = tw;
        c.height = th;
        thumbCanvas = c;
      }
      const ctx = thumbCanvas.getContext('2d');
      if (!ctx || typeof ctx.drawImage !== 'function') return { ok: false, tainted: false, data: '' };
      const scale = Math.max(tw / vw, th / vh);
      const sw = Math.min(vw, tw / scale);
      const sh = Math.min(vh, th / scale);
      const sx = Math.max(0, (vw - sw) / 2);
      const sy = Math.max(0, (vh - sh) / 2);
      ctx.clearRect?.(0, 0, tw, th);
      ctx.drawImage(source, sx, sy, sw, sh, 0, 0, tw, th);
      let data = thumbCanvas.toDataURL('image/webp', 0.62);
      if (typeof data !== 'string' || !SAFE_THUMB_DATA_RE.test(data)) {
        data = thumbCanvas.toDataURL('image/jpeg', 0.6);
      }
      if (typeof data === 'string' && SAFE_THUMB_DATA_RE.test(data)) {
        return { ok: true, tainted: false, data };
      }
      return { ok: false, tainted: false, data: '' };
    } catch {
      thumbCanvas = null;
      return { ok: false, tainted: true, data: '' };
    }
  }

  function posterCandidateFor(video) {
    const rawPoster = (typeof video?.poster === 'string' && video.poster)
      || (typeof video?.getAttribute === 'function' ? video.getAttribute('poster') : '');
    const posterUrl = resolveHttpUrl(rawPoster);
    if (posterUrl) return { url: posterUrl, img: null };
    if (typeof video?.parentElement?.querySelectorAll === 'function') {
      let box = video.parentElement;
      for (let i = 0; i < 5 && box && box !== document.body && box !== document.documentElement; i += 1) {
        if (typeof box.querySelectorAll === 'function' && box.querySelectorAll('video').length > 1) break;
        for (const img of [...box.querySelectorAll('img')].slice(0, 4)) {
          if (!img || !img.complete) continue;
          const nw = typeof img.naturalWidth === 'number' ? img.naturalWidth : 0;
          const nh = typeof img.naturalHeight === 'number' ? img.naturalHeight : 0;
          if (!(nw > 0 && nh > 0)) continue;
          const rawSrc = (typeof img.currentSrc === 'string' && img.currentSrc) || (typeof img.src === 'string' ? img.src : '');
          const imgUrl = resolveHttpUrl(rawSrc);
          if (imgUrl) return { url: imgUrl, img };
        }
        box = box.parentElement;
      }
    }
    return null;
  }

  function capturePosterThumb(video, srcKey) {
    const candidate = posterCandidateFor(video);
    if (!candidate) return '';
    const prevLoad = posterLoads.get(video);
    if (prevLoad && prevLoad.srcKey === srcKey && prevLoad.posterUrl === candidate.url) {
      const existing = playerThumbs.get(video);
      return existing && existing.srcKey === srcKey ? existing.data || '' : '';
    }
    const corsSafeDomImg = candidate.img && (
      isSameOriginUrl(candidate.url)
      || candidate.img.crossOrigin === 'anonymous'
      || candidate.img.crossOrigin === 'use-credentials'
    );
    if (corsSafeDomImg) {
      const res = drawToThumbCanvas(candidate.img, candidate.img.naturalWidth, candidate.img.naturalHeight);
      if (res.ok) {
        playerThumbs.set(video, { srcKey, data: res.data, atZero: true, fromPoster: true, tainted: false });
        posterLoads.set(video, { srcKey, posterUrl: candidate.url, state: 'done' });
        return res.data;
      }
      posterLoads.set(video, { srcKey, posterUrl: candidate.url, state: 'failed' });
      return '';
    }
    if (typeof Image !== 'function') return '';
    posterLoads.set(video, { srcKey, posterUrl: candidate.url, state: 'loading' });
    try {
      const img = new Image();
      img.crossOrigin = 'anonymous';
      img.onload = () => {
        const curLoad = posterLoads.get(video);
        if (!curLoad || curLoad.srcKey !== srcKey || curLoad.posterUrl !== candidate.url) return;
        if (!video.isConnected || emptiedVideos.has(video)) return;
        const curSrcKey = videoSrcKey(video);
        if (curSrcKey !== srcKey) return;
        const existing = playerThumbs.get(video);
        if (existing && existing.srcKey === srcKey && existing.data && !existing.fromPoster) return;
        const nw = typeof img.naturalWidth === 'number' && img.naturalWidth > 0 ? img.naturalWidth : (img.width || 0);
        const nh = typeof img.naturalHeight === 'number' && img.naturalHeight > 0 ? img.naturalHeight : (img.height || 0);
        const res = drawToThumbCanvas(img, nw, nh);
        if (res.ok) {
          playerThumbs.set(video, { srcKey, data: res.data, atZero: true, fromPoster: true, tainted: false });
          posterLoads.set(video, { srcKey, posterUrl: candidate.url, state: 'done' });
          reportPlayers().then(() => {
            if (panelOpen || (floating && !buttonHidden && !refused && entries.length)) refreshState();
          });
        } else {
          posterLoads.set(video, { srcKey, posterUrl: candidate.url, state: 'failed' });
        }
      };
      img.onerror = () => {
        const curLoad = posterLoads.get(video);
        if (curLoad && curLoad.srcKey === srcKey && curLoad.posterUrl === candidate.url) {
          posterLoads.set(video, { srcKey, posterUrl: candidate.url, state: 'failed' });
        }
      };
      img.src = candidate.url;
    } catch {
      posterLoads.set(video, { srcKey, posterUrl: candidate.url, state: 'failed' });
      return '';
    }
    const after = playerThumbs.get(video);
    return after && after.srcKey === srcKey ? after.data || '' : '';
  }

  function captureVideoThumb(video) {
    if (!video) return '';
    const srcKey = videoSrcKey(video);
    const vw = typeof video.videoWidth === 'number' ? video.videoWidth : 0;
    const vh = typeof video.videoHeight === 'number' ? video.videoHeight : 0;
    const readyLive = video.readyState >= 2 && vw > 0 && vh > 0;
    const curTime = typeof video.currentTime === 'number' && Number.isFinite(video.currentTime) ? video.currentTime : 0;
    const cached = playerThumbs.get(video);
    if (cached && cached.srcKey === srcKey) {
      if (cached.tainted) return '';
      if (cached.data && (!cached.atZero || !(readyLive && curTime > 0.25))) return cached.data;
    }
    if (!readyLive) {
      return cached && cached.srcKey === srcKey && cached.data ? cached.data : capturePosterThumb(video, srcKey);
    }
    if (cached && cached.srcKey === srcKey && cached.fromPoster && cached.data && !(curTime > 0.25)) {
      return cached.data;
    }
    const res = drawToThumbCanvas(video, vw, vh);
    if (res.ok) {
      playerThumbs.set(video, { srcKey, data: res.data, atZero: !(curTime > 0.25), fromPoster: false, tainted: false });
      return res.data;
    }
    if (res.tainted) {
      playerThumbs.set(video, { srcKey, data: '', atZero: false, fromPoster: false, tainted: true });
    }
    return '';
  }

  function contextTitleFor(video) {
    let node = video?.parentElement || null;
    for (let depth = 0; depth < 10 && node && node !== document.body && node !== document.documentElement; depth += 1) {
      const tag = typeof node.tagName === 'string' ? node.tagName.toLowerCase() : '';
      const role = typeof node.getAttribute === 'function' ? (node.getAttribute('role') || '').toLowerCase() : '';
      const testId = typeof node.getAttribute === 'function' ? (node.getAttribute('data-testid') || '') : '';
      const isCard = tag === 'article' || tag === 'figure' || role === 'article' || testId === 'tweet';
      if (isCard && typeof node.querySelector === 'function') {
        const tweetText = cleanText(node.querySelector('[data-testid="tweetText"]')?.textContent || '', 72);
        const userRaw = typeof node.querySelector('[data-testid="User-Name"]')?.textContent === 'string'
          ? node.querySelector('[data-testid="User-Name"]').textContent
          : '';
        const author = cleanText(userRaw.split(/[@·\n]/)[0] || '', 24);
        if (author && tweetText) return `${author} — ${tweetText}`;
        if (tweetText) return tweetText;
        if (author) return author;
        const caption = cleanText(
          node.querySelector('figcaption, h1, h2, h3, [data-testid="post-title"]')?.textContent || '',
          80,
        );
        if (caption && !GENERIC_VIDEO_LABELS.test(caption)) return caption;
        break;
      }
      node = node.parentElement || null;
    }
    return '';
  }

  function playerIdFor(video) {
    if (!video) return '';
    let id = playerIds.get(video);
    if (!id) {
      id = `p-${++nextPlayerSeq}`;
      playerIds.set(video, id);
    }
    return id;
  }

  function collectSnapshotVideos() {
    const base = [...players];
    if (lastPlayed && lastPlayed.isConnected && !emptiedVideos.has(lastPlayed) && !players.has(lastPlayed)) {
      base.push(lastPlayed);
    }
    const seen = new Set(base);
    const pool = [];
    if (typeof document.querySelectorAll === 'function') {
      for (const video of document.querySelectorAll('video')) {
        if (pool.length >= 120) break;
        pool.push(video);
      }
    }
    for (const video of knownVideos) {
      if (pool.length >= 120) break;
      pool.push(video);
    }
    const extras = [];
    const seenExtras = new Set();
    const vh = typeof window.innerHeight === 'number' && window.innerHeight > 0 ? window.innerHeight : 800;
    for (const video of pool) {
      if (!video || seen.has(video) || seenExtras.has(video) || !video.isConnected || emptiedVideos.has(video)) continue;
      if (!hasVideoPoster(video) && !hasDirectSource(video) && !(typeof video.readyState === 'number' && video.readyState >= 1)) continue;
      seenExtras.add(video);
      let dist = 1e6;
      if (typeof video.getBoundingClientRect === 'function') {
        const r = video.getBoundingClientRect();
        if (r.bottom > r.top && r.right > r.left) {
          dist = r.bottom < 0 ? -r.bottom : (r.top > vh ? r.top - vh : 0);
        }
      }
      extras.push({ video, dist });
    }
    extras.sort((a, b) => a.dist - b.dist);
    for (const { video } of extras) {
      if (seen.size >= 24) break;
      seen.add(video);
    }
    return [...seen].slice(0, 24);
  }

  function snapshotPlayers() {
    const out = [];
    for (const video of collectSnapshotVideos()) {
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
      const rawAttrTitle = (typeof video.getAttribute === 'function' && (video.getAttribute('aria-label') || video.getAttribute('title')))
        || (typeof video.title === 'string' ? video.title : '');
      const trimmedTitle = typeof rawAttrTitle === 'string' ? rawAttrTitle.trim() : '';
      const title = trimmedTitle && !GENERIC_VIDEO_LABELS.test(trimmedTitle) ? trimmedTitle.slice(0, 120) : '';
      const contextTitle = contextTitleFor(video);
      const posterTokens = posterTokensFor(video);
      const thumbData = captureVideoThumb(video);
      const duration = typeof video.duration === 'number' && Number.isFinite(video.duration) && video.duration > 0
        ? Math.round(video.duration * 100) / 100
        : null;
      const videoWidth = typeof video.videoWidth === 'number' && video.videoWidth > 0 ? video.videoWidth : null;
      const videoHeight = typeof video.videoHeight === 'number' && video.videoHeight > 0 ? video.videoHeight : null;
      out.push({
        playerId: playerIdFor(video),
        title,
        contextTitle,
        posterTokens,
        thumbData,
        duration,
        videoWidth,
        videoHeight,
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
    if (anchor && anchor.isConnected && !emptiedVideos.has(anchor)) return playerIdFor(anchor);
    const candidates = [];
    for (const video of knownVideos) {
      if (!video.isConnected || emptiedVideos.has(video)) continue;
      if (typeof video.checkVisibility === 'function'
        && !video.checkVisibility({ checkOpacity: true, checkVisibilityCSS: true })) continue;
      const rect = typeof video.getBoundingClientRect === 'function' ? video.getBoundingClientRect() : null;
      const area = rect ? Math.max(0, (rect.right - rect.left) * (rect.bottom - rect.top)) : 0;
      if (!(area > 0)) continue;
      candidates.push({
        playerId: playerIdFor(video),
        video,
        pos: { area },
        playing: !video.paused && !video.ended,
        decorative: isDecorativeVideo(video),
      });
    }
    const chosen = globalThis.sluiceMedia?.chooseAnchor?.(candidates, {
      panelOpen,
      lockedPlayerId,
      hoveredPlayerId,
      lastInteractedPlayerId,
      lastPlayedPlayerId: lastPlayed && lastPlayed.isConnected && !emptiedVideos.has(lastPlayed) ? playerIdFor(lastPlayed) : null,
    });
    if (chosen?.playerId) return chosen.playerId;
    if (lastInteractedPlayerId) return lastInteractedPlayerId;
    let largest = lastPlayed?.isConnected && !emptiedVideos.has(lastPlayed) ? lastPlayed : null;
    let most = -1;
    for (const video of players) {
      if (!video.isConnected || emptiedVideos.has(video)) continue;
      const r = typeof video.getBoundingClientRect === 'function' ? video.getBoundingClientRect() : null;
      if (!r) continue;
      const area = (r.right - r.left) * (r.bottom - r.top);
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
    const needButton = knownVideos.size > 0 && floating && !buttonHidden && !refused && entries.length > 0;
    if (frame || (!needButton && !highlightedPlayerId)) return;
    frame = requestAnimationFrame(() => {
      frame = 0;
      if (needButton || panelOpen) updateVisibility();
      else paintHighlight();
    });
  }

  function trackKnownVideo(media) {
    if (!media || !media.isConnected || emptiedVideos.has(media)) return false;
    if (knownVideos.has(media)) return false;
    knownVideos.add(media);
    playerIdFor(media);
    resizeObserver?.observe(media);
    schedulePlacement();
    return true;
  }

  function trackPlayer(media) {
    emptiedVideos.delete(media);
    trackKnownVideo(media);
    scheduleThumbRefresh(media);
    if (players.has(media)) return;
    players.add(media);
    if (!playerPlayTs.has(media)) playerPlayTs.set(media, Date.now());
    schedulePlacement();
  }

  function scheduleMetaReport() {
    if (metaReportTimer || typeof setTimeout !== 'function') return;
    metaReportTimer = setTimeout(() => {
      metaReportTimer = 0;
      reportPlayers().then(() => {
        if (panelOpen || (floating && !buttonHidden && !refused && entries.length)) refreshState();
      });
    }, 120);
  }

  function scheduleThumbRefresh(video) {
    if (typeof setTimeout !== 'function' || !video || thumbTimers.has(video)) return;
    const cached = playerThumbs.get(video);
    if (cached && (cached.tainted || (cached.data && !cached.atZero))) return;
    const timer = setTimeout(() => {
      thumbTimers.delete(video);
      if (!video.isConnected || emptiedVideos.has(video)) return;
      const before = playerThumbs.get(video)?.data || '';
      const after = captureVideoThumb(video);
      if (after && after !== before) {
        reportPlayers().then(() => {
          if (panelOpen || (floating && !buttonHidden && !refused && entries.length)) refreshState();
        });
      }
    }, 450);
    thumbTimers.set(video, timer);
  }

  function onMediaMetaChange({ target, type }) {
    if (!target?.matches?.('video') || !target.isConnected) return;
    if ((typeof target.readyState === 'number' && target.readyState >= 1) || target.currentSrc) {
      emptiedVideos.delete(target);
    }
    if (isEligibleKnownVideo(target)) trackKnownVideo(target);
    if (type === 'seeked') {
      const th = playerThumbs.get(target);
      if (th && (th.tainted || (th.data && !th.atZero))) return;
    }
    scheduleMetaReport();
  }

  function untrack(media) {
    const pid = playerIds.get(media);
    players.delete(media);
    knownVideos.delete(media);
    if (pid && hoveredPlayerId === pid) hoveredPlayerId = null;
    if (lastInteractedVideo === media) {
      lastInteractedVideo = null;
      lastInteractedPlayerId = null;
    }
    if (lastPlayed === media) lastPlayed = null;
    resizeObserver?.unobserve(media);
  }

  function onMediaStateChange({ target, type }) {
    if (!target.matches?.('video')) return;
    observeDom();
    if (type === 'emptied') {
      const pendingTimer = thumbTimers.get(target);
      if (pendingTimer && typeof clearTimeout === 'function') clearTimeout(pendingTimer);
      thumbTimers.delete(target);
      emptiedVideos.add(target);
      playerCachedTokens.delete(target);
      playerThumbs.delete(target);
      posterLoads.delete(target);
      playerPlayTs.delete(target);
      untrack(target);
      playerIds.delete(target);
      if (panelOpen && target === anchor) dismiss();
    } else if (!target.paused && !target.ended) {
      trackPlayer(target);
      if (type === 'playing' || type === 'play') scheduleThumbRefresh(target);
    } else {
      players.delete(target);
      trackKnownVideo(target);
      lastPlayed = target;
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
    const [width, height] = [document.documentElement.clientWidth, window.innerHeight];
    const { placement } = globalThis.sluiceMedia;
    const narrow = rect.right - rect.left < 240;
    // Out of sight, or too small in any case: nothing to look for.
    if (!placement(rect, width, height, [], ICON_ONLY)) return null;
    const box = playerBox(video);
    const controls = controlBoxes(box, video);
    const size = `${video.offsetWidth}x${video.offsetHeight}`;
    const before = lastSpot && lastSpot.video === video && lastSpot.size === size ? lastSpot : null;
    // Under a header the place is only good for this scroll position.
    let outside = false;
    for (const compact of narrow ? [true] : [false, true]) {
      const button = compact ? ICON_ONLY : { width: buttonWidth, height: 28 };
      const keep = before && before.compact === compact ? before : null;
      for (let tries = 0; tries < 6; tries += 1) {
        const pos = placement(rect, width, height, controls, button, keep);
        if (!pos) break;
        const { boxes, header } = coveredBy(pos, button, box, video);
        outside ||= header;
        if (!boxes.length) {
          const corner = { x: pos.x - Math.ceil(Math.max(0, rect.left) + 10), y: pos.y - Math.ceil(Math.max(0, rect.top) + 10) };
          return { ...pos, compact, spot: outside ? null : { video, size, compact, ...corner } };
        }
        controls.push(...boxes);
      }
    }
    return null;
  }

  // --- the player's own controls -----------------------------------------------

  const ICON_ONLY = { width: 28, height: 28 };
  const CONTROLS = ['button', 'a[href]', 'input', 'select', 'summary', '[onclick]', '[tabindex]:not([tabindex="-1"])',
    ...['button', 'link', 'slider', 'menuitem', 'switch', 'checkbox', 'tab'].map((role) => `[role="${role}"]`)].join();
  const MAX_CONTROLS = 200;
  const watchedControls = new WeakSet();
  let buttonWidth = 104;
  let lastSpot = null;

  /** The outermost elements around a video that are about as large as it, one per shadow root. */
  function playerBox(video) {
    const own = video?.getBoundingClientRect?.();
    if (!own) return [];
    const [width, height] = [own.right - own.left, own.bottom - own.top];
    const tops = new Map();
    let node = video;
    for (let level = 0; level < 12; level += 1) {
      node = node.assignedSlot || node.parentElement || node.getRootNode?.().host;
      if (!node || node === document.documentElement || node === document.body) break;
      const r = node.getBoundingClientRect?.();
      if (!r) break;
      // Wrappers without a height of their own are common; the next one tells.
      if (r.right - r.left > width * 1.25 || r.bottom - r.top > height * 1.25 + 80) break;
      tops.set(node.getRootNode?.() ?? document, node);
    }
    return [...tops.values()];
  }

  function controlBoxes(box, video) {
    const own = video.getBoundingClientRect();
    const large = (own.right - own.left) * (own.bottom - own.top) / 3;
    const found = [];
    for (const top of box) {
      for (const node of [...top.querySelectorAll(CONTROLS)].slice(0, MAX_CONTROLS)) {
        if (node === host) continue;
        const r = node.getBoundingClientRect();
        const area = (r.right - r.left) * (r.bottom - r.top);
        // Not laid out yet: it says so itself when it appears.
        if (!area && !watchedControls.has(node)) {
          watchedControls.add(node);
          resizeObserver.observe(node);
        }
        // Something that spans the picture catches clicks for play and pause; it is no control to keep clear of.
        if (area && area < large) found.push(r);
      }
    }
    return found;
  }

  /** What lies over a place: controls that only look like one, and headers that stay while the page scrolls. */
  function coveredBy({ x, y }, button, box, video) {
    const root = video.getRootNode?.();
    const roots = new Set([document, root].filter((r) => typeof r?.elementsFromPoint === 'function'));
    const own = video.getBoundingClientRect();
    const large = (own.right - own.left) * (own.bottom - own.top) / 3;
    const hits = new Set();
    let header = false;
    const across = Math.max(2, Math.ceil(button.width / 16));
    for (const from of roots) {
      for (let i = 0; i <= across; i += 1) {
        for (const down of [1, button.height / 2, button.height - 1]) {
          for (const node of from.elementsFromPoint(Math.min(x + button.width - 1, x + 1 + i * (button.width - 2) / across), y + down)) {
            if (node === host) continue;
            if (node === video || node.contains(video) || node.shadowRoot?.contains(video) || box.includes(node)) break;
            if (box.some((top) => top.contains(node))) {
              const r = node.getBoundingClientRect();
              if (getComputedStyle(node).cursor === 'pointer' && (r.right - r.left) * (r.bottom - r.top) < large) hits.add(node);
            } else {
              const fixed = fixedAround(node);
              if (fixed && !fixed.contains(video)) {
                hits.add(fixed);
                header = true;
              }
            }
          }
        }
      }
    }
    return { boxes: [...hits].map((node) => node.getBoundingClientRect()), header };
  }

  function fixedAround(node) {
    for (let at = node; at && at !== document.documentElement; at = at.parentElement) {
      if (/^(fixed|sticky)$/.test(getComputedStyle(at).position)) return at;
    }
    return null;
  }

  function dismiss(restoreFocus = false) {
    setHighlight('');
    if (!panelOpen) return;
    panelOpen = false;
    lockedPlayerId = null;
    render();
    updateVisibility();
    if (restoreFocus && ui?.pill && typeof ui.pill.focus === 'function') ui.pill.focus();
  }

  // --- shadow DOM UI ----------------------------------------------------------

  // Colours as in the popup and the desktop window (crates/window/src/theme.rs).
  const STYLE = `
    :host {
      all: initial;
      position: fixed;
      inset: auto;
      width: max-content;
      z-index: 2147483647;
      font: 12px/18px "Segoe UI Variable", "Segoe UI", "Microsoft YaHei UI", system-ui, sans-serif;
    }
    * { box-sizing: border-box; }
    .wrap {
      color-scheme: light dark;
      --popup: #FFFFFF;
      --button: #FFFFFF;
      --button-line: #C2CAC4;
      --button-hover: #DAE0DB;
      --button-active: #CED6D0;
      --hover: #E8ECE8;
      --line: #D4DAD4;
      --outline: #757F7A;
      --text: #161E1B;
      --muted: #58645F;
      --link: #0E5A4F;
      --accent: #0F6256;
      --accent-text: #FFFFFF;
      --success: #1D6942;
      --danger: #9E2E2B;
      color: var(--text);
    }
    @media (prefers-color-scheme: dark) {
      .wrap {
        --popup: #1F2522;
        --button: #28302C;
        --button-line: #404B46;
        --button-hover: #343D39;
        --button-active: #3F4945;
        --hover: #222926;
        --line: #2B332F;
        --outline: #7E8883;
        --text: #E7ECE9;
        --muted: #96A19C;
        --link: #63C7AD;
        --accent: #63C7AD;
        --accent-text: #0E1F1B;
        --success: #68C785;
        --danger: #E5807A;
      }
      .pill {
        box-shadow: 0 2px 10px rgb(0 0 0 / 42%), 0 0 0 0.5px rgb(255 255 255 / 16%);
      }
    }
    [hidden] { display: none !important; }
    button, select { font: inherit; cursor: pointer; }
    :focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }

    .pill {
      display: flex;
      align-items: center;
      justify-content: center;
      gap: 6px;
      min-width: 28px;
      height: 28px;
      padding: 0 10px 0 9px;
      border: 1px solid var(--button-line);
      border-radius: 999px;
      background: var(--button);
      color: var(--text);
      font-weight: 600;
      white-space: nowrap;
      box-shadow: 0 1px 2px rgb(0 0 0 / 20%), 0 4px 12px rgb(0 0 0 / 18%), 0 0 0 0.5px rgb(255 255 255 / 14%);
      transition: background-color 120ms ease, border-color 140ms ease, box-shadow 120ms ease, opacity 140ms ease, transform 100ms cubic-bezier(0.22, 1, 0.36, 1);
    }
    .pill[data-compact="true"] { width: 28px; padding: 0; }
    .pill[data-idle="true"]:not(:hover):not(:focus-visible) { opacity: 0.72; }
    .pill:hover, .pill[aria-expanded="true"] { background: var(--button-hover); }
    .pill:active { background: var(--button-active); transform: scale(0.97); }
    .pill[data-sent="true"] { border-color: color-mix(in srgb, var(--success) 45%, var(--button-line)); }
    @keyframes sluice-pill-bob {
      0% { transform: translateY(0); }
      45% { transform: translateY(2px); }
      75% { transform: translateY(-0.75px); }
      100% { transform: translateY(0); }
    }
    .pill:hover:not([data-sent="true"]) .dot {
      animation: sluice-pill-bob 210ms cubic-bezier(0.22, 1, 0.36, 1) 1;
    }
    /* An arrow above a line, drawn here: a page may forbid pictures from elsewhere. */
    .dot {
      position: relative;
      flex: none;
      width: 12px;
      height: 12px;
      color: var(--accent);
      transition: color 140ms ease, transform 160ms cubic-bezier(0.22, 1, 0.36, 1);
    }
    .dot::before, .dot::after {
      content: "";
      position: absolute;
      background: currentcolor;
      transition: opacity 120ms ease, transform 160ms cubic-bezier(0.22, 1, 0.36, 1);
    }
    .dot::before { inset: 0 0 3px; clip-path: polygon(42% 0, 58% 0, 58% 52%, 78% 32%, 90% 44%, 50% 88%, 10% 44%, 22% 32%, 42% 52%); }
    .dot::after { right: 0; bottom: 0; left: 0; height: 1.5px; border-radius: 1px; }
    .pill[data-sent="true"] .dot { color: var(--success); }
    .pill[data-sent="true"] .dot::before {
      inset: 0;
      clip-path: polygon(12% 54%, 24% 42%, 43% 61%, 78% 22%, 90% 34%, 43% 85%);
    }
    .pill[data-sent="true"] .dot::after { opacity: 0; transform: scaleX(0.4); }

    .panel {
      position: absolute;
      width: min(320px, calc(100vw - 16px));
      max-height: 380px;
      display: flex;
      flex-direction: column;
      border: 1px solid var(--line);
      border-radius: 12px;
      background: var(--popup);
      box-shadow: 0 10px 28px rgb(0 0 0 / 24%), 0 2px 6px rgb(0 0 0 / 12%);
      overflow: hidden;
      --panel-shift: -4px;
      opacity: 1;
      transform: scale(1) translateY(0);
      transform-origin: top left;
      transition: opacity 140ms cubic-bezier(0.22, 1, 0.36, 1), transform 140ms cubic-bezier(0.22, 1, 0.36, 1);
    }
    .panel[data-above="true"] { --panel-shift: 4px; }
    @starting-style {
      .panel {
        opacity: 0;
        transform: scale(0.97) translateY(var(--panel-shift, -4px));
      }
    }
    .head { flex: none; display: flex; align-items: center; justify-content: space-between; padding: 4px 4px 0 12px; }
    .head-title { font-size: 13px; font-weight: 600; }
    .close {
      position: relative;
      width: 28px;
      height: 28px;
      padding: 0;
      border: 0;
      border-radius: 6px;
      background: transparent;
      color: var(--muted);
    }
    .close:hover { background: var(--hover); color: var(--text); }
    .close:focus-visible { outline-offset: -2px; }
    .close::before, .close::after {
      content: "";
      position: absolute;
      top: 13px;
      left: 8px;
      width: 12px;
      height: 1.5px;
      background: currentcolor;
      transform: rotate(45deg);
    }
    .close::after { transform: rotate(-45deg); }

    .body { flex: 1 1 auto; min-height: 0; overflow-y: auto; overscroll-behavior: contain; padding-bottom: 4px; scrollbar-width: thin; scrollbar-color: var(--outline) transparent; }
    .group-heading { padding: 4px 12px; color: var(--muted); font-weight: 600; }
    .group-others > summary { cursor: pointer; }
    .group-others > summary:hover { background: var(--hover); }
    .group-others > summary:focus-visible { outline-offset: -2px; }
    .item { display: flex; align-items: center; gap: 12px; padding: 8px 12px; }
    .item:hover { background: var(--hover); }
    .item-protected .name { color: var(--muted); }
    .thumb {
      flex: none;
      width: 48px;
      height: 32px;
      border: 1px solid var(--line);
      border-radius: 6px;
      background: var(--hover);
      object-fit: cover;
    }
    .meta { min-width: 0; flex: 1; }
    .name {
      font-size: 13px;
      font-weight: 500;
      overflow-wrap: anywhere;
      display: -webkit-box;
      -webkit-line-clamp: 2;
      -webkit-box-orient: vertical;
      overflow: hidden;
    }
    .item-current .name { font-weight: 600; }
    .tags { display: flex; flex-wrap: wrap; align-items: center; margin-left: -12px; clip-path: inset(-8px -8px -8px 8px); color: var(--muted); font-variant-numeric: tabular-nums; }
    .tags > span::before { content: "·"; display: inline-block; width: 12px; text-align: center; }
    .tags:has(.quality)::after { content: ""; order: 1; flex-basis: 100%; }
    .group-note { color: var(--muted); }
    .quality {
      order: 2;
      min-width: 0;
      max-width: calc(100% - 12px);
      height: 28px;
      margin: 4px -4px 0 12px;
      padding: 0 4px;
      border: 1px solid var(--outline);
      border-radius: 6px;
      background: var(--button);
      color: var(--text);
    }
    .quality:hover { background: var(--button-hover); }

    .actions { flex: none; display: flex; flex-direction: column; gap: 4px; }
    .action {
      flex: none;
      min-height: 32px;
      padding: 0 12px;
      border: 1px solid var(--accent);
      border-radius: 6px;
      background: var(--accent);
      color: var(--accent-text);
      font-weight: 600;
      transition: background-color 100ms ease, transform 80ms ease;
    }
    .action:hover { background: color-mix(in srgb, var(--accent) 88%, var(--text)); }
    .action:active { background: color-mix(in srgb, var(--accent) 76%, var(--text)); transform: scale(0.97); }
    .action-quiet { border-color: var(--button-line); background: var(--button); color: var(--text); font-weight: 400; }
    .action-quiet:hover { background: var(--button-hover); }
    .action-quiet:active { background: var(--button-active); }
    .action:is([disabled], [aria-disabled="true"]) {
      border-color: var(--line);
      background: transparent;
      color: var(--muted);
      transform: none;
      cursor: default;
    }
    .empty { padding: 12px; color: var(--muted); }

    .foot {
      flex: none;
      display: flex;
      align-items: center;
      justify-content: space-between;
      gap: 12px;
      min-height: 36px;
      padding: 4px 12px;
      border-top: 1px solid var(--line);
    }
    .notice { flex: 1; min-width: 0; overflow-wrap: anywhere; }
    .notice:not(:empty)::before {
      content: "";
      display: inline-block;
      width: 8px;
      height: 8px;
      margin-right: 8px;
      border-radius: 50%;
      background: var(--danger);
    }
    .notice[data-tone="ok"]::before { background: var(--success); }
    .hide { flex: none; padding: 0; border: 0; border-radius: 2px; background: transparent; color: var(--link); }
    .hide:hover { text-decoration: underline; }
    .spot {
      position: fixed;
      pointer-events: none;
      border: 2px solid var(--accent);
      border-radius: 10px;
      box-shadow: 0 0 0 3px color-mix(in srgb, var(--accent) 22%, transparent);
      transition: opacity 120ms ease;
    }

    @media (prefers-reduced-motion: reduce) {
      *, *::before, *::after {
        animation: none !important;
        transition: none !important;
        scroll-behavior: auto !important;
      }
    }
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
    pill.appendChild(el('span', 'dot'));
    const label = el('span', '', msg('download'));
    pill.appendChild(label);
    pill.addEventListener('click', (event) => {
      panelOpen = !panelOpen;
      if (panelOpen) {
        lockedPlayerId = anchor ? playerIdFor(anchor) : null;
        ui.notice.textContent = '';
        reportPlayers().finally(() => { if (panelOpen) refreshState(); });
      } else {
        lockedPlayerId = null;
      }
      render();
      updateVisibility();
      // Opened with the keyboard: go on inside the panel.
      if (panelOpen && event?.detail === 0) (ui.body.querySelector?.('select, button:not([disabled])') ?? ui.close).focus?.();
    });
    pill.addEventListener('focus', () => { pillFocused = true; syncPillIdle(); });
    pill.addEventListener('blur', () => { pillFocused = false; syncPillIdle(); });
    host.addEventListener('pointerenter', () => setHostHovered(true));
    host.addEventListener('pointerleave', (event) => {
      setHostHovered(false);
      const related = event?.relatedTarget;
      if (!related || !findVideoForPointer({ target: related })) setHoveredPlayer(null);
    });
    wrap.appendChild(pill);

    const panel = el('div', 'panel');
    panel.hidden = true;
    panel.setAttribute('role', 'region');
    panel.setAttribute('aria-label', msg('panelLabel', 'Sluice'));

    const head = el('div', 'head');
    head.appendChild(el('div', 'head-title', msg('panelLabel', 'Sluice')));
    const close = el('button', 'close');
    close.type = 'button';
    close.title = msg('close', 'Close');
    close.setAttribute('aria-label', close.title);
    close.addEventListener('click', () => dismiss(true));
    head.appendChild(close);
    panel.appendChild(head);

    const body = el('div', 'body');
    panel.appendChild(body);

    const foot = el('div', 'foot');
    const notice = el('span', 'notice');
    notice.setAttribute('role', 'status');
    foot.appendChild(notice);
    const hide = el('button', 'hide', msg('panelHide'));
    hide.type = 'button';
    hide.addEventListener('click', () => {
      setHighlight('');
      panelOpen = false;
      lockedPlayerId = null;
      buttonHidden = true;
      // The service worker owns the per-site preference (chrome.storage.local).
      send({ type: 'setHidden', hidden: true });
      applyHidden();
      updateVisibility();
    });
    foot.appendChild(hide);
    panel.appendChild(foot);

    wrap.appendChild(panel);
    const spot = el('div', 'spot');
    spot.hidden = true;
    wrap.appendChild(spot);
    shadow.appendChild(wrap);

    ui = { wrap, pill, label, panel, body, notice, close, spot };
    host.style.visibility = 'hidden';
    (document.documentElement || document.body).appendChild(host);
    buttonWidth = Math.ceil(pill.offsetWidth || buttonWidth);
    host.style.visibility = '';
    render();
  }

  function applyHidden() {
    if (!ui) return;
    ui.wrap.hidden = buttonHidden && !panelOpen;
  }

  function findVideoByPlayerId(rawId) {
    if (typeof rawId !== 'string' || !rawId) return null;
    if (!embedded && /^f\d+:/.test(rawId)) return null;
    const localId = embedded ? rawId.replace(/^f\d+:/, '') : rawId;
    if (!localId) return null;
    for (const video of collectSnapshotVideos()) {
      if (video.isConnected && playerIdFor(video) === localId) return video;
    }
    return null;
  }

  function paintHighlight() {
    if (!ui?.spot) return;
    const video = highlightedPlayerId ? findVideoByPlayerId(highlightedPlayerId) : null;
    if (!video || typeof video.getBoundingClientRect !== 'function') {
      ui.spot.hidden = true;
      return;
    }
    const r = video.getBoundingClientRect();
    const w = r.right - r.left;
    const h = r.bottom - r.top;
    if (!(w > 16 && h > 16) || r.bottom <= 0 || r.right <= 0) {
      ui.spot.hidden = true;
      return;
    }
    ui.spot.hidden = false;
    Object.assign(ui.spot.style, {
      left: `${Math.round(r.left)}px`,
      top: `${Math.round(r.top)}px`,
      width: `${Math.round(w)}px`,
      height: `${Math.round(h)}px`,
    });
  }

  function setHighlight(playerId, allowAnchor = false) {
    const raw = typeof playerId === 'string' ? playerId : '';
    if (!raw || (!embedded && /^f\d+:/.test(raw))) {
      highlightedPlayerId = '';
      if (ui?.spot) ui.spot.hidden = true;
      return;
    }
    const localId = embedded ? raw.replace(/^f\d+:/, '') : raw;
    if (!localId || (!allowAnchor && anchor && playerIdFor(anchor) === localId)) {
      highlightedPlayerId = '';
      if (ui?.spot) ui.spot.hidden = true;
      return;
    }
    ensureUi();
    if (host && host.style.display === 'none') host.style.display = 'block';
    highlightedPlayerId = localId;
    paintHighlight();
  }

  let shown = '';
  let shownThumbs = '';
  function render() {
    if (!ui) return;
    const { panel, body } = ui;
    ui.pill.setAttribute('aria-expanded', String(panelOpen));
    panel.hidden = !panelOpen;
    if (!panelOpen) { shown = ''; shownThumbs = ''; return; }
    const media = globalThis.sluiceMedia;
    const state = currentGroups && (Array.isArray(currentGroups.current) || Array.isArray(currentGroups.others))
      ? currentGroups : { docGen: currentDocGen, current: [], others: entries };
    const now = JSON.stringify([media.stripThumbs(state), media.sendsChanged()]);
    const nowFull = JSON.stringify([state, media.sendsChanged()]);
    if (now === shown) {
      if (nowFull !== shownThumbs) {
        shownThumbs = nowFull;
        media.patchThumbs(body, state);
      }
      return;
    }
    media.redraw(body, shadow, () => {
      shown = now;
      shownThumbs = nowFull;
      media.renderGroupedList(body, state, {
        msg,
        onDownload: download,
        onHover: (group) => setHighlight(group?.playerId || '', false),
      });
    });
  }

  function say(text, ok = false) {
    ui.notice.textContent = text;
    ui.notice.setAttribute('data-tone', ok ? 'ok' : 'danger');
  }

  function flashPillSent() {
    if (!ui?.pill) return;
    if (sentTimer !== null) {
      clearTimeout(sentTimer);
      sentTimer = null;
    }
    ui.pill.setAttribute('data-sent', 'true');
    sentTimer = setTimeout(() => {
      sentTimer = null;
      if (!ui?.pill) return;
      if (typeof ui.pill.removeAttribute === 'function') ui.pill.removeAttribute('data-sent');
      else ui.pill.setAttribute('data-sent', 'false');
    }, SENT_CONFIRM_MS);
  }

  function download(group, choice, _action, sound, finish) {
    say('');
    if (lockedPlayerId && (!anchor || !anchor.isConnected || playerIdFor(anchor) !== lockedPlayerId)) {
      finish(false);
      dismiss();
      return;
    }
    const rawPid = String(group.playerId || lockedPlayerId || '');
    send({
      type: 'downloadEntry',
      id: group.entryId || group.groupId || group.id,
      choice,
      docGen: group.docGen || currentDocGen,
      playerId: embedded ? rawPid.replace(/^f\d+:/, '') : rawPid,
      ...(sound ? { sound } : {}),
    }).then((result) => {
      const ok = result?.ok === true;
      finish(ok);
      if (ok) flashPillSent();
      // The row says that it worked; only a problem needs words of its own.
      say(ok && result.outcome !== 'reused' ? '' : result?.message || msg('sendFail'), ok);
      render();
      refreshState();
    });
  }

  function syncPillIdle() {
    if (!ui?.pill) return;
    const idle = !panelOpen
      && !!anchor
      && (anchor.paused === true || anchor.ended === true)
      && hoveredPlayerId !== playerIdFor(anchor)
      && !hostHovered
      && !pillFocused;
    if (idle) ui.pill.setAttribute('data-idle', 'true');
    else if (typeof ui.pill.removeAttribute === 'function') ui.pill.removeAttribute('data-idle');
    else ui.pill.setAttribute('data-idle', 'false');
  }

  function isEventOnHost(event) {
    if (!host || !event) return false;
    if (event.target === host) return true;
    if (typeof event.composedPath === 'function' && event.composedPath().includes(host)) return true;
    if (host.contains?.(event.target)) return true;
    return false;
  }

  function findVideoForPointer(event) {
    if (!event || !knownVideos.size) return null;
    const path = typeof event.composedPath === 'function' ? event.composedPath() : [];
    for (const node of path) {
      if (knownVideos.has(node)) return node;
    }
    if (event.target && knownVideos.has(event.target)) return event.target;
    const cx = typeof event.clientX === 'number' && Number.isFinite(event.clientX) ? event.clientX : null;
    const cy = typeof event.clientY === 'number' && Number.isFinite(event.clientY) ? event.clientY : null;
    let hit = null;
    let hitArea = Infinity;
    for (const video of knownVideos) {
      if (!video.isConnected || emptiedVideos.has(video)) continue;
      const box = typeof video.getBoundingClientRect === 'function' ? playerBox(video) : [];
      if (event.target && box.some((b) => b === event.target || b?.contains?.(event.target))) {
        return video;
      }
      if (path.length && box.some((b) => path.includes(b))) {
        return video;
      }
      if (cx !== null && cy !== null && typeof video.getBoundingClientRect === 'function') {
        const r = video.getBoundingClientRect();
        const w = r.right - r.left;
        const h = r.bottom - r.top;
        if (w > 0 && h > 0 && cx >= r.left && cx <= r.right && cy >= r.top && cy <= r.bottom) {
          const area = w * h;
          if (area < hitArea) {
            hit = video;
            hitArea = area;
          }
        }
      }
    }
    return hit;
  }

  function setHostHovered(next) {
    const value = next === true;
    if (hostHovered === value) return;
    hostHovered = value;
    syncPillIdle();
  }

  function setHoveredPlayer(nextId) {
    const value = nextId || null;
    if (hoveredPlayerId === value) return;
    hoveredPlayerId = value;
    if (!panelOpen) {
      updateVisibility();
      scheduleMetaReport();
    } else {
      syncPillIdle();
    }
  }

  function onPointerHover(event) {
    if (isEventOnHost(event)) {
      setHostHovered(true);
      return;
    }
    if (hostHovered) setHostHovered(false);
    const video = findVideoForPointer(event);
    setHoveredPlayer(video ? playerIdFor(video) : null);
    if (event.type === 'pointerover') schedulePlacement();
  }

  function onPointerLeave(event) {
    if (isEventOnHost(event)) {
      const related = event.relatedTarget;
      const video = related ? findVideoForPointer({ target: related }) : null;
      setHostHovered(false);
      if (!video && related !== host) setHoveredPlayer(null);
      return;
    }
    if (!event.relatedTarget && (event.target === document || event.target === document.documentElement || event.target === window)) {
      setHostHovered(false);
      setHoveredPlayer(null);
    }
  }

  function updateVisibility() {
    const prevAnchor = anchor;
    for (const video of [...knownVideos]) {
      if (!video.isConnected || emptiedVideos.has(video)) {
        untrack(video);
        continue;
      }
      if ((video.paused || video.ended) && players.has(video)) players.delete(video);
    }
    for (const video of [...players]) {
      if (!video.isConnected || emptiedVideos.has(video)) {
        untrack(video);
        continue;
      }
      if (video.paused || video.ended) players.delete(video);
    }
    const candidates = [];
    const enabled = !refused && globalThis.sluiceMedia.visible(floating && !refused, buttonHidden, knownVideos.size > 0, panelOpen, entries);
    for (const video of knownVideos) {
      if (!enabled || (panelOpen && video !== anchor)) continue;
      const pos = playerPlacement(video);
      if (pos) {
        candidates.push({
          playerId: playerIdFor(video),
          video,
          pos,
          playing: !video.paused && !video.ended,
          decorative: isDecorativeVideo(video),
        });
      }
    }
    const best = globalThis.sluiceMedia.chooseAnchor(candidates, {
      panelOpen,
      lockedPlayerId,
      hoveredPlayerId,
      lastInteractedPlayerId,
      lastPlayedPlayerId: lastPlayed && lastPlayed.isConnected && !emptiedVideos.has(lastPlayed) ? playerIdFor(lastPlayed) : null,
    });
    if (!best) {
      const wasPanelOpen = panelOpen;
      if (panelOpen && anchor && !anchor.isConnected) untrack(anchor);
      anchor = null;
      lockedPlayerId = null;
      panelOpen = false;
      if (wasPanelOpen || refused) setHighlight('');
      if (prevAnchor !== null && !refused) scheduleMetaReport();
      if (ui) {
        syncPillIdle();
        ui.panel.hidden = true;
        ui.pill.setAttribute('aria-expanded', 'false');
        if (!highlightedPlayerId || refused) host.style.display = 'none';
        else {
          ui.pill.hidden = true;
          paintHighlight();
        }
      }
      return;
    }
    anchor = best.video;
    if (anchor !== prevAnchor && !refused) scheduleMetaReport();
    if (!ui) {
      // How wide the button is, is known once it is there; only then is its place final.
      ensureUi();
      return updateVisibility();
    }
    ui.pill.hidden = false;
    syncPillIdle();
    paintHighlight();
    const { x, y, menuX, above, height, compact, spot } = best.pos;
    lastSpot = spot;
    ensureUi();
    applyHidden();
    ui.label.hidden = compact;
    ui.pill.setAttribute('data-compact', String(Boolean(compact)));
    const pillW = compact ? ICON_ONLY.width : buttonWidth;
    const viewportW = document.documentElement?.clientWidth || 336;
    const panelW = Math.min(320, Math.max(160, viewportW - 16));
    const originX = (x - menuX) + pillW / 2 > panelW / 2 ? 'right' : 'left';
    const originY = above ? 'bottom' : 'top';
    ui.panel.setAttribute('data-above', String(Boolean(above)));
    Object.assign(host.style, { display: 'block', left: x + 'px', top: y + 'px' });
    Object.assign(ui.panel.style, {
      left: (menuX - x) + 'px',
      top: above ? 'auto' : 'calc(100% + 6px)',
      bottom: above ? 'calc(100% + 6px)' : 'auto',
      maxHeight: height + 'px',
      transformOrigin: `${originY} ${originX}`,
    });
  }

  let stateRevision = 0;
  async function refreshState() {
    if (embedded && !knownVideos.size && !panelOpen) return;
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
    if (message.type === 'highlightPlayer') {
      setHighlight(message.playerId || '', true);
      if (!message.playerId && !anchor && host) host.style.display = 'none';
      return;
    }
    if (message.type === 'entriesChanged' || message.type === 'refresh') {
      if (embedded) searchRoots();
      refreshState();
    }
  }

  if (chrome.runtime && chrome.runtime.onMessage) {
    chrome.runtime.onMessage.addListener(onRuntimeMessage);
  }

  async function start() {
    floating = (await chrome.storage.local.get('floating')).floating !== false;
    resizeObserver = new ResizeObserver(schedulePlacement);
    resizeObserver.observe(document.documentElement);
    if (!embedded || document.querySelector('video, audio')) observeDom();
    if (embedded) window.addEventListener('pagehide', () => {
      if (knownVideos.size || players.size) {
        players.clear();
        knownVideos.clear();
        hoveredPlayerId = null;
        reportPlayers();
      }
    });
    window.addEventListener('pageshow', (event) => { if (event.persisted) refreshState().then(() => reportPlayers()); });
    window.addEventListener('scroll', schedulePlacement, { capture: true, passive: true });
    window.addEventListener('resize', schedulePlacement, { passive: true });
    // Controls that slide in, or appear under the pointer.
    document.addEventListener('transitionend', schedulePlacement, { capture: true, passive: true });
    document.addEventListener('pointerover', onPointerHover, { capture: true, passive: true });
    document.addEventListener('pointermove', onPointerHover, { capture: true, passive: true });
    document.addEventListener('pointerleave', onPointerLeave, { capture: true, passive: true });
    document.addEventListener('fullscreenchange', schedulePlacement);
    document.addEventListener('pointerdown', (event) => {
      const path = typeof event.composedPath === 'function' ? event.composedPath() : [];
      if (panelOpen && !path.includes(host)) {
        dismiss();
        return;
      }
      if (event.isTrusted === false) return;
      const video = findVideoForPointer(event);
      if (video && video.isConnected && knownVideos.has(video)) {
        lastInteractedVideo = video;
        lastInteractedPlayerId = playerIdFor(video);
        updateVisibility();
        reportPlayers().finally(() => refreshState());
      }
    }, true);
    document.addEventListener('keydown', (event) => {
      if (panelOpen && event.key === 'Escape') dismiss(true);
    }, true);
    for (const event of MEDIA_EVENTS) {
      document.addEventListener(event, onMediaStateChange, true);
    }
    for (const event of META_EVENTS) {
      document.addEventListener(event, onMediaMetaChange, true);
    }
    await refreshState();
    if (!refused && (knownVideos.size || collectSnapshotVideos().length)) reportPlayers();
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', start, { once: true });
  } else {
    start();
  }
})();

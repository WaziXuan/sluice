import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';
import { qualityChoices } from '../lib/m3u8.js';

function load(file, context) {
  runInNewContext(readFileSync(new URL('../' + file, import.meta.url), 'utf8'), context);
}
function element(tag) {
  return {
    tag, isConnected: true, children: [], listeners: {}, style: {},
    appendChild(child) { this.children.push(child); },
    setAttribute(name, value) { this[name] = value; },
    addEventListener(event, fn) { this.listeners[event] = fn; },
  };
}
const document = { createElement: element };
const context = { document };
load('content/media.js', context);
const { visible, picker } = context.sluiceMedia;

test('floating video action requires opt-in, playback and a downloadable video', () => {
  const list = [{ kind: 'hls' }];
  assert.equal(visible(true, false, true, false, list), true);
  assert.equal(visible(false, false, true, true, list), false);
  assert.equal(visible(true, true, true, true, list), false);
  assert.equal(visible(true, false, false, false, list), false);
  assert.equal(visible(true, false, false, true, list), true);
  for (const entries of [[], [{ kind: 'audio' }], [{ kind: 'video', protected: true }]]) {
    assert.equal(visible(true, false, true, true, entries), false);
  }
});

test('both panels retain quality across redraws, with no picker for protected or plain media', () => {
  const entry = { name: 'master', id: 'first', choices: [{ id: 'low', label: '720p' }] };
  const msg = key => key;
  const select = picker(entry, msg);
  assert.deepEqual(select.children.map(c => c.textContent), ['qualityAuto', '720p']);
  select.value = 'low';
  select.listeners.change();
  assert.equal(picker(entry, msg).children[1].selected, true);
  assert.equal(picker({ ...entry, id: 'second' }, msg).children[1].selected, false);
  assert.equal(picker({ ...entry, protected: true }, msg), null);
  assert.equal(picker({ choices: [] }, msg), null);
});

test('preserve master for external audio and reject untrusted or unresolved variants', () => {
  const base = 'https://cdn.test/master.m3u8';
  const track = '#EXT-X-STREAM-INF:BANDWIDTH=400000,RESOLUTION=640x360\n';
  const master = '#EXTM3U\n' + track + '360.m3u8';
  assert.deepEqual(qualityChoices(master + '\n#EXT-X-MEDIA:URI="audio.m3u8",TYPE=AUDIO', base), []);
  for (const path of ['//other.test/t', 'data:text/plain,x', 'https://a@cdn.test/t', '{$video}', 'master.m3u8']) {
    assert.deepEqual(qualityChoices(track + path, base), []);
  }
  assert.deepEqual(qualityChoices(master + '\n' + track.replace('400000', '900000') + 'hd.m3u8', base),
    [{ label: '360p', url: 'https://cdn.test/hd.m3u8' }]);
});

test('welcome choice defaults off, persists independently and synchronizes with toolbar changes', async () => {
  const nodes = new Map();
  const getElementById = id => {
    if (!nodes.has(id)) nodes.set(id, element(id));
    return nodes.get(id);
  };
  let changed, saved;
  globalThis.document = { documentElement: {}, getElementById, querySelectorAll: () => [] };
  globalThis.chrome = {
    runtime: { sendMessage: async () => ({ allowed: false }) },
    storage: {
      local: { get: async () => ({}), set: async data => { saved = data; } },
      onChanged: { addListener(fn) { changed = fn; } },
    },
    i18n: { getMessage: k => k, getUILanguage: () => 'en' },
  };
  await import('../welcome/welcome.js');
  assert.equal(nodes.get('floatingNo').checked, true);
  nodes.get('floatingYes').checked = true;
  await nodes.get('floatingYes').listeners.change();
  assert.deepEqual(saved, { floating: true });
  changed({ floating: { newValue: false } }, 'local');
  assert.equal(nodes.get('floatingYes').checked, false);
});

test('button tracks the visible top-left of the player and menu stays inside the viewport', () => {
  const { placement } = context.sluiceMedia;
  const rect = { left: 124, top: 80, right: 924, bottom: 530 };
  const start = placement(rect, 1100, 700);
  assert.equal(start.x, 134);
  assert.equal(start.y, 90);
  assert.equal(placement({ ...rect, top: 40, bottom: 490 }, 1100, 700).y, 50);
  assert.equal(placement({ ...rect, top: -80 }, 1100, 700).y, 10);
  assert.equal(placement({ ...rect, bottom: 0 }, 1100, 700), null);
  assert.equal(placement({ ...rect, left: 1050, right: 1200 }, 1100, 700), null);
  const edge = placement({ left: 900, top: 510, right: 1100, bottom: 700 }, 1100, 700);
  assert.equal(edge.above, true);
  assert.ok(edge.menuX + 320 <= 1092);
  assert.ok(edge.y - edge.height >= 8);
});

test('the page tells which video plays without the button, keeps it while paused, and reports again when told it is stale', async () => {
  const video = (width) => ({
    ...element('video'), isConnected: true, paused: false, matches: () => true, checkVisibility: () => true,
    currentSrc: `https://cdn.test/${width}.mp4`, querySelectorAll: () => [],
    getBoundingClientRect: () => ({ left: 0, top: 0, right: width, bottom: 300 }),
  });
  const [small, large] = [video(200), video(600)];
  const doc = { ...element('document'), documentElement: element('html'), readyState: 'complete', querySelectorAll: () => [small, large] };
  let gen = '1';
  const reports = [];
  const env = {
    window: { ...element('window'), innerHeight: 700 }, document: doc,
    requestAnimationFrame: () => 1,
    ResizeObserver: class { observe() {} unobserve() {} },
    MutationObserver: class { observe() {} },
    chrome: {
      storage: { local: { get: async () => ({}) }, onChanged: { addListener() {} } },
      runtime: { sendMessage: async (message) => {
        if (message.type !== 'reportPlayers') return { entries: [], docGen: '1' };
        reports.push(message);
        return message.docGen === gen ? { ok: true, docGen: gen } : { ok: false, stale: true, docGen: gen };
      } },
    },
  };
  load('content/media.js', env);
  load('content/content.js', env);
  const settled = () => new Promise((resolve) => { setTimeout(resolve, 5); });
  const active = () => {
    const { players, activePlayerId } = reports.at(-1);
    return players.find((p) => p.playerId === activePlayerId)?.srcHint;
  };
  await settled();
  assert.equal(active(), large.currentSrc);
  large.paused = true;
  doc.listeners.pause({ target: large, type: 'pause' });
  await settled();
  assert.equal(active(), small.currentSrc);
  small.paused = true;
  gen = '2';
  doc.listeners.pause({ target: small, type: 'pause' });
  await settled();
  assert.equal(reports.at(-1).docGen, '2');
  assert.deepEqual([active(), reports.at(-1).players[0].playing], [small.currentSrc, false]);
  doc.listeners.emptied({ target: small, type: 'emptied' });
  await settled();
  assert.equal(reports.at(-1).players.length, 1);
  assert.equal(reports.at(-1).players[0].srcHint, large.currentSrc);
  doc.listeners.emptied({ target: large, type: 'emptied' });
  await settled();
  assert.equal(reports.at(-1).players.length, 0);
});

test('content script follows the largest visible playing video, pins an open menu and respects the switch', async () => {
  const root = element('html');
  root.clientWidth = 1100;
  const win = { ...element('window'), innerHeight: 700 };
  let shadow, frame, changed;
  const video = (left, width) => ({
    ...element('video'), isConnected: true, paused: false, left, width,
    matches: () => true, checkVisibility: () => true,
    getBoundingClientRect() {
      return { left: this.left, top: 100, right: this.left + this.width, bottom: 460 };
    },
  });
  const main = video(140, 640);
  const second = video(820, 260);
  const doc = {
    ...element('document'), documentElement: root, readyState: 'complete',
    querySelectorAll: () => [main, second],
    createElement(tag) {
      const node = element(tag);
      node.attachShadow = () => { shadow = element('shadow'); return shadow; };
      return node;
    },
  };
  const env = {
    window: win, document: doc,
    requestAnimationFrame(fn) { frame = fn; return 1; },
    setTimeout: () => 1,
    ResizeObserver: class { observe() {} unobserve() {} },
    MutationObserver: class { observe() {} },
    chrome: {
      storage: { local: { get: async () => ({ floating: true }) }, onChanged: { addListener(fn) { changed = fn; } } },
      runtime: { sendMessage: async () => ({ allowed: true, entries: [{ kind: 'video', name: 'v' }] }) },
    },
  };
  load('content/media.js', env);
  load('content/content.js', env);
  await new Promise(resolve => setImmediate(resolve));
  const host = root.children[0];
  const [button, panel] = shadow.children[1].children;
  assert.equal(host.style.left, '150px');
  main.left = -800;
  win.listeners.scroll();
  frame();
  assert.equal(host.style.left, '830px');
  button.listeners.click();
  second.paused = true;
  doc.listeners.pause({ target: second });
  assert.equal(panel.hidden, false);
  main.left = 120;
  win.listeners.resize();
  frame();
  assert.equal(host.style.left, '830px');
  doc.listeners.keydown({ key: 'Escape' });
  assert.equal(panel.hidden, true);
  assert.equal(host.style.left, '130px');
  changed({ floating: { newValue: false } }, 'local');
  assert.equal(host.style.display, 'none');
  changed({ floating: { newValue: true } }, 'local');
  assert.equal(host.style.display, 'block');
  main.isConnected = false;
  win.listeners.scroll();
  frame();
  assert.equal(host.style.display, 'block');
  assert.equal(host.style.left, '830px');
  assert.equal(button['data-idle'], 'true');
  second.isConnected = false;
  win.listeners.scroll();
  frame();
  assert.equal(host.style.display, 'none');
});

test('floating defaults ON, respects explicit false, and stays hidden/silent when consent is refused', async () => {
  const makeVideo = (src) => ({
    ...element('video'), isConnected: true, paused: true, readyState: 0,
    currentSrc: '', src, poster: '', loop: false, muted: false, controls: true,
    matches: (s) => s === 'video' || s === 'video, audio',
    checkVisibility: () => true,
    querySelector: () => null,
    querySelectorAll: () => [],
    getBoundingClientRect: () => ({ left: 100, top: 80, right: 740, bottom: 440 }),
  });

  // Case 1: storage empty -> floating defaults ON, unstarted <video src> appears with data-idle="true"
  const root1 = element('html');
  root1.clientWidth = 1100;
  let shadow1;
  let changed1;
  const v1 = makeVideo('https://cdn.test/preload-none.mp4');
  const doc1 = {
    ...element('document'), documentElement: root1, readyState: 'complete',
    querySelectorAll: () => [v1],
    createElement(tag) {
      const node = element(tag);
      node.attachShadow = () => { shadow1 = element('shadow'); return shadow1; };
      return node;
    },
  };
  const reports1 = [];
  const env1 = {
    window: { ...element('window'), innerHeight: 700 }, document: doc1,
    requestAnimationFrame: (fn) => { fn(); return 1; },
    setTimeout: () => 1,
    ResizeObserver: class { observe() {} unobserve() {} },
    MutationObserver: class { observe() {} },
    chrome: {
      storage: { local: { get: async () => ({}) }, onChanged: { addListener(fn) { changed1 = fn; } } },
      runtime: { sendMessage: async (m) => {
        if (m.type === 'reportPlayers') reports1.push(m);
        return { entries: [{ kind: 'video', name: 'preload-none.mp4' }], docGen: '1' };
      } },
    },
  };
  load('content/media.js', env1);
  load('content/content.js', env1);
  await new Promise((r) => setImmediate(r));
  const host1 = root1.children[0];
  const [pill1] = shadow1.children[1].children;
  assert.equal(host1.style.display, 'block');
  assert.equal(pill1['data-idle'], 'true');
  assert.equal(reports1.at(-1)?.players?.[0]?.srcHint, 'https://cdn.test/preload-none.mp4');
  changed1({ floating: { newValue: false } }, 'local');
  assert.equal(host1.style.display, 'none');
  changed1({ floating: { newValue: undefined } }, 'local');
  assert.equal(host1.style.display, 'block');

  // Case 2: explicit floating: false persisted -> stays hidden even with eligible video
  const root2 = element('html');
  root2.clientWidth = 1100;
  const v2 = makeVideo('https://cdn.test/off.mp4');
  const doc2 = {
    ...element('document'), documentElement: root2, readyState: 'complete',
    querySelectorAll: () => [v2],
    createElement(tag) {
      const node = element(tag);
      node.attachShadow = () => element('shadow');
      return node;
    },
  };
  const env2 = {
    window: { ...element('window'), innerHeight: 700 }, document: doc2,
    requestAnimationFrame: (fn) => { fn(); return 1; },
    setTimeout: () => 1,
    ResizeObserver: class { observe() {} unobserve() {} },
    MutationObserver: class { observe() {} },
    chrome: {
      storage: { local: { get: async () => ({ floating: false }) }, onChanged: { addListener() {} } },
      runtime: { sendMessage: async () => ({ entries: [{ kind: 'video', name: 'off.mp4' }], docGen: '1' }) },
    },
  };
  load('content/media.js', env2);
  load('content/content.js', env2);
  await new Promise((r) => setImmediate(r));
  assert.equal(root2.children.length, 0);

  // Case 3: needsConsent: true -> never shows pill or sends reportPlayers
  const root3 = element('html');
  root3.clientWidth = 1100;
  const v3 = makeVideo('https://cdn.test/no-consent.mp4');
  v3.paused = false;
  const doc3 = {
    ...element('document'), documentElement: root3, readyState: 'complete',
    querySelectorAll: () => [v3],
    createElement(tag) {
      const node = element(tag);
      node.attachShadow = () => element('shadow');
      return node;
    },
  };
  const reports3 = [];
  const env3 = {
    window: { ...element('window'), innerHeight: 700 }, document: doc3,
    requestAnimationFrame: (fn) => { fn(); return 1; },
    setTimeout: () => 1,
    ResizeObserver: class { observe() {} unobserve() {} },
    MutationObserver: class { observe() {} },
    chrome: {
      storage: { local: { get: async () => ({}) }, onChanged: { addListener() {} } },
      runtime: { sendMessage: async (m) => {
        if (m.type === 'reportPlayers') reports3.push(m);
        return { needsConsent: true, entries: [{ kind: 'video', name: 'no-consent.mp4' }], docGen: '1' };
      } },
    },
  };
  load('content/media.js', env3);
  load('content/content.js', env3);
  await new Promise((r) => setImmediate(r));
  assert.equal(root3.children.length, 0);
  assert.equal(reports3.length, 0);
});

test('hover switches anchor, preserves hover on host pill, and clears idle dimming when hovered or focused', async () => {
  const root = element('html');
  root.clientWidth = 1200;
  let shadow;
  const makeVideo = (left, width, src, extras = {}) => ({
    ...element('video'), isConnected: true, paused: true, ended: false,
    currentSrc: src, src, poster: '', readyState: 0, loop: false, muted: false, controls: true,
    left, width, ...extras,
    matches: (s) => s === 'video' || s === 'video, audio',
    checkVisibility: () => true,
    querySelector: () => null,
    querySelectorAll: () => [],
    getBoundingClientRect() {
      return { left: this.left, top: 80, right: this.left + this.width, bottom: 440 };
    },
  });
  const big = makeVideo(40, 640, 'https://cdn.test/big.mp4');
  const small = makeVideo(720, 320, 'https://cdn.test/small.mp4');
  const doc = {
    ...element('document'), documentElement: root, readyState: 'complete',
    querySelectorAll: () => [big, small],
    createElement(tag) {
      const node = element(tag);
      node.removeAttribute = function (name) { delete this[name]; };
      node.attachShadow = () => { shadow = element('shadow'); return shadow; };
      return node;
    },
  };
  const env = {
    window: { ...element('window'), innerHeight: 800 }, document: doc,
    requestAnimationFrame: (fn) => { fn(); return 1; },
    setTimeout: () => 1,
    ResizeObserver: class { observe() {} unobserve() {} },
    MutationObserver: class { observe() {} },
    chrome: {
      storage: { local: { get: async () => ({}) }, onChanged: { addListener() {} } },
      runtime: { sendMessage: async () => ({ entries: [{ kind: 'video', name: 'big.mp4' }], docGen: '1' }) },
    },
  };
  load('content/media.js', env);
  load('content/content.js', env);
  await new Promise((r) => setImmediate(r));
  const host = root.children[0];
  const [pill] = shadow.children[1].children;

  // Unhovered paused anchor sits on big with data-idle="true"
  assert.equal(host.style.left, '50px');
  assert.equal(pill['data-idle'], 'true');

  // Hovering small moves pill to small and removes data-idle
  doc.listeners.pointerover({ target: small, type: 'pointerover', composedPath: () => [small] });
  assert.equal(host.style.left, '730px');
  assert.equal(pill['data-idle'], undefined);

  // Moving pointer onto #sluice-page-button-host preserves hoveredPlayerId (stays on small, not dimmed)
  doc.listeners.pointermove({ target: host, type: 'pointermove', composedPath: () => [host] });
  assert.equal(host.style.left, '730px');
  assert.equal(pill['data-idle'], undefined);

  // Leaving host into empty space clears hover, reverts anchor to big, and restores data-idle
  host.listeners.pointerleave({ target: host, relatedTarget: doc });
  assert.equal(host.style.left, '50px');
  assert.equal(pill['data-idle'], 'true');

  // Focus removes data-idle; blur restores it
  pill.listeners.focus();
  assert.equal(pill['data-idle'], undefined);
  pill.listeners.blur();
  assert.equal(pill['data-idle'], 'true');

  // Playing clears data-idle immediately
  big.paused = false;
  doc.listeners.playing({ target: big, type: 'playing' });
  assert.equal(pill['data-idle'], undefined);
});

test('poster fallback draws via anonymous Image, upgrades to live frame, and avoids tainting canvas', async () => {
  const posterData = 'data:image/webp;base64,UklGRiIAAABXRUJQVlA4IBYAAAAwAQCdASoBAAEAAUAmJaQAA3AA/vuUAAA=';
  const liveData = 'data:image/webp;base64,UklGRiQAAABXRUJQVlA4IBgAAAAwAQCdASoBAAEAAUAmJaQAA3AA/v3/AAA=';
  const root = element('html');
  root.clientWidth = 1000;
  let drawCalls = 0;
  let lastSource = null;
  let throwOnCanvas = false;
  const createdImages = [];
  const timers = [];
  const makeCanvas = () => ({
    width: 0, height: 0,
    getContext: () => ({
      clearRect() {},
      drawImage(src) { drawCalls += 1; lastSource = src; },
    }),
    toDataURL() {
      if (throwOnCanvas) throw new Error('SecurityError');
      return lastSource && lastSource.tag === 'video' ? liveData : posterData;
    },
  });
  class FakeImage {
    constructor() { this.crossOrigin = ''; this.naturalWidth = 640; this.naturalHeight = 360; createdImages.push(this); }
    set src(v) { this._src = v; }
    get src() { return this._src; }
  }
  const video = {
    ...element('video'), isConnected: true, paused: true, ended: false,
    readyState: 0, videoWidth: 0, videoHeight: 0, currentTime: 0,
    currentSrc: 'https://cdn.test/clip.mp4', src: 'https://cdn.test/clip.mp4',
    poster: 'https://img.other.test/poster.jpg',
    matches: (s) => s === 'video' || s === 'video, audio',
    checkVisibility: () => true,
    querySelector: () => null,
    querySelectorAll: () => [],
    getBoundingClientRect: () => ({ left: 20, top: 20, right: 660, bottom: 380 }),
  };
  const badPosterVideo = {
    ...element('video'), isConnected: true, paused: true, ended: false,
    readyState: 0, videoWidth: 0, videoHeight: 0, currentTime: 0,
    currentSrc: 'https://cdn.test/nocors.mp4', src: 'https://cdn.test/nocors.mp4',
    poster: 'https://nocors.test/poster.jpg',
    matches: (s) => s === 'video' || s === 'video, audio',
    checkVisibility: () => true,
    querySelector: () => null,
    querySelectorAll: () => [],
    getBoundingClientRect: () => ({ left: 20, top: 420, right: 660, bottom: 780 }),
  };
  const reports = [];
  const doc = {
    ...element('document'), documentElement: root, readyState: 'complete', baseURI: 'https://site.test/watch',
    querySelectorAll: () => [video, badPosterVideo],
    createElement(tag) {
      if (tag === 'canvas') return makeCanvas();
      const node = element(tag);
      node.attachShadow = () => element('shadow');
      return node;
    },
  };
  const env = {
    window: { ...element('window'), innerHeight: 900, location: { href: 'https://site.test/watch', origin: 'https://site.test' } },
    document: doc, URL, Image: FakeImage,
    requestAnimationFrame: (fn) => { fn(); return 1; },
    setTimeout: (fn) => { timers.push(fn); return timers.length; },
    clearTimeout: () => {},
    ResizeObserver: class { observe() {} unobserve() {} },
    MutationObserver: class { observe() {} },
    chrome: {
      storage: { local: { get: async () => ({}) }, onChanged: { addListener() {} } },
      runtime: { sendMessage: async (m) => {
        if (m.type === 'reportPlayers') reports.push(m);
        return { entries: [], docGen: '1' };
      } },
    },
  };
  load('content/media.js', env);
  load('content/content.js', env);
  await new Promise((r) => setImmediate(r));

  assert.equal(createdImages.length, 2);
  assert.equal(createdImages[0].crossOrigin, 'anonymous');
  assert.equal(createdImages[1].crossOrigin, 'anonymous');
  // Never leaks external poster URL in thumbData.
  assert.equal(reports.at(-1).players[0].thumbData, '');

  // Good cross-origin poster loads cleanly -> safe data URL stored.
  createdImages[0].onload();
  await new Promise((r) => setImmediate(r));
  assert.equal(reports.at(-1).players.find((p) => p.srcHint === video.src).thumbData, posterData);

  // Non-CORS poster throws SecurityError -> resets canvas cleanly, does not leak URL or taint live video.
  throwOnCanvas = true;
  createdImages[1].onload();
  await new Promise((r) => setImmediate(r));
  assert.equal(reports.at(-1).players.find((p) => p.srcHint === badPosterVideo.src).thumbData, '');
  throwOnCanvas = false;

  // Live video frame at readyState >= 2 && currentTime > 0.25 upgrades both poster and previously-failed poster video.
  video.readyState = 2; video.videoWidth = 1280; video.videoHeight = 720; video.currentTime = 1.5;
  badPosterVideo.readyState = 2; badPosterVideo.videoWidth = 1280; badPosterVideo.videoHeight = 720; badPosterVideo.currentTime = 1.5;
  const beforeTimers = timers.length;
  video.paused = false; badPosterVideo.paused = false;
  doc.listeners.playing({ target: video, type: 'playing' });
  doc.listeners.playing({ target: badPosterVideo, type: 'playing' });
  for (let i = beforeTimers; i < timers.length; i += 1) timers[i]();
  await new Promise((r) => setImmediate(r));
  assert.ok(drawCalls >= 3);
  assert.equal(reports.at(-1).players.find((p) => p.srcHint === video.src).thumbData, liveData);
  assert.equal(reports.at(-1).players.find((p) => p.srcHint === badPosterVideo.src).thumbData, liveData);
});

test('activePlayerIdForRequest picks unstarted/hovered knownVideos before entries arrive and when floating is off', async () => {
  const makeVideo = (left, src, extras = {}) => ({
    ...element('video'), isConnected: true, paused: true, ended: false,
    readyState: 0, currentSrc: '', src, poster: '', loop: false, muted: false, controls: true,
    left, ...extras,
    matches: (s) => s === 'video' || s === 'video, audio',
    checkVisibility: () => true,
    querySelector: () => null,
    querySelectorAll: () => [],
    getBoundingClientRect() { return { left: this.left, top: 40, right: this.left + 480, bottom: 340 }; },
  });
  const deco = makeVideo(20, 'https://cdn.test/deco.mp4', { loop: true, muted: true, controls: false });
  const main = makeVideo(520, 'https://cdn.test/clip.mp4');
  const doc = {
    ...element('document'), documentElement: { ...element('html'), clientWidth: 1200 },
    readyState: 'complete', querySelectorAll: () => [deco, main],
  };
  const reports = [];
  const stateCalls = [];
  let entries = [];
  const timers = [];
  const env = {
    window: { ...element('window'), innerHeight: 800 }, document: doc,
    requestAnimationFrame: (fn) => { fn(); return 1; },
    setTimeout: (fn) => { timers.push(fn); return timers.length; },
    clearTimeout: () => {},
    ResizeObserver: class { observe() {} unobserve() {} },
    MutationObserver: class { observe() {} },
    chrome: {
      storage: { local: { get: async () => ({ floating: false }) }, onChanged: { addListener() {} } },
      runtime: { sendMessage: async (m) => {
        if (m.type === 'reportPlayers') { reports.push(m); return { ok: true, docGen: '1' }; }
        if (m.type === 'getState') { stateCalls.push(m); return { entries, docGen: '1' }; }
        return { ok: true };
      } },
    },
  };
  load('content/media.js', env);
  load('content/content.js', env);
  await new Promise((r) => setImmediate(r));
  // Before entries arrive and even with floating === false, non-decorative unstarted main wins over deco.
  const firstActive = reports.at(-1).players.find((p) => p.playerId === reports.at(-1).activePlayerId);
  assert.equal(firstActive?.srcHint, 'https://cdn.test/clip.mp4');
  assert.equal(stateCalls.at(-1).playerId, reports.at(-1).activePlayerId);

  // Hovering deco switches activePlayerId even while floating === false.
  doc.listeners.pointerover({ target: deco, type: 'pointerover', composedPath: () => [deco] });
  while (timers.length) timers.shift()();
  await new Promise((r) => setImmediate(r));
  const hoveredActive = reports.at(-1).players.find((p) => p.playerId === reports.at(-1).activePlayerId);
  assert.equal(hoveredActive?.srcHint, 'https://cdn.test/deco.mp4');

  // When entries appear on a floating-ON page, anchor change schedules a meta report.
  const root2 = { ...element('html'), clientWidth: 1200 };
  const single = makeVideo(40, 'https://cdn.test/late.mp4');
  const doc2 = {
    ...element('document'), documentElement: root2, readyState: 'complete',
    querySelectorAll: () => [single],
    createElement(tag) {
      const node = element(tag);
      node.attachShadow = () => element('shadow');
      return node;
    },
  };
  const timers2 = [];
  const reports2 = [];
  let onMessage2;
  let entries2 = [];
  const env2 = {
    window: { ...element('window'), innerHeight: 800 }, document: doc2,
    requestAnimationFrame: (fn) => { fn(); return 1; },
    setTimeout: (fn) => { timers2.push(fn); return timers2.length; },
    clearTimeout: () => {},
    ResizeObserver: class { observe() {} unobserve() {} },
    MutationObserver: class { observe() {} },
    chrome: {
      storage: { local: { get: async () => ({}) }, onChanged: { addListener() {} } },
      runtime: {
        onMessage: { addListener: (fn) => { onMessage2 = fn; } },
        sendMessage: async (m) => {
          if (m.type === 'reportPlayers') { reports2.push(m); return { ok: true, docGen: '1' }; }
          return { entries: entries2, docGen: '1' };
        },
      },
    },
  };
  load('content/media.js', env2);
  load('content/content.js', env2);
  await new Promise((r) => setImmediate(r));
  while (timers2.length) timers2.shift()();
  await new Promise((r) => setImmediate(r));
  const beforeReports = reports2.length;
  entries2 = [{ kind: 'video', name: 'late.mp4' }];
  onMessage2({ type: 'entriesChanged' });
  await new Promise((r) => setImmediate(r));
  while (timers2.length) timers2.shift()();
  await new Promise((r) => setImmediate(r));
  assert.ok(reports2.length > beforeReports);
  const lateActive = reports2.at(-1).players.find((p) => p.playerId === reports2.at(-1).activePlayerId);
  assert.equal(lateActive?.srcHint, 'https://cdn.test/late.mp4');
});

test('poster fallback preserves loaded thumbnail when <source src> resolves into currentSrc asynchronously', async () => {
  const posterData = 'data:image/webp;base64,UklGRiIAAABXRUJQVlA4IBYAAAAwAQCdASoBAAEAAUAmJaQAA3AA/vuUAAA=';
  const createdImages = [];
  class FakeImage {
    constructor() { this.crossOrigin = ''; this.naturalWidth = 640; this.naturalHeight = 360; createdImages.push(this); }
    set src(v) { this._src = v; }
    get src() { return this._src; }
  }
  const sourceEl = { src: '/clip.mp4', getAttribute: (n) => (n === 'src' ? '/clip.mp4' : '') };
  const video = {
    ...element('video'), isConnected: true, paused: true, ended: false,
    readyState: 0, videoWidth: 0, videoHeight: 0, currentTime: 0,
    currentSrc: '', src: '', poster: 'https://img.other.test/source-poster.jpg',
    matches: (s) => s === 'video' || s === 'video, audio',
    checkVisibility: () => true,
    querySelector: (sel) => (sel === 'source[src]' ? sourceEl : null),
    querySelectorAll: (sel) => (sel === 'source' ? [sourceEl] : []),
    getBoundingClientRect: () => ({ left: 20, top: 20, right: 660, bottom: 380 }),
  };
  const reports = [];
  const doc = {
    ...element('document'), documentElement: { ...element('html'), clientWidth: 1000 },
    readyState: 'complete', baseURI: 'https://site.test/watch',
    querySelectorAll: () => [video],
    createElement(tag) {
      if (tag === 'canvas') {
        return {
          width: 0, height: 0,
          getContext: () => ({ clearRect() {}, drawImage() {} }),
          toDataURL: () => posterData,
        };
      }
      const node = element(tag);
      node.attachShadow = () => element('shadow');
      return node;
    },
  };
  const env = {
    window: { ...element('window'), innerHeight: 900, location: { href: 'https://site.test/watch', origin: 'https://site.test' } },
    document: doc, URL, Image: FakeImage,
    requestAnimationFrame: (fn) => { fn(); return 1; },
    setTimeout: () => 1,
    clearTimeout: () => {},
    ResizeObserver: class { observe() {} unobserve() {} },
    MutationObserver: class { observe() {} },
    chrome: {
      storage: { local: { get: async () => ({}) }, onChanged: { addListener() {} } },
      runtime: { sendMessage: async (m) => {
        if (m.type === 'reportPlayers') reports.push(m);
        return { entries: [], docGen: '1' };
      } },
    },
  };
  load('content/media.js', env);
  load('content/content.js', env);
  await new Promise((r) => setImmediate(r));
  assert.equal(createdImages.length, 1);

  // Async <source> selection populates currentSrc before img.onload fires.
  video.currentSrc = 'https://site.test/clip.mp4';
  createdImages[0].onload();
  await new Promise((r) => setImmediate(r));
  assert.equal(reports.at(-1).players[0].thumbData, posterData);
});

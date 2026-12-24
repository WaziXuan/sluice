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
  assert.equal(host.style.display, 'none');
});

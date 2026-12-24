// The two editions: what they do on YouTube, and how the one from GitHub follows its folder.
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { isYouTube } from '../lib/youtube.js';
import * as edition from '../lib/edition.js';
import * as store from '../store/edition.js';

const listeners = {};
const on = (name) => ({ addListener: (fn) => { listeners[name] = fn; } });
const area = () => {
  let data = {};
  return {
    get: async (key) => (key in data ? { [key]: structuredClone(data[key]) } : {}),
    set: async (more) => { Object.assign(data, structuredClone(more)); },
    remove: async (key) => { for (const k of [key].flat()) delete data[k]; },
    clear: async () => { data = {}; },
  };
};
const page = { id: 7, url: 'https://www.youtube.com/watch?v=1', title: 'Watch', incognito: false };
const sent = [];
const canceled = [];
let reloads = 0;
globalThis.chrome = {
  i18n: { getMessage: (k) => k },
  storage: { local: area(), session: area() },
  action: new Proxy({}, { get: () => async () => {} }),
  cookies: { getAll: async () => [] },
  contextMenus: { removeAll: (fn) => fn(), create: () => {}, onClicked: on('menu') },
  downloads: { onCreated: on('download'), cancel: async (id) => { canceled.push(id); }, erase: async () => {}, search: async ({ id }) => [{ id, state: 'in_progress' }], download: async () => 1 },
  tabs: {
    get: async () => page, query: async () => [page], create: async () => {}, sendMessage: async () => {},
    onUpdated: on('updated'), onRemoved: on('removed'), onReplaced: on('replaced'),
  },
  webRequest: {
    onCompleted: on('done'), onErrorOccurred: on('error'),
    onBeforeRequest: on('before'), onBeforeSendHeaders: on('headers'), onHeadersReceived: on('received'),
  },
  runtime: {
    id: 'self', getURL: (p) => `chrome-extension://self/${p}`, getManifest: () => ({ version: '0.3.5' }),
    reload: () => { reloads += 1; },
    onInstalled: on('installed'), onStartup: on('startup'), onMessage: on('message'),
    connectNative: () => {
      let answer;
      return {
        onMessage: { addListener: (fn) => { answer = fn; } }, onDisconnect: { addListener: () => {} }, disconnect: () => {},
        postMessage: (m) => {
          if (m.cmd === 'capture') sent.push(m.capture);
          const reply = m.cmd === 'hello' ? { reply: 'hello', features: ['corr'], capture: 'direct' }
            : { reply: 'capture_result', correlation: m.capture?.correlation, disposition: 'accepted', task: { id: 1, state: 'queued' } };
          setTimeout(() => answer({ seq: m.seq, ...reply }), 0);
        },
      };
    },
  },
};
await import('../background.js');

const ask = (message, sender) => new Promise((done) => { listeners.message(message, sender, done); });
const own = { id: 'self', url: 'chrome-extension://self/popup/popup.html' };
const settle = () => new Promise((r) => setTimeout(r, 40));
let request = 0;
async function seen(url, initiator) {
  request += 1;
  listeners.received({ url, initiator, tabId: page.id, frameId: 0, requestId: `r${request}`, statusCode: 200,
    responseHeaders: [{ name: 'content-type', value: 'video/mp4' }, { name: 'content-length', value: '5000000' }] });
  await settle();
}
const names = async () => (await ask({ type: 'popupState', tabId: page.id }, own)).entries.map((e) => e.name).sort();

test('addresses of YouTube are told from those that only look like it', () => {
  for (const url of ['https://youtube.com/', 'https://m.youtube.com/watch', 'https://youtu.be/x', 'https://WWW.YouTube.com./a',
    'https://rr3---sn-4g5.googlevideo.com/videoplayback', 'https://www.youtube-nocookie.com/embed/x']) assert.equal(isYouTube(url), true, url);
  for (const url of ['https://notyoutube.com/', 'https://youtube.com.evil.test/', 'https://site.test/youtube.com', 'https://google.com/', '', null, undefined, 'youtube.com']) {
    assert.equal(isYouTube(url), false, String(url));
  }
});

test('nothing on YouTube is listed or taken until the switch is on', async () => {
  await ask({ type: 'setConsent', allowed: true }, own);
  const yt = 'https://www.youtube.com';
  await seen('https://rr1.googlevideo.com/a.mp4', yt);
  await seen('https://cdn.test/b.mp4', yt);
  assert.deepEqual(await names(), []);
  assert.equal((await ask({ type: 'popupState', tabId: page.id }, own)).unavailable, true);
  await listeners.menu({ menuItemId: 'sluice-download', linkUrl: 'https://youtu.be/x' }, page);
  listeners.download({ id: 5, url: 'https://rr1.googlevideo.com/a.mp4', state: 'in_progress', totalBytes: 5_000_000 });
  await settle();
  assert.deepEqual([sent, canceled], [[], []]);

  // Everything else on the way is as before.
  await seen('https://cdn.test/c.mp4', 'https://site.test');
  assert.deepEqual(await names(), ['c.mp4']);

  await chrome.storage.local.set({ youtube: true });
  await seen('https://rr1.googlevideo.com/a.mp4', yt);
  assert.deepEqual(await names(), ['a.mp4', 'c.mp4']);
  assert.equal((await ask({ type: 'popupState', tabId: page.id }, own)).unavailable, false);

  // Off again: what was found meanwhile is neither shown nor handed over.
  const state = await ask({ type: 'popupState', tabId: page.id }, own);
  await chrome.storage.local.set({ youtube: false });
  assert.deepEqual(await names(), ['c.mp4']);
  const { id } = state.entries.find((e) => e.name === 'a.mp4');
  assert.equal((await ask({ type: 'popupDownload', tabId: page.id, id, docGen: state.docGen }, own)).ok, false);
  assert.equal(sent.length, 0);
});

test('the store edition has the same parts, and none of them does anything', async () => {
  assert.deepEqual(Object.keys(store).filter((k) => !(k in edition)), []);
  const used = ['background.js', 'popup/popup.js'].flatMap((f) => readFileSync(new URL(`../${f}`, import.meta.url), 'utf8')
    .match(/import \{([^}]+)\} from '[./]+\/lib\/edition\.js'/)[1].split(',').map((s) => s.trim()));
  assert.deepEqual(used.filter((k) => !(k in store)), []);
  await chrome.storage.local.set({ youtube: true });
  assert.equal(await store.allowsYouTube(), false);
  await store.addOptions();
  await store.followFolder({ busy: () => false })();
  assert.equal(reloads, 0);
  assert.doesNotMatch(readFileSync(new URL('../store/edition.js', import.meta.url), 'utf8'), /reload|fetch|storage/);
  await chrome.storage.local.set({ youtube: false });
});

test('versions compare by number', () => {
  assert.equal(edition.isNewer('0.3.10', '0.3.9'), true);
  assert.equal(edition.isNewer('0.3.5', '0.3.5'), false);
  assert.equal(edition.isNewer('0.3.5.0', '0.3.5'), false);
  assert.equal(edition.isNewer('0.3.4', '0.3.5'), false);
  for (const odd of ['', 'x', undefined, '1.2.3-rc', '1..2']) assert.equal(edition.isNewer(odd, '0.0.1'), false, String(odd));
});

test('it reloads for a newer folder, once, and not while something is going on', async (t) => {
  const real = globalThis.fetch;
  t.after(() => { globalThis.fetch = real; });
  let there = '0.3.5';
  let busy = false;
  globalThis.fetch = async () => ({ json: async () => { if (!there) throw new Error('gone'); return { version: there }; } });
  const look = edition.followFolder({ busy: () => busy });
  for (const version of ['0.3.5', '0.3.4', '']) { there = version; await look(); }
  assert.equal(reloads, 0);
  there = '0.3.6';
  busy = true;
  await look();
  assert.equal(reloads, 0);
  busy = false;
  await look();
  await look();
  assert.equal(reloads, 1, 'no loop when the reload did not help');
  there = '0.3.7';
  await look();
  assert.equal(reloads, 2);
});

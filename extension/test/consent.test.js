// The service worker with a stand-in for chrome.*: nothing happens before the user agrees.
import test from 'node:test';
import assert from 'node:assert/strict';

const listeners = {};
const on = (name) => ({ addListener: (fn) => { listeners[name] = fn; } });
const area = () => {
  let data = {};
  return {
    get: async (key) => (key in data ? { [key]: structuredClone(data[key]) } : {}),
    set: async (more) => { Object.assign(data, structuredClone(more)); },
    remove: async (key) => { for (const k of [key].flat()) delete data[k]; },
    clear: async () => { data = {}; },
    all: () => data,
  };
};
const calls = { opened: [], cookies: 0, sent: [], cancelled: [] };
const page = { id: 7, url: 'https://site.test/a', title: 'A', incognito: false };

globalThis.chrome = {
  i18n: { getMessage: (key) => key },
  storage: { local: area(), session: area() },
  action: new Proxy({}, { get: () => async () => {} }),
  cookies: { getAll: async () => { calls.cookies += 1; return [{ name: 'sid', value: '1' }]; } },
  contextMenus: { removeAll: (fn) => fn(), create: () => {}, onClicked: on('menu') },
  downloads: {
    onCreated: on('download'),
    cancel: async (id) => { calls.cancelled.push(id); },
    download: async () => 1,
  },
  tabs: {
    get: async () => page,
    query: async () => [page],
    create: async ({ url }) => { calls.opened.push(url); },
    sendMessage: async () => {},
    onUpdated: on('updated'), onRemoved: on('removed'), onReplaced: on('replaced'),
  },
  webRequest: {
    onBeforeRequest: on('before'), onBeforeSendHeaders: on('headers'), onHeadersReceived: on('received'),
  },
  runtime: {
    id: 'self',
    getURL: (path) => `chrome-extension://self/${path}`,
    onInstalled: on('installed'), onStartup: on('startup'), onMessage: on('message'),
    connectNative: () => {
      let answer;
      return {
        onMessage: { addListener: (fn) => { answer = fn; } },
        onDisconnect: { addListener: () => {} },
        disconnect: () => {},
        postMessage: (m) => {
          if (m.cmd === 'capture') calls.sent.push(m);
          setTimeout(() => answer({ seq: m.seq, reply: m.cmd === 'hello' ? 'hello' : 'ok' }), 0);
        },
      };
    },
  },
};
await import('../background.js');

const settle = () => new Promise((done) => { setTimeout(done, 60); });
const ask = (message, sender) => new Promise((done) => { listeners.message(message, sender, done); });
const welcome = { id: 'self', url: 'chrome-extension://self/welcome/welcome.html' };
const script = { id: 'self', url: page.url, tab: page };
const video = {
  url: 'https://cdn.test/v.mp4', tabId: 7, statusCode: 200, method: 'GET',
  responseHeaders: [
    { name: 'content-type', value: 'video/mp4' }, { name: 'content-length', value: '90000000' },
  ],
};
const download = (id) => ({ id, url: 'https://cdn.test/f.zip', state: 'in_progress', tabId: 7 });
async function browse(id) {
  listeners.before(video);
  listeners.received(video);
  listeners.download(download(id));
  await settle();
}

test('nothing is observed, read or sent before the user agrees', async () => {
  listeners.installed({ reason: 'install' });
  await settle();
  assert.deepEqual(calls.opened, ['chrome-extension://self/welcome/welcome.html']);
  await browse(1);
  await ask({ type: 'eme' }, script);
  assert.equal(calls.cookies, 0);
  assert.deepEqual([calls.sent, calls.cancelled], [[], []]);
  assert.equal(JSON.stringify(chrome.storage.session.all()).includes('test'), false);
  const state = await ask({ type: 'popupState', tabId: 7 }, welcome);
  assert.deepEqual([state.needsConsent, state.entries], [true, []]);
  listeners.menu({ menuItemId: 'sluice-download', linkUrl: 'https://cdn.test/f.zip' }, page);
  await settle();
  assert.equal(calls.opened.length, 2);
  assert.equal(calls.sent.length, 0);
});

test('a web page cannot agree for the user', async () => {
  assert.equal((await ask({ type: 'setConsent', allowed: true }, script)).allowed, false);
  assert.equal((await ask({ type: 'setConsent', allowed: 'yes' }, welcome)).allowed, false);
});

test('agreeing turns it on and taking it back clears what was noted', async () => {
  assert.equal((await ask({ type: 'setConsent', allowed: true }, welcome)).allowed, true);
  await browse(2);
  assert.equal(calls.sent.length, 1);
  assert.deepEqual(calls.cancelled, [2]);
  assert.equal((await ask({ type: 'popupState', tabId: 7 }, welcome)).entries.length, 1);

  assert.equal((await ask({ type: 'setConsent', allowed: false }, welcome)).allowed, false);
  await new Promise((done) => { setTimeout(done, 400); });
  assert.equal(JSON.stringify(chrome.storage.session.all()).includes('cdn.test'), false);
  assert.deepEqual(chrome.storage.local.all(), {});
  await browse(3);
  assert.equal(calls.sent.length, 1);
  assert.deepEqual(calls.cancelled, [2]);
});

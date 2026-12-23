// background.js hands every automatic capture result to the feedback router (sw/feedback.js).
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
  };
};
const badges = [];
const page = { id: 7, url: 'https://site.test/a', title: 'A', incognito: false };

globalThis.chrome = {
  i18n: { getMessage: (key) => key },
  storage: { local: area(), session: area() },
  action: new Proxy({}, {
    get: (_t, name) => async (arg) => { if (name === 'setBadgeText') badges.push(arg); },
  }),
  cookies: { getAll: async () => [] },
  contextMenus: { removeAll: (fn) => fn(), create: () => {}, onClicked: on('menu') },
  downloads: { onCreated: on('download'), cancel: async () => {}, download: async () => 1 },
  tabs: {
    get: async () => page, query: async () => [page], create: async () => {}, sendMessage: async () => {},
    onUpdated: on('updated'), onRemoved: on('removed'), onReplaced: on('replaced'),
  },
  webRequest: {
    onCompleted: on('done'), onErrorOccurred: on('error'),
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
        postMessage: (m) => { setTimeout(() => answer({ seq: m.seq, reply: m.cmd === 'hello' ? 'hello' : 'ok' }), 0); },
      };
    },
  },
};
await import('../background.js');

const settle = () => new Promise((done) => { setTimeout(done, 80); });
const ask = (message, sender) => new Promise((done) => { listeners.message(message, sender, done); });
const welcome = { id: 'self', url: 'chrome-extension://self/welcome/welcome.html' };
const item = (id) => ({ id, url: 'https://cdn.test/f.zip', state: 'in_progress', tabId: 7 });

test('an accepted automatic capture reaches the feedback router (and nothing before consent)', async () => {
  listeners.download(item(1));
  await settle();
  assert.equal(badges.some((b) => b.text === '\u2022'), false);

  await ask({ type: 'setConsent', allowed: true }, welcome);
  await chrome.storage.local.set({ feedbackMode: 'silent' }); // silent mode reports through the toolbar badge
  badges.length = 0;
  listeners.download(item(2));
  await settle();
  assert.equal(badges.some((b) => b.text === '\u2022'), true, JSON.stringify(badges));
});

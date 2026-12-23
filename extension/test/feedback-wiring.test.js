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
const cards = [];
const sent = [];
let features;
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
    get: async () => page, query: async () => [page], create: async () => {}, sendMessage: async (tabId, m, to) => { if (m.type === 'feedbackNotice') cards.push({ tabId, m, to }); },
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
        postMessage: (m) => {
          if (m.cmd === 'capture') sent.push(m.capture);
          const taken = m.capture?.correlation
            ? { reply: 'capture_result', correlation: m.capture.correlation, disposition: 'accepted', reason: 'global-direct', task: { id: 9, file_name: 'f.zip', state: 'running', done: 0 } }
            : { reply: 'ok' };
          const reply = m.cmd === 'hello' ? { reply: 'hello', version: 1, capture: 'ask', features } : taken;
          setTimeout(() => answer({ seq: m.seq, ...reply }), 0);
        },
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

test('the card on the page takes the place of the desktop window, if the app can hold it back', async () => {
  assert.deepEqual(await ask({ type: 'setFeedbackMode', mode: 'quiet' }, { id: 'self', url: page.url, tab: page }), {});
  assert.equal((await ask({ type: 'getFeedbackMode' }, welcome)).mode, 'silent');
  assert.equal((await ask({ type: 'setFeedbackMode', mode: 'quiet' }, welcome)).mode, 'quiet');
  for (const [list, quiet] of [[['corr', 'site'], undefined], [['corr', 'site', 'quiet'], true]]) {
    features = list;
    sent.length = 0;
    cards.length = 0;
    listeners.download(item(quiet ? 4 : 3));
    await settle();
    assert.equal(sent.length, 1);
    assert.equal(sent[0].quiet, quiet);
    assert.equal(cards.length, 1);
    assert.equal(cards[0].tabId, 7);
    assert.deepEqual(cards[0].to, { frameId: 0 });
    assert.equal(cards[0].m.outcome, 'accepted');
  }
  await ask({ type: 'setFeedbackMode', mode: 'standard' }, welcome);
  sent.length = 0;
  cards.length = 0;
  listeners.download(item(5));
  await settle();
  assert.equal(sent[0].quiet, undefined);
  assert.equal(cards.length, 0);
});

test('the choice for a site goes to an app that knows it, and to no other', async () => {
  const rules = { version: 1, rules: { 'site.test': 'direct' }, pause: null };
  const { POLICY_KEY } = await import('../lib/sites.js');
  await chrome.storage.local.set({ [POLICY_KEY]: rules });
  for (const [list, mode] of [[['corr', 'site'], undefined], [['corr', 'site', 'site_override'], 'direct']]) {
    features = list;
    sent.length = 0;
    listeners.download(item(mode ? 7 : 6));
    await settle();
    assert.equal(sent[0].site, 'site.test');
    assert.equal(sent[0].site_mode, mode);
  }
});

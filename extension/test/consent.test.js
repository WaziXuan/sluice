// The service worker with a stand-in for chrome.*: nothing happens before the user agrees.
import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';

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
const calls = { opened: [], cookies: 0, sent: [], cancelled: [], nativeMsgs: [] };
const page = { id: 7, url: 'https://site.test/a', title: 'A', incognito: false };

globalThis.chrome = {
  i18n: { getMessage: (key) => key },
  storage: { local: area(), session: area() },
  action: new Proxy({}, { get: () => async () => {} }),
  cookies: { getAll: async () => { calls.cookies += 1; return [{ name: 'sid', value: '1' }]; } },
  contextMenus: { removeAll: (fn) => fn(), create: () => {}, onClicked: on('menu') },
  downloads: {
    onCreated: on('download'),
    onDeterminingFilename: on('name'),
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
          calls.nativeMsgs.push(m);
          if (m.cmd === 'capture') calls.sent.push(m);
          setTimeout(() => answer({ seq: m.seq, reply: m.cmd === 'hello' ? 'hello' : (calls.reply || 'ok') }), 0);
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

test('a click on a file link stays with the page, so Chrome sends its Referer', async () => {
  const added = [];
  const win = { addEventListener(name, fn) { added.push([name, fn]); } };
  win.top = win;
  runInNewContext(readFileSync(new URL('../content/content.js', import.meta.url), 'utf8'), {
    window: win, document: { readyState: 'loading', addEventListener() {} },
    chrome: {
      runtime: { id: 'self', sendMessage: async () => ({ allowed: true }) },
      storage: { onChanged: { addListener() {} } },
    },
  });
  await settle();
  let prevented = 0;
  for (const [name, fn] of added) {
    if (name === 'click') {
      fn({ isTrusted: true, cancelable: true, button: 0, preventDefault() { prevented += 1; },
        composedPath: () => [{ href: 'https://cdn.test/a.zip' }] });
    }
  }
  assert.equal(prevented, 0);
});

test('attachment response restores UI on both outcomes and cleans only accepted items', async () => {
  await ask({ type: 'setConsent', allowed: true }, welcome);
  const toggles = [], erased = [];
  chrome.downloads.setUiOptions = async ({ enabled }) => toggles.push(enabled);
  chrome.downloads.erase = async ({ id }) => erased.push(id);
  for (const id of [201, 202]) {
    calls.reply = id === 201 ? 'declined' : 'ok';
    listeners.received({ ...video, url: download(id).url, type: 'main_frame',
      responseHeaders: [{ name: 'Content-Disposition', value: 'attachment' }] });
    listeners.download(download(id));
    await settle();
  }
  assert.deepEqual(toggles, [false, true, false, true]);
  assert.deepEqual(erased, [202]);
  assert.equal(calls.cancelled.includes(201), false);
  await ask({ type: 'altClick' }, script);
  listeners.received({ ...video, url: download(203).url, type: 'main_frame',
    responseHeaders: [{ name: 'Content-Disposition', value: 'attachment' }] });
  listeners.download(download(203));
  await settle();
  assert.deepEqual(toggles, [false, true, false, true]);
  assert.equal(calls.cancelled.includes(203), false);
  await ask({ type: 'setConsent', allowed: false }, welcome);
});

test('Chrome gets its answer about the file name after the handover, and at once for anything else', async () => {
  const order = [];
  const { cancel } = chrome.downloads;
  chrome.downloads.cancel = async (id) => { order.push(`cancel ${id}`); };
  const name = (id) => new Promise((done) => {
    assert.equal(listeners.name(download(id), () => { order.push(`name ${id}`); done(); }), true);
  });
  try {
    listeners.download(download(301));
    await name(301); // not enabled: nothing to wait for
    await ask({ type: 'setConsent', allowed: true }, welcome);
    listeners.download(download(302));
    await Promise.all([name(302), name(303)]);
    assert.deepEqual(order, ['name 301', 'name 303', 'cancel 302', 'name 302']);
  } finally {
    chrome.downloads.cancel = cancel;
    await ask({ type: 'setConsent', allowed: false }, welcome);
  }
});

test('Chrome keeps a file the app could not get, and a file goes by the name its site gives it', async () => {
  await ask({ type: 'setConsent', allowed: true }, welcome);
  const before = calls.cancelled.length;
  calls.reply = 'declined';
  listeners.received({ ...video, url: 'https://cdn.test/get.php?id=1', type: 'main_frame', responseHeaders: [
    { name: 'Content-Disposition', value: 'attachment; filename="thesis.pdf"' }] });
  listeners.download({ ...download(310), url: 'https://cdn.test/get.php?id=1' });
  await settle();
  calls.reply = 'ok';
  assert.equal(calls.sent.at(-1).capture.file_name, 'thesis.pdf');
  assert.equal(calls.cancelled.length, before);
  await ask({ type: 'setConsent', allowed: false }, welcome);
});

test('a download that an extension started is left alone, although the event does not say so', async () => {
  await ask({ type: 'setConsent', allowed: true }, welcome);
  const before = calls.sent.length;
  let known = { byExtensionId: 'other', state: 'in_progress' };
  chrome.downloads.search = async ({ id }) => (known ? [{ ...download(id), ...known }] : []);
  try {
    listeners.download(download(320));
    await settle();
    known = null; // removed meanwhile
    listeners.download(download(321));
    await settle();
    assert.equal(calls.sent.length, before);
    known = { state: 'in_progress' };
    listeners.download(download(322));
    await settle();
    assert.equal(calls.sent.length, before + 1);
  } finally {
    delete chrome.downloads.search;
    await ask({ type: 'setConsent', allowed: false }, welcome);
  }
});

test('a file from an embedded page takes the cookies kept for the page around it, and no others', async (t) => {
  await ask({ type: 'setConsent', allowed: true }, welcome);
  const { getAll } = chrome.cookies;
  t.after(async () => { chrome.cookies.getAll = getAll; await ask({ type: 'setConsent', allowed: false }, welcome); });
  let old = false;
  chrome.cookies.getAll = async (query) => {
    if (!('partitionKey' in query)) return [{ name: 'plain', value: '1' }];
    if (old) throw new TypeError('Unexpected property');
    return [{ name: 'plain', value: '1' }, { name: 'here', value: '2', partitionKey: { topLevelSite: 'https://site.test' } },
      { name: 'elsewhere', value: '3', partitionKey: { topLevelSite: 'https://bank.test' } }];
  };
  const sent = async (id) => {
    listeners.download({ ...download(id), url: `https://cdn.test/${id}.zip`, tabId: 7 });
    await settle();
    return calls.sent.at(-1).capture.request.headers.find(([name]) => name === 'Cookie')[1];
  };
  assert.equal(await sent(340), 'plain=1; here=2');
  old = true;
  assert.equal(await sent(341), 'plain=1');
});

test('HLS selection resolves only stored choices, including extensionless child playlists', async (t) => {
  await ask({ type: 'setConsent', allowed: true }, welcome);
  t.after(async () => { await ask({ type: 'setConsent', allowed: false }, welcome); });
  const url = 'https://cdn.test/master.m3u8';
  const original = globalThis.fetch;
  t.after(() => { globalThis.fetch = original; });
  globalThis.fetch = async () => ({
    ok: true, url: 'https://cdn.test/live/master.m3u8', headers: new Headers(),
    text: async () => [
      '#EXTM3U', '#EXT-X-STREAM-INF:BANDWIDTH=1000000,RESOLUTION=1280x720', 'low?token=private',
      '#EXT-X-STREAM-INF:BANDWIDTH=4000000,RESOLUTION=1920x1080', 'high.m3u8',
      '#EXT-X-STREAM-INF:BANDWIDTH=100,RESOLUTION=640x360', 'file:///bad',
    ].join('\n'),
  });
  listeners.received({ ...video, url, responseHeaders: [{ name: 'Content-Type', value: 'application/vnd.apple.mpegurl' }] });
  await settle();
  const [entry] = (await ask({ type: 'getState' }, script)).entries;
  assert.deepEqual(entry.choices.map(x => x.label), ['1080p', '720p']);
  assert.equal(JSON.stringify(entry).includes('private'), false);
  const start = calls.sent.length;
  const select = { type: 'downloadEntry', id: entry.id, choice: entry.choices[1].id };
  assert.equal((await ask({ ...select, choice: 'https://bad.test/' }, script)).ok, false);
  assert.equal(calls.sent.length, start);
  assert.equal((await ask(select, script)).ok, true);
  assert.equal(calls.sent.at(-1).capture.request.url, 'https://cdn.test/live/low?token=private');
  assert.equal(calls.sent.at(-1).capture.kind, 'hls');
  await ask({ type: 'popupDownload', id: entry.id, tabId: 7 }, welcome);
  assert.equal(calls.sent.at(-1).capture.request.url, url);
  await ask({ type: 'eme' }, script);
  assert.equal((await ask(select, script)).ok, false);
});

test('same-URL reload resets only that tab and rejects old responses arriving after reload', async (t) => {
  await ask({ type: 'setConsent', allowed: true }, welcome);
  t.after(() => ask({ type: 'setConsent', allowed: false }, welcome));
  const entries = async (tabId = 7) => (await ask({ type: 'popupState', tabId }, welcome)).entries;
  const request = { ...video, requestId: 'old', type: 'media' };
  listeners.before(request);
  listeners.received({ ...video, tabId: 8 });
  listeners.received({ ...video, url: video.url + '?old' });
  await settle();
  assert.equal((await entries()).length, 1);
  listeners.updated(7, { status: 'loading' });
  await settle();
  assert.equal((await entries()).length, 0);
  assert.equal((await entries(8)).length, 1);
  listeners.before(request); // Redirect did not change its request ID.
  listeners.received(request);
  listeners.done(request);
  const fresh = { ...request, requestId: 'fresh', url: video.url + '?new' };
  listeners.before(fresh);
  listeners.received(fresh);
  listeners.done(fresh);
  listeners.updated(7, { status: 'complete' });
  await settle();
  assert.equal((await entries()).length, 1);
  const latest = () => chrome.storage.session.all()['tabs:7'][0].url;
  assert.ok(latest() === fresh.url);
  for (let i = 0; i < 5; i++) {
    listeners.updated(7, { status: 'loading' });
    listeners.received({ ...video, url: video.url + '?session=' + i });
    listeners.received({ ...video, url: video.url + '?session=' + i });
    await settle();
    assert.equal((await entries()).length, 1);
    assert.ok(latest() === video.url + '?session=' + i);
  }
});

test('clear is ordered after an arrival even when storage reads have not finished', async (t) => {
  await ask({ type: 'setConsent', allowed: true }, welcome);
  t.after(() => ask({ type: 'setConsent', allowed: false }, welcome));
  listeners.received(video);
  listeners.updated(7, { status: 'loading' });
  await settle();
  assert.equal((await ask({ type: 'getState' }, script)).entries.length, 0);
});

test('a page that changes its own address keeps its list; what was found before another path counts as old', async (t) => {
  await ask({ type: 'setConsent', allowed: true }, welcome);
  t.after(() => ask({ type: 'setConsent', allowed: false }, welcome));
  const names = async () => (await ask({ type: 'popupState', tabId: 7 }, welcome)).entries.map((e) => e.name);
  const stored = () => chrome.storage.session.all()['tabs:7'];
  const load = async (url) => {
    listeners.before({ ...video, url, type: 'main_frame', requestId: url });
    listeners.updated(7, { status: 'loading', url });
    await settle();
  };
  const see = async (name) => { listeners.received({ ...video, url: `https://cdn.test/${name}` }); await settle(); };
  await load('https://site.test/a');
  await see('one.mp4');
  listeners.updated(7, { status: 'loading', url: 'https://site.test/a?t=30' });
  listeners.updated(7, { status: 'loading', url: 'https://site.test/a?t=30#comments' });
  await settle();
  assert.deepEqual(await names(), ['one.mp4']);
  assert.equal(stored()[0].old, undefined);
  // Found long before the address changed.
  const list = stored();
  list[0].ts -= 60_000;
  await chrome.storage.session.set({ 'tabs:7': list });
  await see('two.mp4');
  listeners.updated(7, { status: 'loading', url: 'https://site.test/b' });
  await settle();
  assert.deepEqual(stored().map((e) => [e.name, !!e.old]), [['two.mp4', false], ['one.mp4', true]]);
  await see('one.mp4');
  assert.deepEqual(stored().map((e) => [e.name, !!e.old]), [['one.mp4', false], ['two.mp4', false]]);
  // A link that became a download is no new page.
  const file = { ...download(330), url: 'https://site.test/x.zip' };
  listeners.before({ ...video, url: file.url, type: 'main_frame', requestId: 'file' });
  listeners.download(file);
  listeners.updated(7, { status: 'loading', url: 'https://site.test/b?t=1' });
  await settle();
  assert.equal((await names()).length, 2);
  await load('https://site.test/b');
  assert.deepEqual(await names(), []);
});

test('a page that came without a visible request is noticed by its document', async (t) => {
  await ask({ type: 'setConsent', allowed: true }, welcome);
  t.after(() => ask({ type: 'setConsent', allowed: false }, welcome));
  const from = (documentId) => ({ ...script, frameId: 0, documentId });
  const state = async (documentId) => (await ask({ type: 'getState' }, from(documentId))).entries.map((e) => e.name);
  listeners.updated(7, { status: 'loading' });
  await state('first');
  listeners.received(video);
  await settle();
  assert.deepEqual(await state('first'), ['v.mp4']);
  await new Promise((done) => { setTimeout(done, 5); });
  listeners.updated(7, { status: 'loading', url: 'https://site.test/next' });
  listeners.received({ ...video, url: 'https://cdn.test/early.mp4' });
  await settle();
  assert.deepEqual(await state('second'), ['early.mp4']);
  assert.deepEqual(await state('second'), ['early.mp4']);
});

test('old HLS inspection cannot overwrite a fresh master at the same address', async (t) => {
  await ask({ type: 'setConsent', allowed: true }, welcome);
  const original = globalThis.fetch;
  t.after(async () => { globalThis.fetch = original; await ask({ type: 'setConsent', allowed: false }, welcome); });
  const master = { ...video, url: 'https://cdn.test/live.m3u8',
    responseHeaders: [{ name: 'Content-Type', value: 'application/vnd.apple.mpegurl' }] };
  const pending = [];
  globalThis.fetch = () => new Promise(resolve => pending.push(height => resolve({
    ok: true, headers: new Headers(), url: master.url,
    text: async () => '#EXTM3U\n#EXT-X-STREAM-INF:RESOLUTION=1920x' + height + '\nchild.m3u8',
  })));
  listeners.received(master);
  await settle();
  listeners.updated(7, { status: 'loading' });
  listeners.received(master);
  await settle();
  assert.equal(pending.length, 2);
  pending[1](720);
  await settle();
  pending[0](1080);
  await settle();
  const entries = (await ask({ type: 'getState' }, script)).entries;
  assert.deepEqual(entries.map(e => e.choices[0].label), ['720p']);
});

test('forged task and taskAction messages from content scripts, other extensions, web pages, and welcome page make zero native calls', async (t) => {
  await ask({ type: 'setConsent', allowed: true }, welcome);
  t.after(() => ask({ type: 'setConsent', allowed: false }, welcome));
  const before = calls.nativeMsgs.length;
  const forgedSenders = [
    script,
    { id: 'other-extension-id', url: 'chrome-extension://other-extension-id/popup/popup.html' },
    { id: 'evil-ext', url: 'chrome-extension://self/popup/popup.html' },
    { url: 'https://evil.example/page.html' },
    { id: 'self', url: 'https://site.test/popup/popup.html' },
    welcome,
    { id: 'self', url: 'chrome-extension://self/popup/popup.html', tab: page },
  ];
  const msgs = [
    { type: 'taskList' },
    { type: 'taskRefresh' },
    { type: 'taskAction', ref: 't_' + '1'.repeat(32), action: 'confirm' },
    { type: 'taskAction', ref: 't_' + '1'.repeat(32), action: 'cancel' },
    { type: 'taskOpenDesktop' },
  ];
  for (const sender of forgedSenders) {
    for (const msg of msgs) {
      const res = await ask(msg, sender);
      assert.equal(res.ok, false, `${JSON.stringify(sender)} ${msg.type}`);
      assert.equal(res.outcome, 'forbidden', `${JSON.stringify(sender)} ${msg.type}`);
    }
  }
  await settle();
  assert.equal(calls.nativeMsgs.length, before, 'forged task messages must trigger zero native calls');
});

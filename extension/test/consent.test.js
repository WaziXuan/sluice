// The service worker with a stand-in for chrome.*: nothing happens before the user agrees.
import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';
import { webcrypto } from 'node:crypto';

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

test('verified top-level clicks hand off directly; missing host falls back once without recapture', async () => {
  await ask({type:'setConsent',allowed:true}, welcome);
  const url='https://cdn.test/disk.iso';
  const sender={...script,frameId:0,documentId:'doc-7'};
  const message={type:'directClick',ticket:'1'.repeat(32)};
  const fallback=[];
  const start=calls.sent.length;
  chrome.scripting={executeScript:async ({target,world})=>{
    assert.deepEqual(target,{tabId:7,documentIds:['doc-7']});
    assert.equal(world,'ISOLATED');
    return [{result:{url,referrer:'https://site.test/'}}];
  }};
  chrome.downloads.download=async ({url})=>{fallback.push(url);return 101};
  await ask({...message,url},sender);
  await ask(message,{...sender,frameId:2});
  await ask(message,{...sender,tab:{...page,incognito:true}});
  assert.equal(calls.sent.length,start);
  assert.equal((await ask(message,sender)).ok,true);
  assert.equal(calls.sent.length,start+1);
  assert.equal(calls.sent.at(-1).capture.explicit,false);
  assert.deepEqual(fallback,[]);
  const normal=chrome.runtime.connectNative;
  chrome.runtime.connectNative=()=>{throw Error('not installed')};
  assert.equal((await ask(message,sender)).ok,true);
  assert.deepEqual(fallback,[url]);
  chrome.runtime.connectNative=normal;
  listeners.download({...download(101),byExtensionId:'self'});
  await settle();
  assert.equal(calls.sent.length,start+1);
  await ask({type:'setConsent',allowed:false},welcome);
  await ask(message,sender);
  assert.equal(calls.sent.length,start+1);
});
test('real content script hands off trusted clicks once and replays only when unreachable', async () => {
  await ask({ type: 'setConsent', allowed: true }, welcome);
  const sender = { ...script, frameId: 0, documentId: 'doc-7' };
  const url = 'https://cdn.test/ubuntu-arm64.iso?mirror=1';
  let click, changed, message, offline = false;
  let prevented = 0, replayed = 0;
  const win = { addEventListener(name, fn, capture) {
    if (name === 'click' && !capture) click = fn;
  } };
  win.top = win;
  class Anchor {
    href = url;
    isConnected = true;
    target = '';
    relList = { contains: () => false };
    hasAttribute(name) { return this.attributes?.includes(name) ?? false; }
    closest(selector) { return selector === 'form' && this.inForm ? {} : null; }
    cloneNode() { return { click() { replayed++; } }; }
  }
  const context = {
    window: win, document: { readyState: 'loading', addEventListener() {} },
    HTMLAnchorElement: Anchor, location: new URL(page.url), URL, crypto: webcrypto,
    chrome: {
      runtime: { id: 'self', sendMessage(m) {
        if (m.type === 'directClick') message = m;
        if (offline) throw Error('unreachable');
        return ask(m, sender);
      } },
      storage: { onChanged: { addListener(fn) { changed = fn; } } },
    },
  };
  runInNewContext(readFileSync(new URL('../content/content.js', import.meta.url), 'utf8'), context);
  let consumed;
  chrome.scripting.executeScript = async ({ args }) => {
    consumed = context.__sluiceTakeClick(args[0]);
    return [{ result: consumed }];
  };
  const event = {
    isTrusted: true, cancelable: true, button: 0, composedPath: () => [new Anchor()],
    preventDefault() { prevented++; },
  };
  await settle();
  const start = calls.sent.length;
  for (const anchor of [
    { attributes: ['download'], download: '' },
    { inForm: true },
    { attributes: ['data-method'], dataset: { method: 'post' } },
    { href: 'blob:https://site.test/file.iso' },
    { href: 'data:application/octet-stream,bytes' },
  ]) {
    const link = Object.assign(new Anchor(), anchor);
    const result = await click({ ...event, composedPath: () => [link] });
    assert.equal(result, undefined);
  }
  assert.deepEqual([prevented, replayed, calls.sent.length], [0, 0, start]);
  for (const patch of [{ altKey: true }, { ctrlKey: true }, { button: 1 }, { isTrusted: false },
    { defaultPrevented: true }, { composedPath: () => [Object.assign(new Anchor(), { href: page.url })] }]) {
    await click({ ...event, ...patch });
  }
  assert.equal(prevented, 0);
  await click(event);
  assert.equal(consumed.url, url);
  assert.deepEqual(Object.keys(message).sort(), ['ticket', 'type']);
  assert.equal(context.__sluiceTakeClick(message.ticket), null);
  assert.equal(calls.sent.length, start + 1);
  assert.equal(calls.sent.at(-1).capture.request.url, url);
  assert.deepEqual([prevented, replayed], [1, 0]);
  offline = true;
  await click(event);
  assert.deepEqual([prevented, replayed], [2, 1]);
  await ask({ type: 'setConsent', allowed: false }, welcome);
  changed({ consent: {} }, 'local');
  await click(event);
  assert.deepEqual([prevented, replayed], [2, 1]);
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
  listeners.updated(7, { url: page.url });
  await settle();
  assert.equal((await ask({ type: 'getState' }, script)).entries.length, 0);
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

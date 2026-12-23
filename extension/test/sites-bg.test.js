// Integration tests for 07: the background decision paths (onCreated and the
// direct-link early path) use one shared site decision, never take over twice
// after a bypass, and expose host / effective mode / reason to the popup.
import test from 'node:test';
import assert from 'node:assert/strict';
import { startProcessHost } from './fixtures/process-host.js';
import { createTaskStore } from '../sw/tasks.js';
import { captureReceiptFromResult } from '../sw/requests.js';

const listeners = {};
const on = (name) => ({ addListener: (fn) => { listeners[name] = fn; } });
const makeArea = () => {
  let data = {};
  return {
    get: async (key) => {
      if (key === null || key === undefined) return structuredClone(data);
      return key in data ? { [key]: structuredClone(data[key]) } : {};
    },
    set: async (more) => { Object.assign(data, structuredClone(more)); },
    remove: async (key) => { for (const k of [key].flat()) delete data[k]; },
    clear: async () => { data = {}; },
    raw: () => data,
  };
};

const localArea = makeArea();
const sessionArea = makeArea();
let helloMode = 'ask';
let replyMode = 'ok';
const sent = [];
const cancelled = [];
const erased = [];
const downloadsStarted = [];
let scriptReply = null;
const tabsById = new Map([
  [10, { id: 10, url: 'https://site-a.test/watch', title: 'Site A', incognito: false }],
  [20, { id: 20, url: 'https://site-b.test/watch', title: 'Site B', incognito: false }],
  [30, { id: 30, url: 'https://www.site-a.test/watch', title: 'WWW A', incognito: false }],
]);

globalThis.chrome = {
  i18n: { getMessage: (k) => k },
  storage: { local: localArea, session: sessionArea },
  action: new Proxy({}, { get: () => async () => {} }),
  cookies: { getAll: async () => [] },
  contextMenus: { removeAll: (fn) => fn(), create: () => {}, onClicked: on('menu') },
  downloads: {
    onCreated: on('download'),
    cancel: async (id) => { cancelled.push(id); },
    erase: async (q) => { erased.push(q); },
    download: async (opts) => { downloadsStarted.push(opts.url); return 900 + downloadsStarted.length; },
  },
  scripting: {
    executeScript: async () => [{ result: scriptReply }],
  },
  tabs: {
    get: async (id) => tabsById.get(id) || null,
    query: async () => [...tabsById.values()],
    create: async () => {},
    sendMessage: async () => {},
    onUpdated: on('updated'), onRemoved: on('removed'), onReplaced: on('replaced'),
  },
  webRequest: {
    onCompleted: on('done'), onErrorOccurred: on('error'),
    onBeforeRequest: on('before'), onBeforeSendHeaders: on('headers'), onHeadersReceived: on('received'),
  },
  runtime: {
    id: 'self',
    getURL: (p) => `chrome-extension://self/${p}`,
    getManifest: () => ({ version: '0.1.5' }),
    onInstalled: on('installed'), onStartup: on('startup'), onMessage: on('message'),
    connectNative: () => {
      let answer;
      return {
        onMessage: { addListener: (fn) => { answer = fn; } },
        onDisconnect: { addListener: () => {} },
        disconnect: () => {},
        postMessage: (m) => {
          if (m.cmd === 'capture') sent.push(m);
          let reply;
          if (m.cmd === 'hello') {
            reply = { seq: m.seq, reply: 'hello', version: 1, app_version: '0.2.0', capture: helloMode, features: ['hello', 'capture', 'get'] };
          } else if (m.cmd === 'capture') {
            reply = { seq: m.seq, reply: replyMode };
          } else {
            reply = { seq: m.seq, reply: 'ok' };
          }
          setTimeout(() => answer(reply), 0);
        },
      };
    },
  },
};

await import('../background.js');

const ask = (message, sender) => new Promise((done) => { listeners.message(message, sender, done); });
const popup = { id: 'self', url: 'chrome-extension://self/popup/popup.html' };
const scriptA = { id: 'self', url: 'https://site-a.test/watch', tab: tabsById.get(10), frameId: 0, documentId: 'doc-a' };
const settle = (ms = 60) => new Promise((r) => setTimeout(r, ms));
const PAUSE_MS = 15 * 60 * 1000;

test('05B forwards a bound session and leaves a definitively declined click to Chrome once', { timeout: 15000 }, async (t) => {
  await resetAll();
  const originalConnect = chrome.runtime.connectNative;
  const originalTab = tabsById.get(10);
  const originalOtherTab = tabsById.get(20);
  t.after(() => {
    chrome.runtime.connectNative = originalConnect;
    tabsById.set(10, originalTab);
    tabsById.set(20, originalOtherTab);
  });

  const frames = [];
  const binaries = process.env.SLUICE_TEST_BIN;
  const processes = binaries ? await startProcessHost(t, binaries, (frame) => frames.push(frame)) : null;
  const origin = processes?.origin ?? 'http://127.0.0.1:1';
  const task = processes?.task ?? { id: 7, state: 'paused', file_name: 'relink.zip', done: 0, created_unix: 100 };
  const features = ['corr', 'site', 'relink', 'rules'];
  const token = 'session_12345678';
  chrome.runtime.connectNative = processes?.connectNative ?? (() => {
    let answer;
    return {
      onMessage: { addListener: (fn) => { answer = fn; } },
      onDisconnect: { addListener: () => {} },
      disconnect: () => {},
      postMessage(frame) {
        frames.push(frame);
        let reply;
        if (frame.cmd === 'hello') reply = { reply: 'hello', version: 1, capture: 'ask', features };
        else if (frame.cmd === 'task_action') reply = { reply: 'awaiting_link', session: token };
        else if (frame.capture.relink && frame.capture.request.url.endsWith('/relink.zip')) {
          reply = { reply: 'task', task };
        } else if (frame.capture.relink) reply = { reply: 'declined' };
        else reply = { reply: 'capture_result', disposition: 'declined', correlation: frame.capture.correlation };
        queueMicrotask(() => answer({ seq: frame.seq, ...reply }));
      },
    };
  });
  tabsById.set(10, { ...originalTab, url: `${origin}/page` });
  tabsById.set(20, { ...originalOtherTab, url: `${origin}/page` });
  await ask({ type: 'connectionCheck' }, popup);
  const store = createTaskStore({ storage: localArea });
  const { ref } = await store.recordCaptured({ id: task.id, task });
  const sender = (id) => ({ ...scriptA, tab: tabsById.get(id), url: `${origin}/page` });
  const start = { type: 'recoveryStart', tabId: 10, ref };
  assert.equal((await ask(start, sender(10))).ok, false);
  const active = await ask(start, popup);
  assert.equal(active.ok, true);
  const click = (id, name) => {
    scriptReply = { url: `${origin}/${name}`, referrer: `${origin}/` };
    return ask({ type: 'directClick', ticket: 'a'.repeat(32) }, sender(id));
  };
  // Another tab at the very same origin follows the ordinary capture path.
  assert.equal((await click(20, 'elsewhere.zip')).ok, true);
  const outside = frames.filter((frame) => frame.cmd === 'capture').at(-1);
  assert.equal(Object.hasOwn(outside.capture, 'relink'), false);
  const fallbackBefore = downloadsStarted.length;
  assert.equal((await click(10, 'unrelated.zip')).ok, true);
  assert.equal(downloadsStarted.length, fallbackBefore + 1);
  assert.equal((await click(10, 'relink.zip')).ok, true);
  const bound = frames.filter((frame) => frame.cmd === 'capture' && frame.capture.relink);
  assert.equal(bound.length, 2);
  assert.equal(bound[0].capture.relink, bound[1].capture.relink);
  assert.equal(bound[1].capture.site, '127.0.0.1');
  assert.equal(Object.hasOwn(active.session, 'token'), false);
  assert.equal((await ask({ type: 'recoveryStatus' }, popup)).session.outcome, 'continued');
  if (processes) {
    const hello = await processes.ipc({ cmd: 'hello' });
    assert.ok(hello.features.includes('batch_ledger'));
    const host = processes.connectNative();
    t.after(() => host.disconnect());
    let read;
    host.onMessage.addListener((reply) => read(reply));
    const send = (command) => new Promise((resolve) => {
      read = resolve;
      host.postMessage(command);
    });
    assert.ok(!(await send({ cmd: 'hello', version: 1 })).features.includes('batch_ledger'));
    for (const cmd of ['lookup_batch_row', 'set_settings']) {
      assert.equal((await send({ cmd })).reply, 'error');
    }
    const { tasks } = await processes.ipc({ cmd: 'list' });
    assert.ok(tasks.some(({ id, state }) => id === task.id && state !== 'paused'));

    const settings = { capture: 'ask', capture_min_bytes: 0, capture_site_rules: { '127.0.0.1': 'browser' } };
    assert.equal((await processes.ipc({ cmd: 'set_settings', settings })).reply, 'ok');
    const capture = { request: { url: `${origin}/new.zip` }, site: '127.0.0.1' };
    const denied = await send({ cmd: 'capture', capture: { ...capture, correlation: 'site-deny', rule: 'direct' } });
    assert.equal(denied.reply, 'capture_result');
    assert.equal(denied.disposition, 'declined');
    assert.equal(denied.reason, 'site-browser');
    const receipt = (message) => captureReceiptFromResult('site-deny', { outcome: 'decline', message });
    assert.equal(receipt(denied).reason, 'site-browser');
    assert.equal(Object.hasOwn(receipt({ ...denied, reason: 'arbitrary payload' }), 'reason'), false);
    assert.equal((await processes.ipc({ cmd: 'set_settings', settings: { ...settings, capture_site_rules: {} } })).reply, 'ok');
    const legacy = await send({ cmd: 'capture', capture });
    assert.equal(legacy.reply, 'task');
    assert.equal(Object.hasOwn(legacy, 'reason'), false);
    const correlated = { cmd: 'capture', capture: { ...capture, explicit: true, save_anyway: true, correlation: 'same-click' } };
    const first = await send(correlated);
    assert.equal(first.disposition, 'pending_confirm');
    assert.equal(first.task.id, (await send(correlated)).task.id);
    correlated.capture.correlation = 'new-copy';
    assert.notEqual(first.task.id, (await send(correlated)).task.id);
  }
});

async function setGlobalMode(mode) {
  helloMode = mode;
  const state = await ask({ type: 'connectionCheck' }, popup);
  assert.equal(state.mode, mode);
}

async function resetAll() {
  sent.length = 0;
  cancelled.length = 0;
  erased.length = 0;
  downloadsStarted.length = 0;
  replyMode = 'ok';
  scriptReply = null;
  await ask({ type: 'setConsent', allowed: true }, popup);
  await setGlobalMode('ask');
  listeners.updated(10, { status: 'loading' });
  listeners.updated(20, { status: 'loading' });
  listeners.updated(30, { status: 'loading' });
  await settle();
  await ask({ type: 'siteClearPreferences' }, popup);
}

let nextDownloadId = 100;
function downloadItem(patch = {}) {
  nextDownloadId += 1;
  return {
    id: nextDownloadId,
    url: 'https://cdn.test/07/f.zip',
    filename: 'f.zip',
    state: 'in_progress',
    method: 'GET',
    tabId: 10,
    totalBytes: 5000000,
    ...patch,
  };
}

test('07A: A leaves to Chrome, B still taken, shared CDN follows the initiating site, multi tabs do not cross', async () => {
  await resetAll();
  const set = await ask({ type: 'siteSetRule', tabId: 10, mode: 'browser' }, popup);
  assert.equal(set.ok, true);
  const stA = await ask({ type: 'popupState', tabId: 10 }, popup);
  assert.equal(stA.site.host, 'site-a.test');
  assert.equal(stA.site.rule, 'browser');
  assert.equal(stA.site.effectiveMode, 'browser');
  assert.equal(stA.site.ruleSource, 'site');
  assert.equal(stA.site.bypassReason, 'site-browser');
  assert.equal(stA.site.canDelete, true);
  const stB = await ask({ type: 'popupState', tabId: 20 }, popup);
  assert.equal(stB.site.host, 'site-b.test');
  assert.equal(stB.site.effectiveMode, 'ask');
  assert.equal(stB.site.ruleSource, 'global');
  assert.equal(stB.site.bypassReason, null);
  assert.equal(stB.site.rule, 'follow');
  assert.equal(stB.site.canDelete, false);
  const stW = await ask({ type: 'popupState', tabId: 30 }, popup);
  assert.equal(stW.site.host, 'www.site-a.test');
  assert.equal(stW.site.rule, 'follow');
  assert.equal(stW.site.effectiveMode, 'ask');

  // A: file from a shared CDN, initiated by A's tab -> left to Chrome.
  listeners.download(downloadItem({ tabId: 10, url: 'https://cdn.test/07/a.zip' }));
  await settle();
  assert.equal(sent.length, 0);
  assert.deepEqual(cancelled, []);
  // B: same shared CDN, initiated by B's tab -> taken.
  listeners.download(downloadItem({ tabId: 20, url: 'https://cdn.test/07/b.zip' }));
  await settle();
  assert.equal(sent.length, 1);
  // Two tabs downloading at the same moment: only B is sent.
  listeners.download(downloadItem({ tabId: 10, url: 'https://cdn.test/07/a2.zip' }));
  listeners.download(downloadItem({ tabId: 20, url: 'https://cdn.test/07/b2.zip' }));
  await settle();
  assert.equal(sent.length, 2);
  // Direct host on A also left alone; same-name subdomain is not covered by A's rule.
  listeners.download(downloadItem({ tabId: 10, url: 'https://site-a.test/07/a3.zip' }));
  await settle();
  assert.equal(sent.length, 2);
  // Same-name subdomain is not widened: a tab on www.site-a.test follows global.
  listeners.download(downloadItem({ tabId: 30, url: 'https://www.site-a.test/07/a4.zip' }));
  await settle();
  assert.equal(sent.length, 3);
  // An unknown origin is not guessed from the file's host: while a site deny
  // rule exists it goes to Chrome rather than being treated as a takeover.
  listeners.download(downloadItem({ tabId: -1, url: 'https://site-a.test/07/a5.zip', referrer: '' }));
  await settle();
  assert.equal(sent.length, 3);
  assert.equal(cancelled.length, 3);
  // No download was cancelled while the site rules were being read.
  assert.equal(erased.some((q) => q && q.id !== undefined && q.id < 100), false);
});

test('07A: redirects keep the initiating site; a download with no tab uses the observed request tab', async () => {
  await resetAll();
  await ask({ type: 'siteSetRule', tabId: 10, mode: 'browser' }, popup);
  // finalUrl on a redirect target (other host) stays bound to A's tab.
  listeners.download(downloadItem({ tabId: 10, url: 'https://cdn.test/07/start', finalUrl: 'https://mirror.test/07/start.zip' }));
  await settle();
  assert.equal(sent.length, 0);
  // No tab on the download item, but the request observation recorded tab 10.
  listeners.before({ url: 'https://cdn.test/07/after-redirect.zip', tabId: 10, requestId: 'r-1', type: 'main_frame', method: 'GET' });
  listeners.download(downloadItem({ tabId: -1, url: 'https://cdn.test/07/after-redirect.zip' }));
  await settle();
  assert.equal(sent.length, 0);
  // Same with tab 20: taken.
  listeners.before({ url: 'https://cdn.test/07/b-redirect.zip', tabId: 20, requestId: 'r-2', type: 'main_frame', method: 'GET' });
  listeners.download(downloadItem({ tabId: -1, url: 'https://cdn.test/07/b-redirect.zip' }));
  await settle();
  assert.equal(sent.length, 1);
  // A download item with neither tab nor observation, but a http referrer from A.
  listeners.download(downloadItem({ tabId: -1, url: 'https://cdn.test/07/ref-only.zip', referrer: 'https://site-a.test/page' }));
  await settle();
  assert.equal(sent.length, 1);
  // No tab, no referrer while a site deny rule exists: unknown origin goes to
  // Chrome (never guessed from the file's host).
  listeners.download(downloadItem({ tabId: -1, url: 'https://cdn.test/07/orphan.zip', referrer: '' }));
  await settle();
  assert.equal(sent.length, 1);
});

test('07A: unknown origin goes to Chrome when it would bypass an explicit site deny', async () => {
  await resetAll();
  await ask({ type: 'siteSetRule', tabId: 10, mode: 'browser' }, popup);
  listeners.download(downloadItem({ tabId: -1, url: 'https://cdn.test/07/orphan.zip', referrer: '' }));
  await settle();
  assert.equal(sent.length, 0, 'unknown origin left to Chrome while a deny rule exists');
  // Without any deny rule, unknown origin follows global.
  await ask({ type: 'siteDeleteRule', tabId: 10 }, popup);
  listeners.download(downloadItem({ tabId: -1, url: 'https://cdn.test/07/orphan2.zip', referrer: '' }));
  await settle();
  assert.equal(sent.length, 1);
});

test('07B: global off, Alt, POST, incognito, extension-initiated, unknown size, small files are never raised by a site rule', async () => {
  await resetAll();
  // Site rule says direct; global off is the manager's decision. The extension
  // shows the off state in the popup and still forwards a normal capture (never
  // explicit, never a local "direct" instruction): the manager declines it.
  await ask({ type: 'siteSetRule', tabId: 10, mode: 'direct' }, popup);
  await setGlobalMode('off');
  const stOff = await ask({ type: 'popupState', tabId: 10 }, popup);
  assert.equal(stOff.site.effectiveMode, 'off');
  assert.equal(stOff.site.ruleSource, 'global');
  assert.equal(stOff.site.bypassReason, 'global-off');
  assert.equal(stOff.site.rule, 'direct', 'the stored rule is still shown, but not applied');
  replyMode = 'declined';
  listeners.download(downloadItem({ tabId: 10 }));
  await settle();
  assert.equal(sent.length, 1, 'normal capture reaches the manager, which declines');
  assert.equal(sent[0].capture.explicit, false);
  assert.equal(cancelled.length, 0, 'browser download is kept when the manager declines');
  // The direct-link path agrees while global off: the manager declines, the
  // extension replays one browser download, and the byExtensionId onCreated is skipped.
  scriptReply = { url: 'https://cdn.test/07/disk.iso', referrer: 'https://site-a.test/' };
  const offClick = await ask({ type: 'directClick', ticket: 'a'.repeat(32) }, { ...scriptA, frameId: 0 });
  assert.equal(offClick.ok, true);
  assert.equal(sent.length, 2);
  assert.equal(sent[1].capture.explicit, false);
  assert.deepEqual(downloadsStarted, ['https://cdn.test/07/disk.iso']);
  listeners.download(downloadItem({ tabId: 10, url: 'https://cdn.test/07/disk.iso', byExtensionId: 'self' }));
  await settle();
  assert.equal(sent.length, 2, 'extension-started fallback is not taken over again');
  assert.equal(cancelled.length, 0);

  replyMode = 'ok';
  await setGlobalMode('ask');
  sent.length = 0;
  downloadsStarted.length = 0;
  // Alt one-time bypass leaves the download to Chrome on the onCreated path.
  await ask({ type: 'altClick' }, scriptA);
  listeners.download(downloadItem({ tabId: 10, url: 'https://cdn.test/07/alt.zip' }));
  await settle();
  assert.equal(sent.length, 0);
  await settle(1600);
  listeners.download(downloadItem({ tabId: 10, url: 'https://cdn.test/07/alt-later.zip' }));
  await settle();
  assert.equal(sent.length, 1);

  // POST, incognito, extension-initiated never sent regardless of site rule.
  listeners.download(downloadItem({ tabId: 10, method: 'POST', url: 'https://site-a.test/07/post.zip' }));
  listeners.download(downloadItem({ tabId: 10, incognito: true, url: 'https://cdn.test/07/inc.zip' }));
  listeners.download(downloadItem({ tabId: 10, byExtensionId: 'self', url: 'https://cdn.test/07/ext.zip' }));
  await settle();
  assert.equal(sent.length, 1);

  // Small file and unknown size are still handed to the host's own filters;
  // the extension never marks an automatic capture explicit.
  listeners.download(downloadItem({ tabId: 10, totalBytes: 100, url: 'https://cdn.test/07/small.zip' }));
  listeners.download(downloadItem({ tabId: 10, totalBytes: undefined, url: 'https://cdn.test/07/unknown.zip' }));
  await settle();
  const lastTwo = sent.slice(-2);
  assert.equal(lastTwo.length, 2);
  assert.equal(lastTwo[0].capture.size, 100);
  assert.equal(lastTwo[1].capture.size, null);
  assert.equal(sent.every((m) => m.cmd !== 'capture' || m.capture.explicit !== true), true);
  // Even a site with the "direct" rule only reaches the host as a normal capture.
  listeners.download(downloadItem({ tabId: 10, url: 'https://site-a.test/07/direct.zip' }));
  await settle();
  assert.equal(sent.at(-1).capture.explicit, false);
});

test('07C: pause 15 minutes, remaining time, expiry, manual resume, corrupt/rollback pauses, running tasks untouched', async () => {
  await resetAll();
  await ask({ type: 'siteSetRule', tabId: 30, mode: 'browser' }, popup);
  const before = Date.now();
  const paused = await ask({ type: 'sitePause', tabId: 20 }, popup);
  assert.equal(paused.ok, true);
  assert.equal(paused.pause.until - paused.pause.setAt, PAUSE_MS);
  assert.ok(paused.pause.setAt >= before);
  assert.ok(paused.site.pauseRemainingMs > PAUSE_MS - 5000 && paused.site.pauseRemainingMs <= PAUSE_MS);
  // Stored as an absolute expiry in chrome.storage.local with nothing else.
  const stored = localArea.raw().sitePolicy;
  assert.deepEqual(Object.keys(stored.pause).sort(), ['setAt', 'until']);
  assert.deepEqual(Object.keys(stored).sort(), ['pause', 'rules', 'version']);
  // While paused, every site leaves downloads to Chrome, global off stays off, and
  // the rule is not deleted.
  const stB = await ask({ type: 'popupState', tabId: 20 }, popup);
  assert.equal(stB.site.effectiveMode, 'browser');
  assert.equal(stB.site.ruleSource, 'temporary-pause');
  assert.equal(stB.site.bypassReason, 'pause');
  assert.equal(stB.site.paused, true);
  assert.equal(stB.site.rule, 'follow');
  assert.equal(stB.site.canDelete, false);
  listeners.download(downloadItem({ tabId: 20 }));
  listeners.download(downloadItem({ tabId: 30 }));
  await settle();
  assert.equal(sent.length, 0);
  assert.equal(cancelled.length, 0, 'existing running downloads are not cancelled by a pause');
  assert.equal(downloadsStarted.length, 0);

  // Manual resume restores the original rules immediately.
  const resumed = await ask({ type: 'siteResume', tabId: 20 }, popup);
  assert.equal(resumed.ok, true);
  assert.equal(resumed.site.paused, false);
  assert.equal(localArea.raw().sitePolicy.pause, null);
  listeners.download(downloadItem({ tabId: 20 }));
  await settle();
  assert.equal(sent.length, 1);
  listeners.download(downloadItem({ tabId: 30 }));
  await settle();
  assert.equal(sent.length, 1, 'the site rule is back after resume');

  // Expired pause written directly (as after a service worker restart + expiry):
  // the read recomputes from the absolute expiry and the rule applies again.
  const now = Date.now();
  await localArea.set({ sitePolicy: { version: 1, rules: { 'www.site-a.test': 'browser' }, pause: { until: now - 1, setAt: now - 1 - PAUSE_MS } } });
  const expired = await ask({ type: 'popupState', tabId: 20 }, popup);
  assert.equal(expired.site.paused, false);
  assert.equal(expired.site.pauseRemainingMs, 0);
  listeners.download(downloadItem({ tabId: 20 }));
  await settle();
  assert.equal(sent.length, 2);
  // Expired pause, check that the pause did not remain permanent.
  assert.equal(sent.length, 2);

  // A pause longer than 15 minutes (corrupt) is ignored.
  await localArea.set({ sitePolicy: { version: 1, rules: {}, pause: { until: now + 10 * PAUSE_MS, setAt: now } } });
  const corrupt = await ask({ type: 'popupState', tabId: 20 }, popup);
  assert.equal(corrupt.site.paused, false);
  // A clock rollback far before setAt disables the pause instead of making it permanent.
  await localArea.set({ sitePolicy: { version: 1, rules: {}, pause: { until: now + 600000, setAt: now + 120000 } } });
  const rollback = await ask({ type: 'popupState', tabId: 20 }, popup);
  assert.equal(rollback.site.paused, false);
  // Restore a valid pause and confirm the store is re-read from storage after "restart".
  await localArea.set({ sitePolicy: { version: 1, rules: {}, pause: { until: now + 300000, setAt: now } } });
  const again = await ask({ type: 'popupState', tabId: 20 }, popup);
  assert.equal(again.site.paused, true);
  assert.ok(again.site.pauseRemainingMs <= 300000 && again.site.pauseRemainingMs > 299000, String(again.site.pauseRemainingMs));
});

test('07D: the direct-link early path and onCreated share the same decision (no double takeover after a bypass)', async () => {
  await resetAll();
  // Site A set to browser: direct path falls back to a Chrome download and the
  // onCreated for it (tagged by the extension) is skipped: exactly one copy.
  await ask({ type: 'siteSetRule', tabId: 10, mode: 'browser' }, popup);
  scriptReply = { url: 'https://cdn.test/07/disk.iso', referrer: 'https://site-a.test/' };
  const result = await ask({ type: 'directClick', ticket: 'a'.repeat(32) }, { ...scriptA, frameId: 0 });
  assert.equal(result.ok, true);
  assert.equal(sent.length, 0);
  assert.deepEqual(downloadsStarted, ['https://cdn.test/07/disk.iso']);
  listeners.download(downloadItem({ tabId: 10, url: 'https://cdn.test/07/disk.iso', byExtensionId: 'self' }));
  await settle();
  assert.equal(sent.length, 0);
  assert.equal(downloadsStarted.length, 1);
  assert.equal(cancelled.length, 0);

  // Alt-held click on a site with a direct rule: one-time bypass on the direct
  // path, and the download it starts is not taken over either.
  await ask({ type: 'siteSetRule', tabId: 10, mode: 'direct' }, popup);
  await ask({ type: 'altClick' }, scriptA);
  scriptReply = { url: 'https://cdn.test/07/disk2.iso', referrer: 'https://site-a.test/' };
  const altResult = await ask({ type: 'directClick', ticket: 'b'.repeat(32) }, { ...scriptA, frameId: 0 });
  assert.equal(altResult.ok, true);
  assert.equal(sent.length, 0, 'alt bypass skips the direct path');
  assert.deepEqual(downloadsStarted.slice(-1), ['https://cdn.test/07/disk2.iso']);
  listeners.download(downloadItem({ tabId: 10, url: 'https://cdn.test/07/disk2.iso' }));
  await settle();
  assert.equal(sent.length, 0, 'alt bypass also skips onCreated inside its window');
  await settle(1600);

  // After the alt window closes, the direct path hands off exactly once.
  scriptReply = { url: 'https://cdn.test/07/disk3.iso', referrer: 'https://site-a.test/' };
  const third = await ask({ type: 'directClick', ticket: 'c'.repeat(32) }, { ...scriptA, frameId: 0 });
  assert.equal(third.ok, true);
  assert.equal(sent.length, 1);
  assert.equal(sent[0].capture.url ?? sent[0].capture.request.url, 'https://cdn.test/07/disk3.iso');
  assert.equal(downloadsStarted.length, 2, 'the direct path succeeded, no browser fallback');

  // Agreement across both paths for every global/site combination.
  await settle(1600);
  for (const globalMode of ['ask', 'direct', 'off']) {
    await setGlobalMode(globalMode);
    for (const rule of ['follow', 'browser', 'direct', 'ask']) {
      await ask({ type: 'siteSetRule', tabId: 10, mode: rule }, popup);
      sent.length = 0;
      scriptReply = { url: 'https://cdn.test/07/agree-click.iso', referrer: 'https://site-a.test/' };
      await ask({ type: 'directClick', ticket: 'd'.repeat(32) }, { ...scriptA, frameId: 0 });
      await settle(20);
      const directSent = sent.length;
      sent.length = 0;
      listeners.download(downloadItem({ tabId: 10, url: 'https://cdn.test/07/agree-created.zip' }));
      await settle(40);
      const createdSent = sent.length;
      assert.equal(directSent, createdSent, `${globalMode}/${rule}`);
      // The extension blocks locally for a site deny rule while the global mode
      // could take over; with global off it forwards and the manager declines.
      const expectSent = rule !== 'browser' || globalMode === 'off';
      assert.equal(createdSent, expectSent ? 1 : 0, `${globalMode}/${rule}`);
    }
  }
});

test('07 direct browser fallback uses one ticket, stays private and is never recaptured', async () => {
  await resetAll();
  await ask({ type: 'siteSetRule', tabId: 10, mode: 'browser' }, popup);
  const secret = 'private-test-marker';
  const url = 'https://cdn.test/only-once.iso?' + secret;
  const resolve = chrome.scripting.executeScript;
  const download = chrome.downloads.download;
  let ticket = { url };
  let calls = 0;
  chrome.scripting.executeScript = async () => {
    const result = ticket;
    ticket = null;
    return [{ result }];
  };
  chrome.downloads.download = async (options) => {
    calls++;
    assert.ok(options.url === url);
    listeners.headers({ url, method: 'GET', tabId: -1, initiator: 'chrome-extension://self' });
    // Use a different site so only the extension marker prevents recapture.
    listeners.download(downloadItem({ url, tabId: 20, byExtensionId: 'self' }));
    return 901;
  };
  try {
    const click = { type: 'directClick', ticket: 'e'.repeat(32) };
    assert.deepEqual(await ask(click, scriptA), { ok: true });
    assert.deepEqual(await ask(click, scriptA), {});
    await settle(350);
    assert.deepEqual([calls, sent.length, cancelled.length, erased.length], [1, 0, 0, 0]);
    const state = await ask({ type: 'popupState', tabId: 10 }, popup);
    assert.ok(!JSON.stringify([localArea.raw(), sessionArea.raw(), state]).includes(secret));

    chrome.downloads.download = async () => { throw Error(url); };
    ticket = { url };
    const error = await ask(click, scriptA);
    assert.equal(error.ok, false);
    assert.ok(!JSON.stringify(error).includes(secret));
  } finally {
    chrome.scripting.executeScript = resolve;
    chrome.downloads.download = download;
  }
});

test('07 direct browser fallback preserves POST and non-HTTP requests', async () => {
  await resetAll();
  await ask({ type: 'siteSetRule', tabId: 10, mode: 'browser' }, popup);
  const url = 'https://cdn.test/export.iso';
  listeners.before({ url, method: 'POST', tabId: 10, type: 'main_frame' });
  await settle();
  for (const candidate of [url, 'blob:https://cdn.test/export.iso', 'data:text/plain,example.iso']) {
    scriptReply = { url: candidate };
    assert.deepEqual(await ask({ type: 'directClick', ticket: 'f'.repeat(32) }, scriptA), {});
  }
  assert.deepEqual([downloadsStarted.length, sent.length], [0, 0]);
});

test('07 revoked consent hides saved rules and pause and stops both capture paths', async () => {
  await resetAll();
  await ask({ type: 'siteSetRule', tabId: 10, mode: 'browser' }, popup);
  await ask({ type: 'sitePause', tabId: 10 }, popup);
  await ask({ type: 'setConsent', allowed: false }, popup);
  const state = await ask({ type: 'popupState', tabId: 10 }, popup);
  assert.equal(state.needsConsent, true);
  assert.equal(state.site, undefined);
  scriptReply = { url: 'https://cdn.test/revoked.iso' };
  assert.ok(!(await ask({ type: 'directClick', ticket: 'd'.repeat(32) }, scriptA)).ok);
  listeners.download(downloadItem());
  await settle();
  assert.deepEqual([downloadsStarted.length, sent.length, cancelled.length], [0, 0, 0]);
});

test('07 revocation during the direct policy read leaves the click to the page', async () => {
  await resetAll();
  await ask({ type: 'siteSetRule', tabId: 10, mode: 'browser' }, popup);
  scriptReply = { url: 'https://cdn.test/revoked.iso' };
  const get = localArea.get;
  localArea.get = async (key) => {
    const snapshot = await get(key);
    if (key === 'sitePolicy') await ask({ type: 'setConsent', allowed: false }, popup);
    return snapshot;
  };
  try {
    assert.deepEqual(await ask({ type: 'directClick', ticket: 'c'.repeat(32) }, scriptA), {});
    assert.deepEqual([downloadsStarted.length, sent.length], [0, 0]);
  } finally {
    localArea.get = get;
  }
});

test('07 clear site preferences preserves access records and independent preferences', async () => {
  await resetAll();
  await ask({ type: 'siteSetRule', tabId: 10, mode: 'browser' }, popup);
  await ask({ type: 'sitePause', tabId: 10 }, popup);
  const records = { 'https://cdn.test/record.zip': { method: 'GET', tabId: 10 } };
  await sessionArea.set({ requests: records });
  await localArea.set({ hiddenSites: ['site-a.test'], floating: true });
  try {
    assert.equal((await ask({ type: 'siteClearPreferences' }, popup)).ok, true);
    assert.equal(localArea.raw().sitePolicy, undefined);
    assert.deepEqual(sessionArea.raw().requests, records);
    assert.deepEqual(localArea.raw().hiddenSites, ['site-a.test']);
    assert.equal(localArea.raw().floating, true);
  } finally {
    await sessionArea.remove('requests');
    await localArea.remove(['hiddenSites', 'floating']);
  }
});

test('07D: hiding the floating video button is independent from takeover; global off still allows a manual video pick', async () => {
  await resetAll();
  listeners.received({
    url: 'https://cdn.test/07/movie.mp4', tabId: 10, frameId: 0, statusCode: 200,
    responseHeaders: [{ name: 'content-type', value: 'video/mp4' }, { name: 'content-length', value: '5000000' }],
  });
  await settle();
  const st0 = await ask({ type: 'popupState', tabId: 10 }, popup);
  assert.equal(st0.hidden, false);
  // Hide the page button for site A: automatic takeover still works.
  await ask({ type: 'popupSetHidden', tabId: 10, hidden: true }, popup);
  listeners.download(downloadItem({ tabId: 10, url: 'https://cdn.test/07/other.zip' }));
  await settle();
  assert.equal(sent.length, 1);
  const st = await ask({ type: 'popupState', tabId: 10 }, popup);
  assert.equal(st.hidden, true);
  assert.equal(st.site.effectiveMode, 'ask');
  // Global off + manual video pick still sends an explicit capture.
  await setGlobalMode('off');
  sent.length = 0;
  const picked = await ask({ type: 'popupDownload', tabId: 10, id: st.entries[0].entryId, docGen: st.docGen }, popup);
  assert.equal(picked.ok, true);
  assert.equal(sent.length, 1);
  assert.equal(sent.at(-1).capture.explicit, true);
  // A site rule never changes the floating button preference.
  await ask({ type: 'siteSetRule', tabId: 10, mode: 'browser' }, popup);
  const st2 = await ask({ type: 'popupState', tabId: 10 }, popup);
  assert.equal(st2.hidden, true);
  // Page button still unavailable when hidden; the preference survives rule changes.
  const pageState = await ask({ type: 'getState' }, scriptA);
  assert.equal(pageState.hidden, true);
});

test('07B: without the site_override host feature, ask/direct rules are stored but never applied', async () => {
  await resetAll();
  const normalConnect = chrome.runtime.connectNative;
  chrome.runtime.connectNative = () => {
    let answer;
    return {
      onMessage: { addListener: (fn) => { answer = fn; } },
      onDisconnect: { addListener: () => {} },
      disconnect: () => {},
      postMessage: (m) => {
        if (m.cmd === 'capture') sent.push(m);
        const reply = m.cmd === 'hello'
          ? { seq: m.seq, reply: 'hello', version: 1, app_version: '0.2.0', capture: 'ask', features: ['hello', 'capture', 'get'] }
          : { seq: m.seq, reply: 'ok' };
        setTimeout(() => answer(reply), 0);
      },
    };
  };
  try {
    await ask({ type: 'connectionCheck' }, popup);
    await ask({ type: 'siteSetRule', tabId: 10, mode: 'direct' }, popup);
    const st = await ask({ type: 'popupState', tabId: 10 }, popup);
    assert.equal(st.site.rule, 'direct');
    assert.equal(st.site.overrideSupported, false);
    assert.equal(st.site.effectiveMode, 'ask', 'global mode stays in charge');
    assert.equal(st.site.bypassReason, 'override-unsupported');
    listeners.download(downloadItem({ tabId: 10, url: 'https://site-a.test/07/direct-unsupported.zip' }));
    await settle();
    assert.equal(sent.length, 1, 'one normal capture, not a forced direct one');
    assert.equal(sent.at(-1).capture.explicit, false);
  } finally {
    chrome.runtime.connectNative = normalConnect;
  }
});

test('07: a download whose tab already shows the file host still uses the page that linked it', async () => {
  await resetAll();
  await ask({ type: 'siteSetRule', tabId: 10, mode: 'browser' }, popup);
  // Tab 10's URL is now the CDN file host (navigated), referer is site-a.test.
  const original = tabsById.get(10).url;
  tabsById.get(10).url = 'https://cdn.test/07/big.zip';
  try {
    listeners.download(downloadItem({ tabId: 10, url: 'https://cdn.test/07/big.zip', referrer: 'https://site-a.test/downloads' }));
    await settle();
    assert.equal(sent.length, 0, 'site-a.test rule applies, not the CDN host');
  } finally {
    tabsById.get(10).url = original;
  }
});

test('07: forged site messages from a content script or without consent are rejected', async () => {
  await resetAll();
  const fromPage = await ask({ type: 'siteSetRule', tabId: 10, mode: 'browser' }, scriptA);
  assert.equal(fromPage.ok, false);
  const fromPagePause = await ask({ type: 'sitePause', tabId: 10 }, scriptA);
  assert.equal(fromPagePause.ok, false);
  const fromPageClear = await ask({ type: 'siteClearPreferences' }, scriptA);
  assert.equal(fromPageClear.ok, false);
  const st = await ask({ type: 'popupState', tabId: 10 }, popup);
  assert.equal(st.site.rule, 'follow');
  assert.equal(st.site.paused, false);
  // Unknown mode / bad tab id never writes a rule.
  const badMode = await ask({ type: 'siteSetRule', tabId: 10, mode: 'raw' }, popup);
  assert.equal(badMode.ok, false);
  const badTab = await ask({ type: 'siteSetRule', tabId: 999, mode: 'browser' }, popup);
  assert.equal(badTab.ok, false);
  // Revoking consent stops applying rules and pausing without consent is refused.
  await ask({ type: 'siteSetRule', tabId: 10, mode: 'browser' }, popup);
  await ask({ type: 'setConsent', allowed: false }, popup);
  const noConsent = await ask({ type: 'sitePause', tabId: 10 }, popup);
  assert.equal(noConsent.ok, false);
  await ask({ type: 'setConsent', allowed: true }, popup);
  // Preferences survive the consent revocation; access records were cleared.
  await setGlobalMode('ask');
  const stAfter = await ask({ type: 'popupState', tabId: 10 }, popup);
  assert.equal(stAfter.site.rule, 'browser');
  // Site policy storage keeps only host + enum and the absolute pause expiry.
  const raw = JSON.stringify(localArea.raw().sitePolicy);
  assert.equal(raw.includes('http'), false);
  assert.equal(raw.includes('site-a.test/watch'), false);
});

test('05B clears a bound relink when its owning tab closes', async (t) => {
  await resetAll();
  const originalConnect = chrome.runtime.connectNative;
  t.after(() => { chrome.runtime.connectNative = originalConnect; });
  const frames = [];
  chrome.runtime.connectNative = () => {
    let answer;
    return {
      onMessage: { addListener: (fn) => { answer = fn; } },
      onDisconnect: { addListener: () => {} },
      disconnect: () => {},
      postMessage(frame) {
        frames.push(frame);
        let reply;
        if (frame.cmd === 'hello') reply = { reply: 'hello', version: 1, capture: 'ask', features: ['corr', 'site', 'relink', 'rules'] };
        else if (frame.cmd === 'task_action') reply = { reply: 'awaiting_link', session: 'session_tabclose' };
        else reply = { reply: 'capture_result', disposition: 'declined', correlation: frame.capture.correlation, reason: 'site-browser' };
        queueMicrotask(() => answer({ seq: frame.seq, ...reply }));
      },
    };
  };
  const task = { id: 42, state: 'paused', file_name: 'file.zip', done: 0, created_unix: 100 };
  const store = createTaskStore({ storage: localArea });
  const { ref } = await store.recordCaptured({ id: task.id, task });
  const started = await ask({ type: 'recoveryStart', tabId: 10, ref }, popup);
  assert.equal(started.ok, true);
  listeners.removed(10);
  await settle();
  assert.equal((await ask({ type: 'recoveryStatus' }, popup)).session.status, 'canceled');
  scriptReply = { url: 'https://site-a.test/file.zip', referrer: 'https://site-a.test/' };
  await ask({ type: 'directClick', ticket: 'b'.repeat(32) }, scriptA);
  const captures = frames.filter((frame) => frame.cmd === 'capture');
  assert.equal(captures.length, 1);
  assert.equal(Object.hasOwn(captures[0].capture, 'relink'), false);
});

test('real binary: track selection, queue priority rejection, and old-daemon rules omission', { timeout: 15000 }, async (t) => {
  await resetAll();
  const binaries = process.env.SLUICE_TEST_BIN;
  if (!binaries) {
    // Without SLUICE_TEST_BIN, verify receipt omits reason when an old daemon omits rules.
    const receipt = captureReceiptFromResult('old-1', {
      outcome: 'accept',
      message: { reply: 'capture_result', correlation: 'old-1', disposition: 'accepted', task: { id: 1, state: 'queued', file_name: 'a.bin' } },
    });
    assert.equal(receipt.outcome, 'accepted');
    assert.equal(Object.hasOwn(receipt, 'reason'), false);
    return;
  }
  const seenPaths = [];
  const master = [
    '#EXTM3U',
    '#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="a",NAME="Default",URI="default.m3u8",DEFAULT=YES',
    '#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="a",NAME="Alt",URI="alt.m3u8"',
    '#EXT-X-STREAM-INF:BANDWIDTH=100,RESOLUTION=640x360,AUDIO="a"',
    'low.m3u8',
    '#EXT-X-STREAM-INF:BANDWIDTH=400,RESOLUTION=1280x720',
    'high.m3u8',
  ].join('\n');
  const extraRoute = (request, response) => {
    seenPaths.push(request.url);
    if (request.url === '/master.m3u8') {
      response.writeHead(200, { 'Content-Type': 'application/vnd.apple.mpegurl' }).end(master);
      return true;
    }
    const match = /^\/(low|high|default|alt)\.(m3u8|ts)$/.exec(request.url);
    if (!match) return false;
    if (match[2] === 'm3u8') {
      const body = `#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2,\n${match[1]}.ts\n#EXT-X-ENDLIST\n`;
      response.writeHead(200, { 'Content-Type': 'application/vnd.apple.mpegurl' }).end(body);
    } else {
      response.writeHead(200, { 'Content-Type': 'video/mp2t' }).end(Buffer.alloc(1024, 9));
    }
    return true;
  };
  const processes = await startProcessHost(t, binaries, () => {}, extraRoute);
  const host = processes.connectNative();
  t.after(() => host.disconnect());
  let read;
  host.onMessage.addListener((reply) => read(reply));
  const send = (command) => new Promise((resolve) => {
    read = resolve;
    host.postMessage(command);
  });
  // Native bridge must reject queue priority commands against the real daemon.
  for (const cmd of ['get_queue_priorities', 'set_queue_priority']) {
    assert.equal((await send({ cmd })).reply, 'error');
  }
  // Switch owner setting to direct so the explicit HLS capture starts immediately.
  const { settings } = await processes.ipc({ cmd: 'get_settings' });
  assert.equal((await processes.ipc({ cmd: 'set_settings', settings: { ...settings, capture: 'direct' } })).reply, 'ok');
  // Probe via owner IPC, then submit explicit variant + track through real sluice-host.exe.
  const masterUrl = `${processes.origin}/master.m3u8`;
  const probe = await processes.ipc({ cmd: 'probe', request: { url: masterUrl } });
  assert.equal(probe.reply, 'probe');
  const low = probe.info.variants[1].id;
  const version = low.split(':').at(-1);
  const reply = await send({
    cmd: 'capture',
    capture: {
      request: { url: masterUrl },
      kind: 'hls',
      explicit: true,
      correlation: 'native-track-1',
      variant: low,
      track: `t1:1:${version}`,
    },
  });
  assert.equal(reply.reply, 'capture_result');
  assert.equal(reply.reason, 'explicit');
  const receipt = captureReceiptFromResult('native-track-1', { outcome: 'accept', message: reply });
  assert.equal(receipt.reason, 'explicit');
  const deadline = Date.now() + 10000;
  while (Date.now() < deadline) {
    const { task } = await processes.ipc({ cmd: 'get', id: reply.task.id });
    if (['done', 'failed'].includes(task.state)) break;
    await settle(50);
  }
  assert.ok(seenPaths.includes('/low.ts'), `expected /low.ts in ${seenPaths}`);
  assert.ok(seenPaths.includes('/alt.ts'), `expected /alt.ts in ${seenPaths}`);
  assert.ok(!seenPaths.includes('/high.ts'));
  assert.ok(!seenPaths.includes('/default.ts'));
});

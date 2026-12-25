// Regression tests for read-only handshake, capability negotiation, race guards,
// consent gating and popup connection status rendering (Task 06).
import test from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const extRoot = path.resolve(here, '..');

async function loadConnection() {
  return import('../lib/connection.js');
}

async function loadPopupConnection() {
  return import('../popup/connection.js');
}

// ---------------------------------------------------------------------------
// Pure connectionState() contract and compatibility tests (06A / 06B)
// ---------------------------------------------------------------------------

test('connectionState: unauthorized before consent even if given a valid hello reply', async () => {
  const { connectionState } = await loadConnection();
  const reply = {
    seq: 1,
    reply: 'hello',
    version: 1,
    app_version: '0.2.0',
    capture: 'ask',
    features: ['hello', 'capture', 'get', 'show_window'],
  };
  const state = connectionState(reply, { consent: false, extensionVersion: '0.1.5', now: 1000 });
  assert.equal(state.status, 'unauthorized');
  assert.equal(state.appVersion, null);
  assert.equal(state.extensionVersion, '0.1.5');
  assert.equal(state.protocol, null);
  assert.equal(state.mode, null);
  assert.deepEqual(state.features, []);
  assert.equal(state.checkedAt, null);
});

test('connectionState: null or undefined after consent is unchecked with no checkedAt', async () => {
  const { connectionState } = await loadConnection();
  for (const input of [null, undefined]) {
    const state = connectionState(input, { consent: true, extensionVersion: '0.1.5', now: 2000 });
    assert.equal(state.status, 'unchecked');
    assert.equal(state.appVersion, null);
    assert.equal(state.checkedAt, null);
    assert.deepEqual(state.features, []);
  }
});

test('connectionState: new host with features maps ask/direct to ready and off to off', async () => {
  const { connectionState, hasFeature } = await loadConnection();
  for (const mode of ['ask', 'direct']) {
    const state = connectionState({
      seq: 1,
      reply: 'hello',
      version: 1,
      app_version: '0.2.0',
      capture: mode,
      features: ['hello', 'capture', 'get', 'show_window', 'summary'],
    }, { consent: true, extensionVersion: '0.1.5', now: 3000 });
    assert.equal(state.status, 'ready');
    assert.equal(state.appVersion, '0.2.0');
    assert.equal(state.extensionVersion, '0.1.5');
    assert.equal(state.protocol, 1);
    assert.equal(state.mode, mode);
    assert.deepEqual(state.features, ['hello', 'capture', 'get', 'show_window', 'summary']);
    assert.equal(state.checkedAt, 3000);
    assert.equal(hasFeature(state, 'summary'), true);
    assert.equal(hasFeature(state, 'batch'), false);
  }

  const off = connectionState({
    seq: 2,
    reply: 'hello',
    version: 1,
    app_version: '0.2.0',
    capture: 'off',
    features: ['hello', 'capture', 'get', 'show_window'],
  }, { consent: true, extensionVersion: '0.1.5', now: 4000 });
  assert.equal(off.status, 'off');
  assert.equal(off.mode, 'off');
  assert.equal(off.appVersion, '0.2.0');
  assert.equal(off.checkedAt, 4000);
  assert.equal(hasFeature(off, 'capture'), true);
  assert.equal(hasFeature(off, 'summary'), false);
});

test('connectionState: old host without features still connects with empty features', async () => {
  const { connectionState, hasFeature } = await loadConnection();
  const state = connectionState({
    seq: 1,
    reply: 'hello',
    version: 1,
    app_version: '0.1.0',
    capture: 'ask',
    capture_min_bytes: 0,
    capture_skip_ext: [],
  }, { consent: true, extensionVersion: '0.1.5', now: 5000 });
  assert.equal(state.status, 'ready');
  assert.equal(state.appVersion, '0.1.0');
  assert.equal(state.protocol, 1);
  assert.equal(state.mode, 'ask');
  assert.deepEqual(state.features, []);
  assert.equal(hasFeature(state, 'summary'), false);
  assert.equal(state.checkedAt, 5000);
});

test('connectionState: different app/ext versions with same protocol stay ready', async () => {
  const { connectionState } = await loadConnection();
  const state = connectionState({
    seq: 1,
    reply: 'hello',
    version: 1,
    app_version: '0.9.4-beta.1',
    capture: 'direct',
    features: ['hello', 'capture'],
  }, { consent: true, extensionVersion: '0.1.5', now: 6000 });
  assert.equal(state.status, 'ready');
  assert.equal(state.appVersion, '0.9.4-beta.1');
  assert.equal(state.extensionVersion, '0.1.5');
  assert.equal(state.protocol, 1);
});

test('connectionState: future unknown capture mode degrades safely without locking out', async () => {
  const { connectionState } = await loadConnection();
  const state = connectionState({
    seq: 1,
    reply: 'hello',
    version: 1,
    app_version: '0.3.0',
    capture: 'smart_future_mode',
    features: ['hello', 'capture'],
  }, { consent: true, extensionVersion: '0.1.5', now: 6500 });
  assert.equal(state.status, 'ready');
  assert.equal(state.mode, null);
});

test('connectionState: protocol mismatch on reply or error maps to incompatible', async () => {
  const { connectionState } = await loadConnection();
  const fromReply = connectionState({
    seq: 1,
    reply: 'hello',
    version: 2,
    app_version: '1.0.0',
    capture: 'ask',
  }, { consent: true, extensionVersion: '0.1.5', now: 7000 });
  assert.equal(fromReply.status, 'incompatible');
  assert.equal(fromReply.protocol, 2);
  assert.equal(fromReply.appVersion, '1.0.0');
  assert.equal(fromReply.checkedAt, 7000);

  const fromError = connectionState({
    seq: 1,
    reply: 'error',
    error: {
      kind: 'invalid_input',
      message: '无法连接：协议版本 1 不受支持，需要 2',
    },
  }, { consent: true, extensionVersion: '0.1.5', now: 7001 });
  assert.equal(fromError.status, 'incompatible');
  assert.equal(fromError.protocol, null);
  assert.equal(fromError.checkedAt, 7001);
});

test('connectionState: timeout, disconnect, daemon stopped, pipe error map to unreachable', async () => {
  const { connectionState } = await loadConnection();
  const cases = [
    [{ outcome: 'timeout' }, 'timeout'],
    [{ outcome: 'disconnect', reason: 'missing_host' }, 'missing_host'],
    [{ outcome: 'disconnect', reason: 'forbidden' }, 'forbidden'],
    [{ outcome: 'disconnect' }, 'host_exited'],
    [{ outcome: 'error' }, 'error'],
    [{ reply: 'error', error: { kind: 'not_found', message: '无法连接后台：后台没有运行' } }, 'daemon_stopped'],
    [{ reply: 'error', error: { kind: 'io', message: 'pipe busy' } }, 'pipe_unavailable'],
    [new Error('boom C:\\Users\\alice\\secret'), 'error'],
  ];
  for (const [input, expectedReason] of cases) {
    const state = connectionState(input, { consent: true, extensionVersion: '0.1.5', now: 8000 });
    assert.equal(state.status, 'unreachable');
    assert.equal(state.reason, expectedReason);
    assert.equal(state.checkedAt, 8000);
    assert.equal(JSON.stringify(state).includes('alice'), false);
    assert.equal(JSON.stringify(state).includes('secret'), false);
  }
});

test('connectionState: malformed replies never become ready and do not leak data', async () => {
  const { connectionState } = await loadConnection();
  const bad = [
    [],
    'hello',
    42,
    {},
    { reply: 'ok' },
    { reply: 'hello' },
    { reply: 'hello', version: '1', app_version: '0.2.0', capture: 'ask' },
    { reply: 'hello', version: 0, app_version: '0.2.0', capture: 'ask' },
    { reply: 'hello', version: 1, app_version: 123, capture: 'ask' },
    { reply: 'hello', version: 1, app_version: '0.2.0', capture: 123 },
    { outcome: 'invalid', message: { reply: 'bogus', url: 'https://x.test/?token=secret' } },
  ];
  for (const input of bad) {
    const state = connectionState(input, { consent: true, extensionVersion: '0.1.5', now: 9000 });
    assert.equal(state.status, 'unreachable', JSON.stringify(input));
    assert.equal(state.reason, 'malformed', JSON.stringify(input));
    assert.equal(state.checkedAt, 9000);
    assert.equal(JSON.stringify(state).includes('token=secret'), false);
  }
});

test('connectionState: sanitizes untrusted version and features fields', async () => {
  const { connectionState } = await loadConnection();
  const state = connectionState({
    seq: 1,
    reply: 'hello',
    version: 1,
    app_version: '0.2.0?cookie=sid=1\n<script>',
    capture: 'ask',
    features: ['hello', 'hello', 'summary', 'BAD FEATURE!', 'https://evil.test/?a=1', 42, 'get'],
  }, { consent: true, extensionVersion: '0.1.5', now: 9500 });
  assert.equal(state.status, 'ready');
  assert.equal(state.appVersion, null);
  assert.deepEqual(state.features, ['hello', 'summary', 'get']);
});

test('createCheckTracker: rejects late reply from earlier check and consent revoke race', async () => {
  const { createCheckTracker } = await loadConnection();
  const tracker = createCheckTracker();

  assert.equal(tracker.current().status, 'unauthorized');
  assert.equal(tracker.beginCheck({ consent: false, extensionVersion: '0.1.5' }), null);

  tracker.setConsent(true, { extensionVersion: '0.1.5' });
  assert.equal(tracker.current().status, 'unchecked');

  // Check #1 starts, then check #2 starts and fails with unreachable.
  // Late ready reply from #1 must NOT overwrite #2.
  const t1 = tracker.beginCheck({ consent: true, extensionVersion: '0.1.5' });
  const t2 = tracker.beginCheck({ consent: true, extensionVersion: '0.1.5' });
  const r2 = tracker.applyResult(t2, { outcome: 'timeout' }, { consent: true, extensionVersion: '0.1.5', now: 200 });
  assert.equal(r2.applied, true);
  assert.equal(r2.state.status, 'unreachable');

  const r1 = tracker.applyResult(t1, {
    reply: 'hello', version: 1, app_version: '0.2.0', capture: 'ask', features: ['hello'],
  }, { consent: true, extensionVersion: '0.1.5', now: 250 });
  assert.equal(r1.applied, false);
  assert.equal(tracker.current().status, 'unreachable');
  assert.equal(tracker.current().checkedAt, 200);

  // Check #3 starts, user revokes and re-enables consent, then #3 replies ready.
  const t3 = tracker.beginCheck({ consent: true, extensionVersion: '0.1.5' });
  tracker.setConsent(false, { extensionVersion: '0.1.5' });
  assert.equal(tracker.current().status, 'unauthorized');
  tracker.setConsent(true, { extensionVersion: '0.1.5' });
  assert.equal(tracker.current().status, 'unchecked');
  const r3 = tracker.applyResult(t3, {
    reply: 'hello', version: 1, app_version: '0.2.0', capture: 'ask', features: ['hello'],
  }, { consent: true, extensionVersion: '0.1.5', now: 300 });
  assert.equal(r3.applied, false);
  assert.equal(tracker.current().status, 'unchecked');
});

// ---------------------------------------------------------------------------
// Service worker integration tests (isolated node subprocess per scenario)
// ---------------------------------------------------------------------------

function runSwScenario(scenarioCode, { initialLocal = {} } = {}) {
  const bgUrl = pathToFileURL(path.join(extRoot, 'background.js')).href;
  const harness = `
    const listeners = {};
    const on = (name) => ({ addListener: (fn) => { listeners[name] = fn; } });
    const area = (seed = {}) => {
      let data = structuredClone(seed);
      return {
        get: async (key) => (key in data ? { [key]: structuredClone(data[key]) } : {}),
        set: async (more) => { Object.assign(data, structuredClone(more)); },
        remove: async (key) => { for (const k of [key].flat()) delete data[k]; },
        clear: async () => { data = {}; },
      };
    };
    const nativeCalls = [];
    const pendingReplies = [];
    let onConnect = () => {};
    globalThis.chrome = {
      i18n: { getMessage: (k) => k },
      storage: { local: area(${JSON.stringify(initialLocal)}), session: area() },
      action: new Proxy({}, { get: () => async () => {} }),
      cookies: { getAll: async () => [] },
      contextMenus: { removeAll: (fn) => fn(), create: () => {}, onClicked: on('menu') },
      downloads: { onCreated: on('download'), cancel: async () => {}, download: async () => 1 },
      tabs: { get: async () => ({ id: 1, url: 'https://site.test/a', title: 'A', incognito: false }), query: async () => [], create: async () => {}, sendMessage: async () => {}, onUpdated: on('updated'), onRemoved: on('removed'), onReplaced: on('replaced') },
      webRequest: { onCompleted: on('done'), onErrorOccurred: on('error'), onBeforeRequest: on('before'), onBeforeSendHeaders: on('headers'), onHeadersReceived: on('received') },
      runtime: {
        id: 'self',
        getURL: (p) => 'chrome-extension://self/' + p,
        getManifest: () => ({ version: '0.1.5' }),
        onInstalled: on('installed'), onStartup: on('startup'), onMessage: on('message'),
        connectNative: (name) => {
          let replyFn = () => {};
          let discFn = () => {};
          const call = { name, posted: [], answer: (msg) => replyFn(msg), disconnect: () => discFn() };
          nativeCalls.push(call);
          onConnect(call);
          return {
            onMessage: { addListener: (fn) => { replyFn = fn; } },
            onDisconnect: { addListener: (fn) => { discFn = fn; } },
            disconnect: () => {},
            postMessage: (m) => { call.posted.push(m); pendingReplies.push({ call, m }); },
          };
        },
      },
    };
    await import(${JSON.stringify(bgUrl)});
    const ask = (msg, sender) => new Promise((done) => { listeners.message(msg, sender, done); });
    const popup = { id: 'self', url: 'chrome-extension://self/popup/popup.html' };
    const page = { id: 'self', url: 'https://site.test/a', tab: { id: 1, url: 'https://site.test/a' } };
    const tick = () => new Promise((r) => setTimeout(r, 10));
    ${scenarioCode}
  `;
  const res = spawnSync(process.execPath, ['--input-type=module', '-e', harness], {
    encoding: 'utf8',
    timeout: 10000,
  });
  assert.equal(res.status, 0, res.stderr || res.stdout);
  return JSON.parse(res.stdout.trim());
}

test('service worker: does not call connectNative on startup or connectionCheck before consent', () => {
  const out = runSwScenario(`
    await tick();
    const startupCalls = nativeCalls.length;
    const status = await ask({ type: 'connectionStatus' }, popup);
    const checked = await ask({ type: 'connectionCheck' }, popup);
    console.log(JSON.stringify({ startupCalls, status, checked, totalCalls: nativeCalls.length }));
  `);
  assert.equal(out.startupCalls, 0);
  assert.equal(out.totalCalls, 0);
  assert.equal(out.status.status, 'unauthorized');
  assert.equal(out.checked.status, 'unauthorized');
});

test('service worker: rejects connectionCheck and connectionStatus from content scripts', () => {
  const out = runSwScenario(`
    await ask({ type: 'setConsent', allowed: true }, popup);
    const fromPageStatus = await ask({ type: 'connectionStatus' }, page);
    const fromPageCheck = await ask({ type: 'connectionCheck' }, page);
    console.log(JSON.stringify({ fromPageStatus, fromPageCheck, totalCalls: nativeCalls.length }));
  `);
  assert.equal(out.totalCalls, 0);
  assert.deepEqual(out.fromPageStatus, {});
  assert.deepEqual(out.fromPageCheck, {});
});

test('service worker: late reply from earlier check never overwrites newer result', () => {
  const out = runSwScenario(`
    await ask({ type: 'setConsent', allowed: true }, popup);
    const p1 = ask({ type: 'connectionCheck' }, popup);
    await tick();
    // Consent revoke invalidates p1 even before a new check begins.
    await ask({ type: 'setConsent', allowed: false }, popup);
    nativeCalls[0].answer({
      seq: pendingReplies[0].m.seq, reply: 'hello', version: 1, app_version: '0.2.0', capture: 'ask', features: ['hello']
    });
    const r1 = await p1;
    await ask({ type: 'setConsent', allowed: true }, popup);
    const p2 = ask({ type: 'connectionCheck' }, popup);
    await tick();
    nativeCalls[1].disconnect();
    const r2 = await p2;
    const after = await ask({ type: 'connectionStatus' }, popup);
    console.log(JSON.stringify({ r2, r1, after }));
  `);
  assert.equal(out.r1.status, 'unauthorized');
  assert.equal(out.r2.status, 'unreachable');
  assert.equal(out.after.status, 'unreachable');
});

// ---------------------------------------------------------------------------
// Popup connection status UI tests (06A / 06B / 06D)
// ---------------------------------------------------------------------------

function makeElement(tag) {
  const listeners = {};
  const el = {
    tagName: tag.toUpperCase(),
    hidden: false,
    disabled: false,
    open: false,
    textContent: '',
    className: '',
    title: '',
    dataset: {},
    children: [],
    appendChild(child) { el.children.push(child); return child; },
    addEventListener(type, fn) { (listeners[type] ||= []).push(fn); },
    async emit(type) { for (const fn of listeners[type] || []) await fn(); },
  };
  return el;
}

test('popup connection bar: shows state, versions, time and ignores stale check replies', async () => {
  const { initConnectionBar } = await loadPopupConnection();
  const els = {
    connWrap: makeElement('details'),
    connSummary: makeElement('summary'),
    connBadge: makeElement('span'),
    connVersions: makeElement('span'),
    connDetail: makeElement('div'),
    connHint: makeElement('p'),
    connCheck: makeElement('button'),
  };
  const pending = [];
  const sent = [];
  const bar = initConnectionBar({
    getEl: (id) => els[id],
    msg: (k) => k,
    getExtensionVersion: () => '0.1.5',
    formatTime: (ts) => `T${ts}`,
    sendMessage: (m) => new Promise((resolve) => {
      sent.push(m);
      pending.push(resolve);
    }),
  });

  // Unauthorized hides check button and shows unauthorized label.
  bar.render({
    status: 'unauthorized', appVersion: null, extensionVersion: '0.1.5',
    protocol: null, mode: null, features: [], checkedAt: null,
  });
  assert.equal(els.connBadge.textContent, 'connStatusUnauthorized');
  assert.equal(els.connCheck.hidden, true);
  assert.equal(els.connVersions.textContent.includes('0.1.5'), true);

  // Start two overlapping checks; resolve #2 first as off, then stale #1 as ready.
  const c1 = bar.check();
  const c2 = bar.check();
  pending[1]({
    status: 'off', appVersion: '0.2.0', extensionVersion: '0.1.5',
    protocol: 1, mode: 'off', features: ['hello', 'capture'], checkedAt: 222,
  });
  await c2;
  pending[0]({
    status: 'ready', appVersion: '0.2.0', extensionVersion: '0.1.5',
    protocol: 1, mode: 'ask', features: ['hello', 'capture'], checkedAt: 111,
  });
  await c1;

  assert.equal(els.connBadge.textContent, 'connStatusOff');
  assert.equal(els.connVersions.textContent.includes('0.2.0'), true);
  assert.equal(els.connDetail.textContent.includes('T222'), true);
  assert.equal(els.connCheck.hidden, false);
  assert.equal(els.connCheck.disabled, false);
});

test('connectionState: outcome=error never unwraps a nested hello reply into ready', async () => {
  const { connectionState } = await loadConnection();
  const state = connectionState({
    outcome: 'error',
    message: {
      seq: 1,
      reply: 'hello',
      version: 1,
      app_version: '0.2.0',
      capture: 'ask',
      features: ['hello'],
    },
  }, { consent: true, extensionVersion: '0.1.5', now: 1234 });
  assert.equal(state.status, 'unreachable');
  assert.equal(state.reason, 'error');
});

test('popup connection bar: says in plain sight that Chrome does the downloading when Sluice cannot be reached', async () => {
  const { initConnectionBar } = await loadPopupConnection();
  const els = { connOffline: makeElement('p') };
  const bar = initConnectionBar({
    getEl: (id) => els[id], msg: (k) => k, getExtensionVersion: () => '0.1.5', sendMessage: async () => ({}),
  });
  bar.render({ status: 'unreachable', reason: 'daemon_stopped' });
  assert.deepEqual([els.connOffline.hidden, els.connOffline.textContent], [false, 'connOfflineStopped']);
  bar.render({ status: 'unreachable', reason: 'missing_host' });
  assert.deepEqual([els.connOffline.hidden, els.connOffline.textContent], [false, 'connOffline']);
  bar.render({ status: 'ready', features: [], checkedAt: 5 });
  assert.equal(els.connOffline.hidden, true);
});

test('popup connection bar: never displays ready without a numeric checkedAt', async () => {
  const { initConnectionBar } = await loadPopupConnection();
  const els = {
    connWrap: makeElement('details'),
    connBadge: makeElement('span'),
    connVersions: makeElement('span'),
    connDetail: makeElement('div'),
    connHint: makeElement('p'),
    connCheck: makeElement('button'),
  };
  const bar = initConnectionBar({
    getEl: (id) => els[id],
    msg: (k) => k,
    getExtensionVersion: () => '0.1.5',
    sendMessage: async () => ({}),
  });
  bar.render({
    status: 'ready', appVersion: '0.2.0', extensionVersion: '0.1.5',
    protocol: 1, mode: 'ask', features: ['hello'], checkedAt: null,
  });
  assert.equal(els.connBadge.textContent, 'connStatusUnchecked');
});

test('service worker: stale setConsent(false) cannot clobber a newer setConsent(true) and ready check', () => {
  const out = runSwScenario(`
    await ask({ type: 'setConsent', allowed: true }, popup);
    const origRemove = chrome.storage.local.remove;
    let releaseRemove;
    let heldFirst = false;
    chrome.storage.local.remove = (key) => {
      // Only the revoke's own consent removal is held; later removals (task store clear) pass through.
      if (heldFirst) return origRemove(key);
      heldFirst = true;
      return new Promise((resolve) => {
        releaseRemove = () => origRemove(key).then(resolve);
      });
    };
    const revokePromise = ask({ type: 'setConsent', allowed: false }, popup);
    await tick();
    // User re-enables consent and completes a valid handshake before the old remove resolves.
    await ask({ type: 'setConsent', allowed: true }, popup);
    onConnect = (call) => setTimeout(() => call.answer({
      seq: call.posted[0].seq, reply: 'hello', version: 1,
      app_version: '0.2.0', capture: 'ask', features: ['hello', 'capture'],
    }), 0);
    const checked = await ask({ type: 'connectionCheck' }, popup);
    releaseRemove();
    await revokePromise;
    const finalStatus = await ask({ type: 'connectionStatus' }, popup);
    console.log(JSON.stringify({ checked, finalStatus }));
  `);
  assert.equal(out.checked.status, 'ready');
  assert.equal(out.finalStatus.status, 'ready');
});

test('popup connection bar: sync supersedes in-flight check and clears checking state', async () => {
  const { initConnectionBar } = await loadPopupConnection();
  const els = {
    connWrap: makeElement('details'),
    connBadge: makeElement('span'),
    connVersions: makeElement('span'),
    connDetail: makeElement('div'),
    connHint: makeElement('p'),
    connCheck: makeElement('button'),
  };
  let resolveCheck;
  const bar = initConnectionBar({
    getEl: (id) => els[id],
    msg: (k) => k,
    getExtensionVersion: () => '0.1.5',
    sendMessage: (m) => {
      if (m.type === 'connectionCheck') {
        return new Promise((r) => { resolveCheck = r; });
      }
      return Promise.resolve({
        status: 'unchecked', appVersion: null, extensionVersion: '0.1.5',
        protocol: null, mode: null, features: [], checkedAt: null, reason: 'unchecked',
      });
    },
  });
  const pCheck = bar.check();
  assert.equal(els.connCheck.disabled, false);
  // First render an initial state so the button reflects checking.
  bar.render({
    status: 'unchecked', appVersion: null, extensionVersion: '0.1.5',
    protocol: null, mode: null, features: [], checkedAt: null, reason: 'unchecked',
  });
  assert.equal(els.connCheck.disabled, true);
  await bar.sync();
  assert.equal(els.connCheck.disabled, false);
  assert.equal(els.connCheck.textContent, 'connCheckAgain');
  resolveCheck({
    status: 'ready', appVersion: '0.2.0', extensionVersion: '0.1.5',
    protocol: 1, mode: 'ask', features: ['hello'], checkedAt: 555,
  });
  await pCheck;
  assert.equal(els.connBadge.textContent, 'connStatusUnchecked');
});

// ---------------------------------------------------------------------------
// Reviewer round 2 regression tests: onDisconnect, forged senders, coalescing,
// worker restart, and explicit old/new pairing matrix
// ---------------------------------------------------------------------------

test('host.js checkHost: maps lastError to distinct safe reasons without leaking raw text', () => {
  const hostUrl = pathToFileURL(path.join(extRoot, 'host.js')).href;
  const script = `
    let nextError = null;
    globalThis.chrome = {
      runtime: {
        get lastError() { return nextError; },
        connectNative: () => {
          let discFn = () => {};
          return {
            onMessage: { addListener: () => {} },
            onDisconnect: { addListener: (fn) => { discFn = fn; } },
            disconnect: () => {},
            postMessage: () => { setTimeout(() => discFn(), 0); },
          };
        },
      },
    };
    const { checkHost } = await import(${JSON.stringify(hostUrl)});
    const cases = [
      { message: 'Specified native messaging host not found.' },
      { message: 'Access to the specified native messaging host is forbidden.' },
      { message: 'Native host has exited. C:\\Users\\secret\\sluice-host.exe?token=abc' },
      null,
    ];
    const results = [];
    for (const err of cases) {
      nextError = err;
      results.push(await checkHost(200));
    }
    console.log(JSON.stringify(results));
  `;
  const res = spawnSync(process.execPath, ['--input-type=module', '-e', script], {
    encoding: 'utf8',
    timeout: 5000,
  });
  assert.equal(res.status, 0, res.stderr || res.stdout);
  const out = JSON.parse(res.stdout.trim());
  assert.equal(out[0].outcome, 'disconnect');
  assert.equal(out[0].reason, 'missing_host');
  assert.equal(out[1].outcome, 'disconnect');
  assert.equal(out[1].reason, 'forbidden');
  assert.equal(out[2].outcome, 'disconnect');
  assert.equal(out[2].reason, 'host_exited');
  assert.equal(out[3].outcome, 'disconnect');
  assert.equal(out[3].reason, 'host_exited');
  const serialized = JSON.stringify(out);
  assert.equal(serialized.includes('secret'), false);
  assert.equal(serialized.includes('token='), false);
});

test('connectionState: host_exited maps to unreachable with distinct safe reason', async () => {
  const { connectionState } = await loadConnection();
  const state = connectionState(
    { outcome: 'disconnect', reason: 'host_exited' },
    { consent: true, extensionVersion: '0.1.5', now: 2000 },
  );
  assert.equal(state.status, 'unreachable');
  assert.equal(state.reason, 'host_exited');
  assert.equal(state.checkedAt, 2000);
  assert.deepEqual(state.features, []);
});

test('popup connection bar: host_exited shows distinct repair hint', async () => {
  const { initConnectionBar } = await loadPopupConnection();
  const els = {
    connWrap: makeElement('details'),
    connBadge: makeElement('span'),
    connVersions: makeElement('span'),
    connDetail: makeElement('div'),
    connHint: makeElement('p'),
    connCheck: makeElement('button'),
  };
  const bar = initConnectionBar({
    getEl: (id) => els[id],
    msg: (k) => k,
    getExtensionVersion: () => '0.1.5',
    sendMessage: async () => ({}),
  });
  bar.render({
    status: 'unreachable',
    appVersion: null,
    extensionVersion: '0.1.5',
    protocol: null,
    mode: null,
    features: [],
    checkedAt: 2000,
    reason: 'host_exited',
  });
  assert.equal(els.connBadge.textContent, 'connStatusUnreachable');
  assert.equal(els.connHint.textContent, 'connHintHostExited');
});

test('service worker: rejects connectionCheck and connectionStatus from content scripts, other extensions, and web pages', () => {
  const out = runSwScenario(`
    await ask({ type: 'setConsent', allowed: true }, popup);
    const otherExt = { id: 'other-ext-id', url: 'chrome-extension://other-ext-id/popup.html' };
    const webPage = { url: 'https://evil.example/page' };
    const emptySender = {};
    const senders = [page, otherExt, webPage, emptySender];
    const results = [];
    for (const s of senders) {
      results.push({
        status: await ask({ type: 'connectionStatus' }, s),
        check: await ask({ type: 'connectionCheck' }, s),
      });
    }
    console.log(JSON.stringify({ results, totalCalls: nativeCalls.length }));
  `);
  assert.equal(out.totalCalls, 0);
  for (const r of out.results) {
    assert.deepEqual(r.status, {});
    assert.deepEqual(r.check, {});
  }
});

test('service worker: concurrent connectionCheck calls reuse one in-flight native launch', () => {
  const out = runSwScenario(`
    await ask({ type: 'setConsent', allowed: true }, popup);
    const p1 = ask({ type: 'connectionCheck' }, popup);
    const p2 = ask({ type: 'connectionCheck' }, popup);
    await tick();
    const inFlightCount = nativeCalls.length;
    if (nativeCalls[0] && pendingReplies[0]) {
      nativeCalls[0].answer({
        seq: pendingReplies[0].m.seq, reply: 'hello', version: 1,
        app_version: '0.2.0', capture: 'ask', features: ['hello', 'capture'],
      });
    }
    const [r1, r2] = await Promise.all([p1, p2]);
    // A subsequent check after the first settles must launch a fresh request.
    const p3 = ask({ type: 'connectionCheck' }, popup);
    await tick();
    const totalCount = nativeCalls.length;
    if (nativeCalls[1] && pendingReplies[1]) {
      nativeCalls[1].answer({
        seq: pendingReplies[1].m.seq, reply: 'hello', version: 1,
        app_version: '0.2.0', capture: 'off', features: ['hello'],
      });
    }
    const r3 = await p3;
    console.log(JSON.stringify({ inFlightCount, totalCount, r1, r2, r3 }));
  `);
  assert.equal(out.inFlightCount, 1);
  assert.equal(out.totalCount, 2);
  assert.equal(out.r1.status, 'ready');
  assert.equal(out.r2.status, 'ready');
  assert.equal(out.r3.status, 'off');
});

test('service worker: post-revoke connectionCheck does not reuse pre-revoke flight and rejects late reply', () => {
  const out = runSwScenario(`
    await ask({ type: 'setConsent', allowed: true }, popup);
    const p1 = ask({ type: 'connectionCheck' }, popup);
    await tick();
    await ask({ type: 'setConsent', allowed: false }, popup);
    await ask({ type: 'setConsent', allowed: true }, popup);
    const p2 = ask({ type: 'connectionCheck' }, popup);
    await tick();
    const count = nativeCalls.length;
    nativeCalls[1].disconnect();
    const r2 = await p2;
    nativeCalls[0].answer({
      seq: pendingReplies[0].m.seq, reply: 'hello', version: 1,
      app_version: '0.2.0', capture: 'ask', features: ['hello'],
    });
    const r1 = await p1;
    const after = await ask({ type: 'connectionStatus' }, popup);
    console.log(JSON.stringify({ count, r2, r1, after }));
  `);
  assert.equal(out.count, 2);
  assert.equal(out.r2.status, 'unreachable');
  assert.equal(out.r1.status, 'unreachable');
  assert.equal(out.after.status, 'unreachable');
});

test('service worker: fresh worker load after restart reports unchecked when consent stored and unauthorized otherwise', () => {
  const withConsent = runSwScenario(`
    const status = await ask({ type: 'connectionStatus' }, popup);
    console.log(JSON.stringify({ status, calls: nativeCalls.length }));
  `, { initialLocal: { consent: 1 } });
  assert.equal(withConsent.calls, 0);
  assert.equal(withConsent.status.status, 'unchecked');
  assert.equal(withConsent.status.checkedAt, null);

  const withoutConsent = runSwScenario(`
    const status = await ask({ type: 'connectionStatus' }, popup);
    console.log(JSON.stringify({ status, calls: nativeCalls.length }));
  `);
  assert.equal(withoutConsent.calls, 0);
  assert.equal(withoutConsent.status.status, 'unauthorized');
  assert.equal(withoutConsent.status.checkedAt, null);
});

test('pairing: new ext with old host (no features) handles protocol 1, mismatch, and invalid version', async () => {
  const { connectionState, hasFeature } = await loadConnection();
  const okOld = connectionState({
    seq: 1, reply: 'hello', version: 1,
    app_version: '0.1.9', capture: 'ask', capture_min_bytes: 2097152, capture_skip_ext: ['txt'],
  }, { consent: true, extensionVersion: '0.1.5', now: 100 });
  assert.equal(okOld.status, 'ready');
  assert.equal(okOld.appVersion, '0.1.9');
  assert.equal(okOld.protocol, 1);
  assert.deepEqual(okOld.features, []);
  assert.equal(hasFeature(okOld, 'summary'), false);
  assert.equal(hasFeature(okOld, 'capture'), false);

  const mismatchOld = connectionState({
    seq: 2, reply: 'hello', version: 2,
    app_version: '0.3.0', capture: 'ask',
  }, { consent: true, extensionVersion: '0.1.5', now: 101 });
  assert.equal(mismatchOld.status, 'incompatible');
  assert.equal(mismatchOld.protocol, 2);
  assert.deepEqual(mismatchOld.features, []);

  const badProtoOld = connectionState({
    seq: 3, reply: 'hello', version: 0,
    app_version: '0.1.0', capture: 'ask',
  }, { consent: true, extensionVersion: '0.1.5', now: 102 });
  assert.equal(badProtoOld.status, 'unreachable');
  assert.equal(badProtoOld.reason, 'malformed');
});

test('pairing: old ext ignores extra features field from new host hello', async () => {
  const hostUrl = pathToFileURL(path.join(extRoot, 'host.js')).href;
  const { hostReplyOutcome } = await import('../lib/capture.js');
  const newHostHello = {
    seq: 1,
    reply: 'hello',
    version: 1,
    app_version: '0.2.0',
    capture: 'ask',
    capture_min_bytes: 2097152,
    capture_skip_ext: ['txt'],
    features: ['hello', 'capture', 'get', 'show_window'],
  };
  assert.equal(hostReplyOutcome(newHostHello), 'other');
  const script = `
    globalThis.chrome = {
      runtime: {
        lastError: null,
        connectNative: () => {
          let msgFn = () => {};
          return {
            onMessage: { addListener: (fn) => { msgFn = fn; } },
            onDisconnect: { addListener: () => {} },
            disconnect: () => {},
            postMessage: (m) => { setTimeout(() => msgFn({ ...${JSON.stringify(newHostHello)}, seq: m.seq }), 0); },
          };
        },
      },
    };
    const { hello } = await import(${JSON.stringify(hostUrl)});
    console.log(JSON.stringify(await hello(200)));
  `;
  const res = spawnSync(process.execPath, ['--input-type=module', '-e', script], {
    encoding: 'utf8',
    timeout: 5000,
  });
  assert.equal(res.status, 0, res.stderr || res.stdout);
  const parsed = JSON.parse(res.stdout.trim());
  // Simulate old extension reading only the original 6 fields.
  assert.equal(parsed.reply, 'hello');
  assert.equal(parsed.version, 1);
  assert.equal(parsed.app_version, '0.2.0');
  assert.equal(parsed.capture, 'ask');
  assert.equal(parsed.capture_min_bytes, 2097152);
  assert.deepEqual(parsed.capture_skip_ext, ['txt']);
});

test('hasFeature: returns false for missing, null, non-array features or non-ready status', async () => {
  const { hasFeature } = await loadConnection();
  assert.equal(hasFeature({ status: 'ready' }, 'summary'), false);
  assert.equal(hasFeature({ status: 'ready', features: null }, 'summary'), false);
  assert.equal(hasFeature({ status: 'ready', features: 'summary' }, 'summary'), false);
  assert.equal(hasFeature({ status: 'incompatible', features: ['hello'] }, 'hello'), false);
  assert.equal(hasFeature({ status: 'unreachable', features: ['hello'] }, 'hello'), false);
  assert.equal(hasFeature({ status: 'unauthorized', features: ['hello'] }, 'hello'), false);
  assert.equal(hasFeature({ status: 'unchecked', features: ['hello'] }, 'hello'), false);
  assert.equal(hasFeature({ status: 'off', features: ['hello'] }, 'hello'), true);
  assert.equal(hasFeature({ status: 'ready', features: ['hello', 'capture'] }, 'capture'), true);
  assert.equal(hasFeature({ status: 'ready', features: ['hello'] }, 'summary'), false);
});

// ---------------------------------------------------------------------------
// Reviewer round 3 tests: plain-language wording, keyboard/a11y, 320px CSS,
// and minimal exports
// ---------------------------------------------------------------------------

test('locales: conn* keys match across zh_CN and en with plain-language hints', async () => {
  const fs = await import('node:fs');
  const en = JSON.parse(fs.readFileSync(path.join(extRoot, '_locales/en/messages.json'), 'utf8'));
  const zh = JSON.parse(fs.readFileSync(path.join(extRoot, '_locales/zh_CN/messages.json'), 'utf8'));
  const enKeys = Object.keys(en).filter((k) => k.startsWith('conn')).sort();
  const zhKeys = Object.keys(zh).filter((k) => k.startsWith('conn')).sort();
  assert.deepEqual(zhKeys, enKeys);
  assert.ok(enKeys.length > 0);
  for (const key of enKeys) {
    assert.ok(typeof en[key].message === 'string' && en[key].message.trim().length > 0, `empty en ${key}`);
    assert.ok(typeof zh[key].message === 'string' && zh[key].message.trim().length > 0, `empty zh ${key}`);
  }
  const hintKeys = enKeys.filter((k) => k.startsWith('connHint'));
  for (const key of hintKeys) {
    assert.equal(/\b(native|handshake)\b/i.test(en[key].message), false, `jargon in en ${key}: ${en[key].message}`);
    assert.equal(/原生桥|握手|协议/.test(zh[key].message), false, `jargon in zh ${key}: ${zh[key].message}`);
  }
});

test('popup markup and css: real button, polite status region, focus-visible, and 320px wrapping', async () => {
  const fs = await import('node:fs');
  const html = fs.readFileSync(path.join(extRoot, 'popup/popup.html'), 'utf8');
  const css = fs.readFileSync(path.join(extRoot, 'popup/popup.css'), 'utf8');
  // Real <button> reachable by Tab (no negative tabindex).
  const btnMatch = html.match(/<button[^>]*id="connCheck"[^>]*>/);
  assert.ok(btnMatch, 'connCheck must be a real <button>');
  assert.equal(/tabindex="-/.test(btnMatch[0]), false, 'connCheck must stay Tab-reachable');
  // Status region uses role=status / aria-live=polite, never assertive.
  const badgeMatch = html.match(/<[^>]*id="connBadge"[^>]*>/);
  assert.ok(badgeMatch, 'connBadge element must exist');
  assert.ok(/role="status"/.test(badgeMatch[0]), 'connBadge must have role=status');
  assert.ok(/aria-live="polite"/.test(badgeMatch[0]), 'connBadge must have aria-live=polite');
  assert.equal(/aria-live="assertive"/.test(html), false, 'popup must not use aria-live=assertive');
  // Keyboard focus styles.
  assert.ok(/\.conn-check:focus-visible\s*\{/.test(css));
  assert.ok(/\.conn-summary:focus-visible\s*\{/.test(css));
  // Narrow 320px width: version/detail rows wrap instead of clipping.
  const verRule = css.match(/\.conn-versions\s*\{[^}]*\}/);
  assert.ok(verRule, '.conn-versions rule missing');
  assert.ok(/min-width:\s*0/.test(verRule[0]));
  assert.ok(/overflow-wrap:\s*anywhere/.test(verRule[0]));
  assert.equal(/white-space:\s*nowrap/.test(verRule[0]), false);
  const detailRule = css.match(/\.conn-detail\s*\{[^}]*\}/);
  assert.ok(detailRule, '.conn-detail rule missing');
  assert.ok(/min-width:\s*0/.test(detailRule[0]));
  assert.ok(/overflow-wrap:\s*anywhere/.test(detailRule[0]));
  const summaryRule = css.match(/\.conn-summary\s*\{[^}]*\}/);
  assert.ok(summaryRule, '.conn-summary rule missing');
  assert.ok(/flex-wrap:\s*wrap/.test(summaryRule[0]));
});

test('popup connection bar: check button sets disabled and aria-busy while checking', async () => {
  const { initConnectionBar } = await loadPopupConnection();
  const attrs = {};
  const btn = {
    ...makeElement('button'),
    setAttribute(name, val) { attrs[name] = String(val); },
    getAttribute(name) { return attrs[name]; },
  };
  const els = {
    connWrap: makeElement('details'),
    connBadge: makeElement('span'),
    connVersions: makeElement('span'),
    connDetail: makeElement('div'),
    connHint: makeElement('p'),
    connCheck: btn,
  };
  let resolveCheck;
  const bar = initConnectionBar({
    getEl: (id) => els[id],
    msg: (k) => k,
    getExtensionVersion: () => '0.1.5',
    sendMessage: () => new Promise((r) => { resolveCheck = r; }),
  });
  bar.render({
    status: 'unchecked', appVersion: null, extensionVersion: '0.1.5',
    protocol: null, mode: null, features: [], checkedAt: null, reason: 'unchecked',
  });
  assert.equal(btn.disabled, false);
  assert.equal(btn.getAttribute('aria-busy'), 'false');
  const pending = bar.check();
  assert.equal(btn.disabled, true);
  assert.equal(btn.getAttribute('aria-busy'), 'true');
  resolveCheck({
    status: 'ready', appVersion: '0.2.0', extensionVersion: '0.1.5',
    protocol: 1, mode: 'ask', features: ['hello'], checkedAt: 1000,
  });
  await pending;
  assert.equal(btn.disabled, false);
  assert.equal(btn.getAttribute('aria-busy'), 'false');
});

test('connection.js exports only the minimal public API', async () => {
  const mod = await loadConnection();
  assert.deepEqual(Object.keys(mod).sort(), ['connectionState', 'createCheckTracker', 'hasFeature']);
});

test('popup connection bar: offers to open Sluice only when it is not running', async () => {
  const { initConnectionBar } = await loadPopupConnection();
  const els = { connHint: makeElement('p'), connOpen: makeElement('button') };
  const sent = [];
  let answer = { ok: false };
  let failed = 0;
  const bar = initConnectionBar({
    getEl: (id) => els[id],
    msg: (k) => k,
    getExtensionVersion: () => '0.1.5',
    sendMessage: async (m) => {
      sent.push(m.type);
      return m.type === 'taskOpenDesktop' ? answer
        : { status: 'ready', mode: 'ask', features: [], checkedAt: 1 };
    },
    onOpenFailed: () => { failed += 1; },
  });
  const stopped = { status: 'unreachable', reason: 'daemon_stopped', features: [], checkedAt: 1 };
  bar.render({ ...stopped, reason: 'missing_host' });
  assert.deepEqual([els.connOpen.hidden, els.connHint.hidden], [true, false]);
  bar.render(stopped);
  assert.deepEqual([els.connOpen.hidden, els.connHint.hidden], [false, true]);

  const first = bar.open();
  const second = bar.open();
  assert.deepEqual([els.connOpen.disabled, els.connOpen.textContent], [true, 'connStarting']);
  await Promise.all([first, second]);
  assert.deepEqual([failed, els.connOpen.disabled, els.connOpen.textContent], [1, false, 'taskOpenDesktop']);
  answer = { ok: true };
  await bar.open();
  assert.equal(els.connOpen.hidden, true);
  assert.deepEqual([failed, sent], [1, ['taskOpenDesktop', 'taskOpenDesktop', 'connectionCheck']]);
});

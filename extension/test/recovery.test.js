// Regression tests for safe relink sessions, sender/tab checks, worker restart
// handling and popup recovery UI (Task 05).
import test from 'node:test';
import assert from 'node:assert/strict';

const SW_MOD = '../sw/recovery.js';
const POPUP_MOD = '../popup/recovery.js';

function makeStorage() {
  const data = new Map();
  return {
    async get(key) {
      if (typeof key === 'string') {
        return data.has(key) ? { [key]: structuredClone(data.get(key)) } : {};
      }
      return {};
    },
    async set(obj) {
      for (const [k, v] of Object.entries(obj)) data.set(k, structuredClone(v));
    },
    async remove(key) {
      data.delete(key);
    },
    _dump() {
      return Object.fromEntries(data.entries());
    },
  };
}

function makeFakeEl(tag = 'div') {
  const children = [];
  const listeners = new Map();
  const attrs = new Map();
  return {
    tagName: tag.toUpperCase(),
    className: '',
    textContent: '',
    hidden: false,
    disabled: false,
    title: '',
    type: '',
    children,
    appendChild(child) {
      children.push(child);
      return child;
    },
    addEventListener(type, fn) {
      listeners.set(type, fn);
    },
    setAttribute(k, v) {
      attrs.set(k, String(v));
    },
    getAttribute(k) {
      return attrs.get(k);
    },
    click() {
      const fn = listeners.get('click');
      if (fn) return fn();
    },
  };
}

function makeFakeDoc() {
  return {
    createElement: (tag) => makeFakeEl(tag),
  };
}

test('sw/recovery: binds task+rev+site+tab+deadline+one-time ref and ignores side downloads', async () => {
  const { createRecoveryManager, sanitizeOrigin } = await import(SW_MOD);
  assert.equal(sanitizeOrigin('https://u:p@origin.test/a/b?token=secret#hash'), 'https://origin.test');
  assert.equal(sanitizeOrigin('javascript:alert(1)'), '');

  const session = makeStorage();
  const mgr = createRecoveryManager({ session });
  const s = await mgr.start({
    taskRef: 'task_ref_1',
    taskRev: 3,
    sourceSite: 'https://origin.test/dl?token=secret',
    tabId: 42,
    savedBytes: 950,
    fileName: 'movie.mp4',
    now: 1000,
    ttlMs: 60000,
  });
  assert.equal(s.status, 'waiting');
  assert.equal(s.sourceSite, 'https://origin.test');
  assert.ok(s.sessionRef && s.sessionRef.length >= 16);

  const dumped = JSON.stringify(session._dump());
  assert.equal(dumped.includes('secret'), false);
  assert.equal(dumped.includes('token'), false);

  assert.equal(mgr.matchCandidate({ sessionRef: s.sessionRef, sourceSite: 'https://origin.test', tabId: 99, now: 2000 }).matched, false);
  assert.equal(mgr.matchCandidate({ sessionRef: s.sessionRef, sourceSite: 'https://other.test', tabId: 42, now: 2000 }).matched, false);
  assert.equal(mgr.matchCandidate({ sourceSite: 'https://origin.test', tabId: 42, now: 2000 }).matched, false);

  const m1 = mgr.matchCandidate({ sessionRef: s.sessionRef, sourceSite: 'https://origin.test', tabId: 42, now: 2000 });
  assert.equal(m1.matched, true);
  assert.equal(mgr.matchCandidate({ sessionRef: s.sessionRef, sourceSite: 'https://origin.test', tabId: 42, now: 2050 }).matched, false);

  const c1 = await mgr.finishAttempt({ sessionRef: s.sessionRef, attemptId: m1.attemptId, outcome: 'continued', now: 2500 });
  assert.equal(c1.outcome, 'continued');
  const c2 = await mgr.finishAttempt({ sessionRef: s.sessionRef, attemptId: m1.attemptId, outcome: 'continued', now: 2600 });
  assert.equal(c2.committed, false);
});

test('sw/recovery: cancel, timeout and worker restart prevent stale commit', async () => {
  const { createRecoveryManager } = await import(SW_MOD);
  const session = makeStorage();

  const mgr1 = createRecoveryManager({ session });
  const s1 = await mgr1.start({
    taskRef: 't1', taskRev: 1, sourceSite: 'https://a.test', tabId: 1,
    savedBytes: 500, fileName: 'a.zip', now: 1000, ttlMs: 30000,
  });
  const m1 = mgr1.matchCandidate({ sessionRef: s1.sessionRef, sourceSite: 'https://a.test', tabId: 1, now: 1500 });
  await mgr1.cancel(s1.sessionRef, 1600);
  const late1 = await mgr1.finishAttempt({ sessionRef: s1.sessionRef, attemptId: m1.attemptId, outcome: 'continued', now: 1700 });
  assert.equal(late1.committed, false);
  assert.equal(mgr1.status().status, 'canceled');

  const mgr2 = createRecoveryManager({ session: makeStorage() });
  const s2 = await mgr2.start({
    taskRef: 't2', taskRev: 1, sourceSite: 'https://a.test', tabId: 2,
    savedBytes: 500, fileName: 'b.zip', now: 1000, ttlMs: 5000,
  });
  const m2 = mgr2.matchCandidate({ sessionRef: s2.sessionRef, sourceSite: 'https://a.test', tabId: 2, now: 2000 });
  const late2 = await mgr2.finishAttempt({ sessionRef: s2.sessionRef, attemptId: m2.attemptId, outcome: 'continued', now: 7000 });
  assert.equal(late2.committed, false);
  assert.equal(mgr2.status().status, 'expired');

  const sharedStorage = makeStorage();
  const beforeRestart = createRecoveryManager({ session: sharedStorage });
  await beforeRestart.start({
    taskRef: 't3', taskRev: 2, sourceSite: 'https://a.test', tabId: 3,
    savedBytes: 800, fileName: 'c.zip', now: 1000, ttlMs: 60000,
  });
  const afterRestart = createRecoveryManager({ session: sharedStorage });
  const recovered = await afterRestart.restoreAfterRestart();
  assert.equal(recovered.status, 'restart_lost');
  assert.equal(recovered.reason, 'restart_lost');
  assert.equal(afterRestart.matchCandidate({ sessionRef: recovered.sessionRef, sourceSite: 'https://a.test', tabId: 3, now: 2000 }).matched, false);
});

test('sw/recovery: failed new link returns to waiting for retry and rejects forged senders', async () => {
  const { createRecoveryManager, isTrustedRecoverySender } = await import(SW_MOD);
  assert.equal(isTrustedRecoverySender({ id: 'ext', url: 'chrome-extension://ext/popup/popup.html' }, 'ext', 'chrome-extension://ext/'), true);
  assert.equal(isTrustedRecoverySender({ id: 'ext', url: 'https://evil.test/' }, 'ext', 'chrome-extension://ext/'), false);
  assert.equal(isTrustedRecoverySender({ id: 'other', url: 'chrome-extension://other/popup/popup.html' }, 'ext', 'chrome-extension://ext/'), false);

  const mgr = createRecoveryManager({ session: makeStorage() });
  const s = await mgr.start({
    taskRef: 't4', taskRev: 1, sourceSite: 'https://a.test', tabId: 4,
    savedBytes: 900, fileName: 'd.zip', now: 1000, ttlMs: 60000,
  });
  const m1 = mgr.matchCandidate({ sessionRef: s.sessionRef, sourceSite: 'https://a.test', tabId: 4, now: 1500 });
  const r1 = await mgr.finishAttempt({ sessionRef: s.sessionRef, attemptId: m1.attemptId, outcome: 'kept_progress', now: 2000 });
  assert.equal(r1.canRetry, true);
  assert.equal(mgr.status().status, 'waiting');

  const m2 = mgr.matchCandidate({ sessionRef: s.sessionRef, sourceSite: 'https://a.test', tabId: 4, now: 2500 });
  assert.equal(m2.matched, true);
  const r2 = await mgr.finishAttempt({ sessionRef: s.sessionRef, attemptId: m2.attemptId, outcome: 'continued', now: 3000 });
  assert.equal(r2.committed, true);
  assert.equal(r2.outcome, 'continued');
});

test('popup/recovery: renders active waiting banner with stop button and safe untrusted text', async () => {
  const { createRecoveryBanner } = await import(POPUP_MOD);
  const prevDoc = globalThis.document;
  globalThis.document = makeFakeDoc();
  try {
    const container = makeFakeEl('div');
    let stopped = null;
    const msgs = {
      recoverWaitingTitle: 'Getting a new link for this task',
      recoverStopWaiting: 'Stop waiting',
      recoverContinued: 'Continued from saved position',
      recoverMustRedownload: 'Must re-download',
      recoverKeptProgress: 'Not replaced, original progress kept',
      recoverRestartLost: 'Background restarted, waiting stopped',
      recoverExpired: 'Waiting timed out',
      recoverCanceled: 'Stopped waiting',
      recoverSavedBytes: 'Saved $1',
    };
    const banner = createRecoveryBanner({
      container,
      msg: (k, fb) => msgs[k] || fb || k,
      onStop: (ref) => { stopped = ref; },
    });
    banner.render({
      status: 'waiting',
      sessionRef: 'sref_abc123',
      fileName: '<img src=x onerror=alert(1)>',
      savedBytes: 1024,
    });
    assert.equal(container.hidden, false);
    assert.equal(container.children.length >= 2, true);
    const titleText = container.children[0].textContent;
    assert.equal(titleText, 'Getting a new link for this task');
    assert.equal(container.children[1].textContent.includes('<img src=x onerror=alert(1)>'), true);
    const stopBtn = container.children.find((c) => c.tagName === 'BUTTON');
    assert.ok(stopBtn);
    assert.equal(stopBtn.textContent, 'Stop waiting');
    stopBtn.click();
    assert.equal(stopped, 'sref_abc123');

    banner.render({ status: 'completed', outcome: 'continued', sessionRef: 'sref_abc123' });
    assert.equal(container.children[0].textContent, 'Continued from saved position');

    banner.render({ status: 'restart_lost', reason: 'restart_lost', sessionRef: 'sref_abc123' });
    assert.equal(container.children[0].textContent, 'Background restarted, waiting stopped');

    banner.render(null);
    assert.equal(container.hidden, true);
  } finally {
    globalThis.document = prevDoc;
  }
});

test('sw/recovery: cancel requires exact sessionRef and fileName strips bidi chars', async () => {
  const { createRecoveryManager } = await import(SW_MOD);
  const mgr = createRecoveryManager({ session: makeStorage() });
  const s = await mgr.start({
    taskRef: 't5',
    taskRev: 1,
    sourceSite: 'https://a.test',
    tabId: 5,
    savedBytes: 100,
    fileName: 'safe\u202emp4.exe',
    now: 1000,
    ttlMs: 60000,
  });
  assert.equal(s.fileName.includes('\u202e'), false);
  assert.equal(await mgr.cancel(undefined, 1500), false);
  assert.equal(await mgr.cancel(null, 1500), false);
  assert.equal(await mgr.cancel('sref_wrongref', 1500), false);
  assert.equal(mgr.status().status, 'waiting');
  assert.equal(await mgr.cancel(s.sessionRef, 1600), true);
  assert.equal(mgr.status().status, 'canceled');
});

test('sw/recovery: canary URL, query, cookie and auth never enter storage or messages; restart blocks late attempt', async () => {
  const { createRecoveryManager } = await import(SW_MOD);
  const session = makeStorage();
  const local = makeStorage();
  const canaryUrl = 'https://canary.test/video.mp4?token=CANARY_SECRET&sig=SIG_SECRET';
  const mgr = createRecoveryManager({ session });

  const started = await mgr.start({
    taskRef: 'task_canary',
    taskRev: 7,
    sourceSite: canaryUrl,
    tabId: 12,
    savedBytes: 4096,
    fileName: `${canaryUrl} Cookie: sid=COOKIE_SECRET Authorization: Bearer AUTH_SECRET`,
    now: 1000,
    ttlMs: 60000,
  });
  const matched = mgr.matchCandidate({
    sessionRef: started.sessionRef,
    sourceSite: canaryUrl,
    tabId: 12,
    now: 1500,
  });
  assert.equal(matched.matched, true);

  const checkClean = (label, value) => {
    const text = JSON.stringify(value);
    for (const bad of ['CANARY_SECRET', 'SIG_SECRET', 'COOKIE_SECRET', 'AUTH_SECRET', '?token=', 'Cookie:', 'Authorization:']) {
      assert.equal(text.includes(bad), false, `${label} leaked ${bad}: ${text}`);
    }
  };
  checkClean('session storage', session._dump());
  checkClean('local storage', local._dump());
  checkClean('started message', started);
  checkClean('status message', mgr.status());
  checkClean('matched message', matched);

  // Simulate service worker restart while candidate attempt is in flight.
  const restarted = createRecoveryManager({ session });
  const restored = await restarted.restoreAfterRestart();
  assert.equal(restored.status, 'restart_lost');
  assert.notEqual(restarted.status().status, 'waiting');
  const lateMatch = restarted.matchCandidate({
    sessionRef: started.sessionRef,
    sourceSite: 'https://canary.test',
    tabId: 12,
    now: 2000,
  });
  assert.equal(lateMatch.matched, false);
  const lateFinish = await restarted.finishAttempt({
    sessionRef: started.sessionRef,
    attemptId: matched.attemptId,
    outcome: 'continued',
    now: 2100,
  });
  assert.equal(lateFinish.committed, false);
  assert.equal(restarted.status().status, 'restart_lost');
  checkClean('post-restart storage', session._dump());
});

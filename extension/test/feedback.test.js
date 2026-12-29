// Tests for 02 focus-free download feedback (sw/feedback.js + content/feedback.js).
// Covers 02A-02D within Node simulation; real Chrome/Windows focus needs a real machine.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

import {
  DEFAULT_MODE,
  FEEDBACK_TTL_MS,
  MERGE_WINDOW_MS,
  createFeedbackRouter,
  formatProgressText,
  normalizeMode,
  normalizeOutcome,
  sanitizeDisplayName,
  sanitizeSummary,
} from '../sw/feedback.js';

const here = path.dirname(fileURLToPath(import.meta.url));
const extRoot = path.resolve(here, '..');
const contentSource = fs.readFileSync(path.join(extRoot, 'content', 'feedback.js'), 'utf8');
const enMessages = JSON.parse(fs.readFileSync(path.join(extRoot, '_locales', 'en', 'messages.json'), 'utf8'));
const zhMessages = JSON.parse(fs.readFileSync(path.join(extRoot, '_locales', 'zh_CN', 'messages.json'), 'utf8'));

function makeMemoryStorage(initial = {}) {
  const data = structuredClone(initial);
  return {
    data,
    async get(keys) {
      if (keys == null) return structuredClone(data);
      const list = Array.isArray(keys) ? keys : [keys];
      const out = {};
      for (const k of list) {
        if (k in data) out[k] = structuredClone(data[k]);
      }
      return out;
    },
    async set(patch) {
      for (const [k, v] of Object.entries(patch)) data[k] = structuredClone(v);
    },
    async remove(keys) {
      const list = Array.isArray(keys) ? keys : [keys];
      for (const k of list) delete data[k];
    },
  };
}

function makeRouterHarness(opts = {}) {
  let now = opts.startTime ?? 1_000_000;
  let nextTimerId = 1;
  const timers = new Map();
  const sent = [];
  const badges = [];
  const session = opts.session || makeMemoryStorage();
  const local = opts.local || makeMemoryStorage();
  const dict = opts.messages || enMessages;
  const pageSend = opts.sendToDocument || (async (target, message) => {
    sent.push({ target, message });
    return true;
  });
  const setBadge = opts.setBadge || (async (badge) => {
    badges.push(badge);
  });
  const router = createFeedbackRouter({
    session,
    local,
    isAllowed: opts.isAllowed ?? (async () => true),
    now: () => now,
    setTimer: (fn, ms) => {
      const id = nextTimerId++;
      timers.set(id, { fn, at: now + ms });
      return id;
    },
    clearTimer: (id) => { timers.delete(id); },
    sendToDocument: pageSend,
    setBadge,
    getMessage: (key, fallback = '') => dict[key]?.message || fallback,
    desktopQuietSupported: () => opts.desktopQuietSupported === true,
  });
  return {
    router,
    sent,
    badges,
    session,
    local,
    advance(ms) {
      now += ms;
      const due = [...timers.entries()].filter(([, t]) => t.at <= now).sort((a, b) => a[1].at - b[1].at);
      for (const [id, t] of due) {
        timers.delete(id);
        t.fn();
      }
    },
    activeTimers: () => timers.size,
    getNow: () => now,
  };
}

// --- Minimal fake DOM for testing content/feedback.js in isolation -----------

class FakeStyle {
  setProperty(k, v) { this[k] = v; }
  getPropertyValue(k) { return this[k] || ''; }
}

class FakeElement {
  constructor(tag, doc) {
    this.tagName = String(tag).toUpperCase();
    this.ownerDocument = doc;
    this.children = [];
    this.parentNode = null;
    this.attributes = new Map();
    this.style = new FakeStyle();
    this.className = '';
    this.hidden = false;
    this._textContent = '';
    this.shadowRoot = null;
    this._closedShadow = null;
    this._listeners = new Map();
  }
  get textContent() {
    if (this.children.length === 0) return this._textContent;
    return this._textContent + this.children.map((c) => c.textContent).join('');
  }
  set textContent(v) {
    this.children = [];
    this._textContent = v == null ? '' : String(v);
  }
  setAttribute(k, v) { this.attributes.set(k, String(v)); }
  getAttribute(k) { return this.attributes.get(k) ?? null; }
  removeAttribute(k) { this.attributes.delete(k); }
  addEventListener(type, fn) {
    if (!this._listeners.has(type)) this._listeners.set(type, []);
    this._listeners.get(type).push(fn);
  }
  removeEventListener(type, fn) {
    const list = this._listeners.get(type);
    if (!list) return;
    const idx = list.indexOf(fn);
    if (idx >= 0) list.splice(idx, 1);
  }
  dispatch(type, extra = {}) {
    let stopped = false;
    const event = {
      type,
      target: this,
      stopPropagation() { stopped = true; },
      ...extra,
    };
    for (const fn of [...(this._listeners.get(type) || [])]) fn(event);
    return { event, stopped };
  }
  appendChild(child) {
    if (child.parentNode) child.parentNode.removeChild(child);
    child.parentNode = this;
    this.children.push(child);
    return child;
  }
  removeChild(child) {
    const idx = this.children.indexOf(child);
    if (idx >= 0) this.children.splice(idx, 1);
    child.parentNode = null;
    return child;
  }
  remove() {
    if (this.parentNode) this.parentNode.removeChild(this);
  }
  attachShadow(init) {
    const root = new FakeElement('#shadow-root', this.ownerDocument);
    root.mode = init?.mode;
    root.host = this;
    this._closedShadow = root;
    if (init?.mode === 'open') this.shadowRoot = root;
    this.ownerDocument._shadowCalls.push({ tag: this.tagName, mode: init?.mode });
    return root;
  }
  focus() { this.ownerDocument._focusCalls.push('el.focus'); }
  select() { this.ownerDocument._focusCalls.push('el.select'); }
  scrollIntoView() { this.ownerDocument._focusCalls.push('el.scrollIntoView'); }
  querySelectorAll(pred) {
    const out = [];
    const visit = (n) => {
      for (const c of n.children) {
        if (pred(c)) out.push(c);
        visit(c);
      }
    };
    visit(this);
    return out;
  }
}

function makeContentHarness({ messages = enMessages } = {}) {
  const listeners = new Map();
  const runtimeListeners = [];
  const timers = new Map();
  const timerDelays = [];
  let nextTimerId = 1;
  let now = 10_000;
  const doc = {
    readyState: 'complete',
    fullscreenElement: null,
    _shadowCalls: [],
    _focusCalls: [],
    createElement: (tag) => new FakeElement(tag, doc),
    addEventListener: (type, fn) => {
      if (!listeners.has(type)) listeners.set(type, []);
      listeners.get(type).push(fn);
    },
    removeEventListener: (type, fn) => {
      const list = listeners.get(type);
      if (!list) return;
      const idx = list.indexOf(fn);
      if (idx >= 0) list.splice(idx, 1);
    },
    dispatch(type) {
      for (const fn of [...(listeners.get(type) || [])]) fn({ type });
    },
    listenerCount(type) {
      if (type !== undefined) return (listeners.get(type) || []).length;
      let total = 0;
      for (const list of listeners.values()) total += list.length;
      return total;
    },
  };
  doc.documentElement = new FakeElement('html', doc);
  const chrome = {
    runtime: {
      id: 'ext-id-123',
      onMessage: {
        addListener(fn) { runtimeListeners.push(fn); },
      },
    },
    i18n: {
      getMessage(key) { return messages[key]?.message || ''; },
    },
  };
  const sandbox = {
    document: doc,
    window: {
      focus: () => doc._focusCalls.push('window.focus'),
      scrollTo: () => doc._focusCalls.push('window.scrollTo'),
    },
    chrome,
    Date: { now: () => now },
    setTimeout: (fn, ms) => {
      const id = nextTimerId++;
      timerDelays.push(ms);
      timers.set(id, { fn, at: now + ms });
      return id;
    },
    clearTimeout: (id) => { timers.delete(id); },
    Math, Number, String, Array, Object, Set, Map, RegExp, JSON, Boolean, Error,
  };
  sandbox.globalThis = sandbox;
  vm.runInNewContext(contentSource, sandbox, { filename: 'content/feedback.js' });
  return {
    doc,
    emit(msg, sender = { id: 'ext-id-123' }) {
      for (const fn of runtimeListeners) fn(msg, sender, () => {});
    },
    runtimeListenerCount: () => runtimeListeners.length,
    timerDelays,
    host() {
      return doc.documentElement.children.find((c) => c.getAttribute('data-sluice-feedback') === '1')
        || (doc.fullscreenElement?.children || []).find((c) => c.getAttribute('data-sluice-feedback') === '1')
        || null;
    },
    shadow() {
      const h = this.host();
      return h ? h._closedShadow : null;
    },
    card() {
      const s = this.shadow();
      return s ? s.querySelectorAll((el) => el.className === 'sf-card')[0] || null : null;
    },
    advance(ms) {
      const target = now + ms;
      while (true) {
        const due = [...timers.entries()]
          .filter(([, t]) => t.at <= target)
          .sort((a, b) => a[1].at - b[1].at || a[0] - b[0]);
        if (!due.length) break;
        const [id, t] = due[0];
        timers.delete(id);
        now = t.at;
        t.fn();
      }
      now = target;
    },
    activeTimers: () => timers.size,
  };
}

// --- Pure helpers & privacy --------------------------------------------------

test('modes and outcomes default conservatively and never fake success', () => {
  assert.equal(DEFAULT_MODE, 'standard');
  assert.equal(normalizeMode('quiet'), 'quiet');
  assert.equal(normalizeMode('silent'), 'silent');
  assert.equal(normalizeMode('standard'), 'standard');
  assert.equal(normalizeMode('turbo'), 'standard');
  assert.equal(normalizeMode(undefined), 'standard');

  assert.equal(normalizeOutcome('accepted'), 'accepted');
  assert.equal(normalizeOutcome('awaiting'), 'awaiting');
  assert.equal(normalizeOutcome('reused'), 'reused');
  assert.equal(normalizeOutcome('refused'), 'refused');
  assert.equal(normalizeOutcome('unknown'), 'unknown');
  assert.equal(normalizeOutcome('ok'), 'unknown');
  assert.equal(normalizeOutcome(null), 'unknown');
});

test('sanitizeDisplayName strips paths, URLs, query strings, bidi and truncates', () => {
  const fallback = 'download';
  assert.equal(sanitizeDisplayName('C:\\Users\\alice\\Downloads\\report.pdf', fallback), 'report.pdf');
  assert.equal(sanitizeDisplayName('/home/alice/secret/archive.tar.gz', fallback), 'archive.tar.gz');
  assert.equal(sanitizeDisplayName('https://cdn.test/a/b.iso?token=secret123&sig=xyz', fallback), fallback);
  assert.equal(sanitizeDisplayName('file\u202Efdp.exe', fallback), 'filefdp.exe');
  assert.equal(sanitizeDisplayName('  \n	  ', fallback), fallback);

  const longName = 'very-long-release-archive-name-that-should-be-truncated-cleanly-2026.tar.gz';
  const truncated = sanitizeDisplayName(longName, fallback, 32);
  assert.ok(truncated.length <= 32, truncated);
  assert.ok(truncated.endsWith('.gz'), truncated);
});

test('sanitizeSummary drops address, path, headers, cookies and rejects invalid numbers', () => {
  const clean = sanitizeSummary({
    ref: 'opaque-1',
    name: 'C:\\Users\\me\\video.mp4',
    url: 'https://private.test/v?token=abc',
    path: 'C:\\Users\\me\\Downloads\\video.mp4',
    headers: { Cookie: 'sid=secret' },
    state: 'running',
    received: 512,
    total: 1024,
    speed: 256,
    eta: 2,
    actions: ['pause'],
    rev: 4,
  }, 'file');
  assert.deepEqual(Object.keys(clean).sort(), ['eta', 'name', 'received', 'ref', 'rev', 'speed', 'state', 'total']);
  assert.equal(clean.name, 'video.mp4');
  assert.equal(clean.url, undefined);
  assert.equal(clean.path, undefined);
  assert.equal(clean.headers, undefined);
  assert.equal(clean.rev, 4);

  const unknown = sanitizeSummary({
    ref: 'opaque-2',
    name: 'stream.bin',
    state: 'made_up',
    received: -5,
    total: 0,
    speed: NaN,
    eta: Infinity,
    rev: -1,
  }, 'file');
  assert.equal(unknown.state, 'unknown');
  assert.equal(unknown.received, 0);
  assert.equal(unknown.total, null);
  assert.equal(unknown.speed, null);
  assert.equal(unknown.eta, null);
  assert.equal(unknown.rev, 0);
});

test('formatProgressText uses real numbers only and never invents speed or percentage', () => {
  const msg = (k, f = '') => enMessages[k]?.message || f;
  assert.equal(formatProgressText({ state: 'queued', received: 0, total: null, speed: null }, msg), 'Queued');
  assert.equal(formatProgressText({ state: 'probing', received: 0, total: null, speed: null }, msg), 'Getting details');
  // Unknown total: show received bytes, NO percentage
  const noTotal = formatProgressText({ state: 'running', received: 2048, total: null, speed: null }, msg);
  assert.ok(noTotal.includes('2 KB'), noTotal);
  assert.equal(noTotal.includes('%'), false, noTotal);
  assert.equal(noTotal.includes('/s'), false, noTotal);
  // Known total and speed: real speed + real integer percentage
  const withTotal = formatProgressText({ state: 'running', received: 120, total: 1000, speed: 23 * 1024 * 1024 }, msg);
  assert.ok(withTotal.includes('23 MB/s'), withTotal);
  assert.ok(withTotal.includes('12%'), withTotal);
  assert.equal(formatProgressText({ state: 'running', received: 0, total: null, speed: 0 }, msg).includes('/s'), false);
  // Done / failed / paused / merging
  assert.equal(formatProgressText({ state: 'merging', received: 10, total: 10, speed: null }, msg), 'Finishing');
  assert.equal(formatProgressText({ state: 'done', received: 10, total: 10, speed: null }, msg), 'Completed');
  assert.equal(formatProgressText({ state: 'failed', received: 10, total: 10, speed: null }, msg), 'Failed');
  assert.equal(formatProgressText({ state: 'paused', received: 10, total: 10, speed: null }, msg), 'Paused');
});

// --- 02A-02D SW router behavior ---------------------------------------------

test('02D modes: standard avoids duplicate card, quiet sends card, silent uses badge only', async () => {
  const h = makeRouterHarness();

  await h.router.setMode('standard');
  h.router.registerOrigin({ correlation: 'c-std', tabId: 1, documentId: 'doc-1', url: 'https://site.test/a' });
  const rStd = await h.router.emitReceipt({ correlation: 'c-std', outcome: 'accepted', ref: 't1' }, { ref: 't1', name: 'a.zip', state: 'queued', received: 0, total: null, speed: null, eta: null, actions: [], rev: 1 });
  assert.equal(rStd.shown, false);
  assert.equal(h.sent.length, 0);

  await h.router.setMode('quiet');
  h.router.registerOrigin({ correlation: 'c-quiet', tabId: 1, documentId: 'doc-1', url: 'https://site.test/a' });
  const rQuiet = await h.router.emitReceipt({ correlation: 'c-quiet', outcome: 'accepted', ref: 't2' }, { ref: 't2', name: 'b.zip', state: 'running', received: 120, total: 1000, speed: 1024, eta: 1, actions: [], rev: 1 });
  assert.equal(rQuiet.shown, true);
  assert.equal(rQuiet.channel, 'page');
  assert.equal(h.sent.length, 1);
  assert.deepEqual(h.sent[0].target, { tabId: 1, documentId: 'doc-1', frameId: 0 });
  assert.equal(h.sent[0].message.desktopMayShow, true);

  await h.router.setMode('silent');
  h.router.registerOrigin({ correlation: 'c-sil', tabId: 1, documentId: 'doc-1', url: 'https://site.test/a' });
  const rSil = await h.router.emitReceipt({ correlation: 'c-sil', outcome: 'accepted', ref: 't3' }, { ref: 't3', name: 'c.zip', state: 'queued', received: 0, total: null, speed: null, eta: null, actions: [], rev: 1 });
  assert.equal(rSil.channel, 'badge');
  assert.equal(h.sent.length, 1);
  assert.ok(h.badges.length >= 1);
});

test('02C desktop-window honesty: desktopMayShow clears only when host advertises support', async () => {
  const oldHost = makeRouterHarness({ desktopQuietSupported: false });
  await oldHost.router.setMode('quiet');
  oldHost.router.registerOrigin({ correlation: 'c-old', tabId: 1, documentId: 'd1', url: 'https://site.test/' });
  await oldHost.router.emitReceipt({ correlation: 'c-old', outcome: 'accepted', ref: 't1' });
  assert.equal(oldHost.sent[0].message.desktopMayShow, true);

  const newHost = makeRouterHarness({ desktopQuietSupported: true });
  await newHost.router.setMode('quiet');
  newHost.router.registerOrigin({ correlation: 'c-new', tabId: 1, documentId: 'd1', url: 'https://site.test/' });
  await newHost.router.emitReceipt({ correlation: 'c-new', outcome: 'accepted', ref: 't2' });
  assert.equal(newHost.sent[0].message.desktopMayShow, false);
});

test('02C fast clicks merge into added 3 downloads without stacking cards', async () => {
  const h = makeRouterHarness();
  await h.router.setMode('quiet');
  for (let i = 1; i <= 3; i++) {
    h.router.registerOrigin({ correlation: `c-${i}`, tabId: 7, documentId: 'd7', url: 'https://site.test/' });
    await h.router.emitReceipt(
      { correlation: `c-${i}`, outcome: 'accepted', ref: `t-${i}` },
      { ref: `t-${i}`, name: `file-${i}.zip`, state: 'queued', received: 0, total: null, speed: null, eta: null, actions: [], rev: 1 },
    );
    h.advance(200);
  }
  assert.equal(h.sent.length, 3);
  assert.equal(h.sent[0].message.count, 1);
  assert.equal(h.sent[1].message.count, 2);
  assert.equal(h.sent[2].message.count, 3);
  assert.equal(h.sent[2].message.title, 'Added 3 downloads');
  assert.equal(h.sent[2].message.ttlMs, FEEDBACK_TTL_MS);
  assert.ok(MERGE_WINDOW_MS >= 1000);

  // After the merge window expires, a new click starts a fresh batch of 1.
  h.advance(MERGE_WINDOW_MS + 500);
  h.router.registerOrigin({ correlation: 'c-4', tabId: 7, documentId: 'd7', url: 'https://site.test/' });
  await h.router.emitReceipt({ correlation: 'c-4', outcome: 'accepted', ref: 't-4' });
  assert.equal(h.sent[3].message.count, 1);
});

test('02C restricted pages, closed tabs, navigation and send errors fall back to badge without leaking', async () => {
  const h = makeRouterHarness({
    sendToDocument: async (target, message) => {
      if (target.tabId === 3) throw new Error('no receiver');
      h.sent.push({ target, message });
      return true;
    },
  });
  await h.router.setMode('quiet');

  // Restricted page
  h.router.registerOrigin({ correlation: 'c-chrome', tabId: 1, documentId: 'd1', url: 'chrome://settings' });
  const r1 = await h.router.emitReceipt({ correlation: 'c-chrome', outcome: 'awaiting', ref: 't1' });
  assert.equal(r1.channel, 'badge');
  assert.equal(h.sent.length, 0);

  // Tab navigated away before receipt arrives
  h.router.registerOrigin({ correlation: 'c-nav', tabId: 2, documentId: 'd2-old', url: 'https://a.test/' });
  h.router.onTabReset(2);
  const r2 = await h.router.emitReceipt({ correlation: 'c-nav', outcome: 'accepted', ref: 't2' });
  assert.equal(r2.channel, 'badge');
  assert.equal(h.sent.length, 0);

  // Tab closed before receipt arrives
  h.router.registerOrigin({ correlation: 'c-closed', tabId: 4, documentId: 'd4', url: 'https://b.test/' });
  h.router.onTabClosed(4);
  const r3 = await h.router.emitReceipt({ correlation: 'c-closed', outcome: 'accepted', ref: 't3' });
  assert.equal(r3.channel, 'badge');
  assert.equal(h.sent.length, 0);

  // Content script unreachable / disconnected
  h.router.registerOrigin({ correlation: 'c-err', tabId: 3, documentId: 'd3', url: 'https://c.test/' });
  const r4 = await h.router.emitReceipt({ correlation: 'c-err', outcome: 'unknown', ref: null });
  assert.equal(r4.channel, 'badge');
  assert.equal(h.sent.length, 0);
  assert.ok(h.badges.length >= 3);
  // Badge never contains filename or URL
  for (const b of h.badges) {
    assert.equal(String(b.text || '').includes('http'), false);
    assert.equal(String(b.title || '').includes('http'), false);
    assert.equal(String(b.title || '').includes('secret'), false);
  }
});

test('02B awaiting keeps toolbar badge after card disappears and never leaks cross-tab', async () => {
  const h = makeRouterHarness();
  await h.router.setMode('quiet');
  h.router.registerOrigin({ correlation: 'c-await', tabId: 10, documentId: 'd10', url: 'https://site.test/' });
  const res = await h.router.emitReceipt(
    { correlation: 'c-await', outcome: 'awaiting', ref: 't-await' },
    { ref: 't-await', name: 'secret-doc.pdf', state: 'awaiting', received: 0, total: 5000, speed: null, eta: null, actions: ['confirm', 'cancel'], rev: 1 },
  );
  assert.equal(res.channel, 'page');
  assert.equal(h.sent[0].target.tabId, 10);
  assert.equal(h.sent[0].message.outcome, 'awaiting');
  assert.equal(h.sent[0].message.actions, undefined); // no page-side confirm button in batch 1
  assert.ok(h.sent[0].message.detail.toLowerCase().includes('toolbar'));
  assert.equal(h.router.awaitingCount(), 1);

  // Wait well past TTL (card disappears on page)
  h.advance(FEEDBACK_TTL_MS * 3);
  assert.equal(h.router.awaitingCount(), 1);
  assert.equal(h.activeTimers(), 0);

  // Updating a task summary after resolving clears awaiting count.
  await h.router.updateTaskSummary({ ref: 't-await', name: 'secret-doc.pdf', state: 'queued', received: 0, total: 5000, speed: null, eta: null, actions: [], rev: 2 });
  assert.equal(h.router.awaitingCount(), 0);
});

test('SW restart dedupes receipt by correlation: at most one notice per receipt', async () => {
  const session = makeMemoryStorage();
  const local = makeMemoryStorage();
  const first = makeRouterHarness({ session, local });
  await first.router.setMode('quiet');
  first.router.registerOrigin({ correlation: 'c-once', tabId: 5, documentId: 'd5', url: 'https://site.test/' });
  const r1 = await first.router.emitReceipt({ correlation: 'c-once', outcome: 'accepted', ref: 't1' });
  assert.equal(r1.duplicate, false);
  assert.equal(first.sent.length, 1);

  // Simulate service worker restart: fresh router sharing the same chrome.storage.session
  const second = makeRouterHarness({ session, local });
  second.router.registerOrigin({ correlation: 'c-once', tabId: 5, documentId: 'd5', url: 'https://site.test/' });
  const r2 = await second.router.emitReceipt({ correlation: 'c-once', outcome: 'accepted', ref: 't1' });
  assert.equal(r2.duplicate, true);
  assert.equal(r2.shown, false);
  assert.equal(second.sent.length, 0);
});

test('receipt documentId mismatch is rejected and never routed to wrong document', async () => {
  const h = makeRouterHarness();
  await h.router.setMode('quiet');
  h.router.registerOrigin({ correlation: 'c-doc', tabId: 8, documentId: 'd-orig', url: 'https://site.test/' });
  const r = await h.router.emitReceipt({ correlation: 'c-doc', documentId: 'd-other', outcome: 'accepted', ref: 't1' });
  assert.equal(r.shown, false);
  assert.equal(r.channel, 'badge');
  assert.equal(h.sent.length, 0);
});

test('feedback failure never throws or triggers any capture/download call', async () => {
  let captures = 0;
  const h = makeRouterHarness({
    sendToDocument: async () => { throw new Error('boom'); },
    setBadge: async () => { throw new Error('badge boom'); },
  });
  await h.router.setMode('quiet');
  // Simulate caller wrapping capture then calling feedback
  const fakeCapture = async () => {
    captures += 1;
    return { correlation: 'c-safe', outcome: 'accepted', ref: 't1' };
  };
  const receipt = await fakeCapture();
  h.router.registerOrigin({ correlation: 'c-safe', tabId: 1, documentId: 'd1', url: 'https://site.test/' });
  const res = await h.router.emitReceipt(receipt);
  assert.equal(captures, 1);
  assert.equal(res.shown, false);
  assert.equal(res.error, 'feedback_failed');
});

test('refused and unknown receipts never claim Sluice is downloading', async () => {
  const h = makeRouterHarness();
  await h.router.setMode('quiet');
  h.router.registerOrigin({ correlation: 'c-ref', tabId: 2, documentId: 'd2', url: 'https://site.test/' });
  await h.router.emitReceipt(
    { correlation: 'c-ref', outcome: 'refused', ref: null },
    { ref: 't-stale', name: 'x.zip', state: 'running', received: 500, total: 1000, speed: 500, eta: 1, actions: [], rev: 1 },
  );
  assert.equal(h.sent[0].message.outcome, 'refused');
  assert.equal(h.sent[0].message.title, 'Chrome will download this instead');
  assert.equal(h.sent[0].message.detail.includes('500'), false);

  h.router.registerOrigin({ correlation: 'c-unk', tabId: 2, documentId: 'd2', url: 'https://site.test/' });
  await h.router.emitReceipt({ correlation: 'c-unk', outcome: 'unknown', ref: null });
  assert.equal(h.sent[1].message.outcome, 'unknown');
  assert.equal(h.sent[1].message.title, 'Status unknown');
});

test('handleMessage rejects forged non-extension senders for mode changes', async () => {
  const h = makeRouterHarness();
  await h.router.setMode('quiet');
  const res = await h.router.handleModeMessage({ type: 'setFeedbackMode', mode: 'silent' }, { ownPage: false });
  assert.equal(res.mode, 'quiet');
  assert.equal(await h.router.getMode(), 'quiet');
  const ok = await h.router.handleModeMessage({ type: 'setFeedbackMode', mode: 'silent' }, { ownPage: true });
  assert.equal(ok.mode, 'silent');
});

// --- content/feedback.js isolated UI tests -----------------------------------

test('content card uses closed shadow root, click-through, no focus APIs, no confirm button, polite live region', () => {
  const ui = makeContentHarness({ messages: enMessages });
  ui.emit({
    type: 'feedbackNotice',
    correlation: 'c-ui-1',
    rev: 1,
    outcome: 'awaiting',
    title: 'Waiting for confirmation',
    detail: 'Open Sluice in the toolbar to confirm or cancel',
    name: 'https://cdn.test/movie.mp4?token=leakme',
    desktopMayShow: true,
    ttlMs: 3000,
  });
  const host = ui.host();
  assert.ok(host, 'host mounted');
  assert.equal(host.shadowRoot, null, 'shadow root must be closed');
  assert.equal(ui.doc._shadowCalls[0].mode, 'closed');
  assert.deepEqual(ui.doc._focusCalls, [], 'no focus/select/scroll calls allowed');

  const shadow = ui.shadow();
  const css = shadow.children.find((c) => c.tagName === 'STYLE').textContent;
  assert.ok(css.includes('pointer-events: none'), css);
  assert.ok(css.includes('prefers-reduced-motion'), css);
  assert.ok(css.includes('prefers-color-scheme: dark'), css);
  assert.ok(css.includes('right: 12px'), css);
  assert.ok(css.includes('top: 12px'), css);
  // No blue/purple accent or gradients
  assert.equal(/linear-gradient|radial-gradient/i.test(css), false);

  // No interactive buttons or links in batch 1
  const interactive = shadow.querySelectorAll((el) => ['BUTTON', 'A', 'INPUT', 'SELECT'].includes(el.tagName));
  assert.equal(interactive.length, 0);

  // Polite screen-reader region only
  const live = shadow.querySelectorAll((el) => el.getAttribute('aria-live') === 'polite');
  assert.equal(live.length, 1);
  assert.equal(shadow.querySelectorAll((el) => el.getAttribute('aria-live') === 'assertive').length, 0);

  // URL with token must never appear in rendered text
  assert.equal(shadow.textContent.includes('leakme'), false);
  assert.equal(shadow.textContent.includes('https://'), false);
  // Honest desktop note present when desktopMayShow is true
  assert.ok(shadow.textContent.includes(enMessages.feedbackDesktopMayShow.message));

  // Auto-dismiss after ~3s + 140ms exit choreography and clean timer
  ui.advance(3200);
  assert.equal(host.hidden, true);
  assert.equal(ui.activeTimers(), 0);
});

test('content card ignores forged senders, stale revisions and moves into fullscreen element', () => {
  const ui = makeContentHarness();
  // Forged sender without runtime id
  ui.emit({ type: 'feedbackNotice', correlation: 'c-bad', rev: 1, title: 'Injected' }, { id: 'evil-ext' });
  assert.equal(ui.host(), null);

  // Valid notice
  ui.emit({ type: 'feedbackNotice', correlation: 'c-fs', rev: 2, outcome: 'accepted', title: 'Downloading', detail: '12%', name: 'a.zip', ttlMs: 3000 });
  const host = ui.host();
  assert.ok(host);
  // Stale rev must not overwrite newer state
  ui.emit({ type: 'feedbackNotice', correlation: 'c-fs', rev: 1, outcome: 'accepted', title: 'Stale', detail: '1%', name: 'a.zip', ttlMs: 3000 });
  assert.equal(ui.shadow().textContent.includes('Stale'), false);
  assert.ok(ui.shadow().textContent.includes('12%'));

  // Fullscreen element reparenting without focus calls
  const player = ui.doc.createElement('div');
  ui.doc.fullscreenElement = player;
  ui.doc.dispatch('fullscreenchange');
  assert.equal(host.parentNode, player);
  assert.deepEqual(ui.doc._focusCalls, []);
});

test('content card keeps zh_CN feedback text clean and exclamation-free', () => {
  const keys = Object.keys(enMessages).filter((k) => k.startsWith('feedback'));
  assert.ok(keys.length >= 10, 'feedback locale keys should be defined');
  for (const k of keys) {
    assert.ok(k in zhMessages, `zh_CN missing ${k}`);
    assert.equal(/[!！]/.test(zhMessages[k].message), false);
    assert.equal(/[!]/.test(enMessages[k].message), false);
  }
});

test('feedback modules never touch capture, downloads, cookies, webRequest or scripting', () => {
  const swSrc = fs.readFileSync(path.join(extRoot, 'sw', 'feedback.js'), 'utf8');
  const combined = swSrc + '\n' + contentSource;
  for (const forbidden of [
    'sendCapture', 'chrome.downloads', 'chrome.cookies', 'chrome.webRequest',
    'chrome.scripting', 'fetch(', 'XMLHttpRequest', '.focus(', '.select(', 'scrollIntoView',
  ]) {
    assert.equal(combined.includes(forbidden), false, `forbidden reference ${forbidden}`);
  }
});

// --- Hostile self-review regression tests ------------------------------------

test('review: incognito origins are rejected and never receive page notices or tab badges', async () => {
  const h = makeRouterHarness();
  await h.router.setMode('quiet');
  const accepted = h.router.registerOrigin({
    correlation: 'c-incog',
    tabId: 9,
    documentId: 'd-incog',
    url: 'https://private.test/',
    incognito: true,
  });
  assert.equal(accepted, false);
  const res = await h.router.emitReceipt({ correlation: 'c-incog', outcome: 'accepted', ref: 't-incog' });
  assert.equal(res.shown, false);
  assert.equal(h.sent.length, 0);
  for (const b of h.badges) {
    assert.notEqual(b.tabId, 9);
  }
});

test('review: awaiting badge uses global tabId so resolving clears it consistently', async () => {
  const h = makeRouterHarness();
  await h.router.setMode('quiet');
  h.router.registerOrigin({ correlation: 'c-aw-global', tabId: 10, documentId: 'd10', url: 'https://site.test/' });
  await h.router.emitReceipt({ correlation: 'c-aw-global', outcome: 'awaiting', ref: 't-aw-1' });
  const setBadges = h.badges.filter((b) => b.kind === 'awaiting');
  assert.ok(setBadges.length >= 1);
  assert.ok(setBadges.every((b) => b.tabId === -1), `expected global awaiting badge, got ${JSON.stringify(setBadges)}`);

  await h.router.updateTaskSummary({ ref: 't-aw-1', state: 'queued', received: 0, total: 100, speed: null, eta: null, actions: [], rev: 2 });
  const lastBadge = h.badges[h.badges.length - 1];
  assert.equal(lastBadge.tabId, -1);
  assert.equal(lastBadge.text, '');
});

test('review: sanitizeDisplayName rejects trailing-slash directories', () => {
  assert.equal(sanitizeDisplayName('C:\\Users\\alice\\Downloads\\', 'download'), 'download');
  assert.equal(sanitizeDisplayName('/home/alice/secret/', 'download'), 'download');
});

test('review: tab reset during async storage read prevents sending to stale document', async () => {
  let releaseGet;
  const getGate = new Promise((resolve) => { releaseGet = resolve; });
  const slowLocal = makeMemoryStorage({ feedbackMode: 'quiet' });
  const origGet = slowLocal.get.bind(slowLocal);
  let gated = false;
  slowLocal.get = async (keys) => {
    if (!gated) {
      gated = true;
      await getGate;
    }
    return origGet(keys);
  };
  const h = makeRouterHarness({ local: slowLocal });
  slowLocal.get = async (keys) => {
    if (!gated) {
      gated = true;
      // Tab navigates away AFTER origins was already read into a local variable.
      h.router.onTabReset(7);
      await getGate;
    }
    return origGet(keys);
  };
  h.router.registerOrigin({ correlation: 'c-race', tabId: 7, documentId: 'd7-old', url: 'https://site.test/' });
  const pending = h.router.emitReceipt({ correlation: 'c-race', outcome: 'accepted', ref: 't-race' });
  releaseGet();
  const res = await pending;
  assert.equal(res.shown, false);
  assert.equal(res.channel, 'badge');
  assert.equal(h.sent.length, 0);
});

test('review: transient session.get error does not permanently disable restart dedupe', async () => {
  const backing = makeMemoryStorage({ feedbackSeen: ['c-before-restart'] });
  let failOnce = true;
  const flakySession = {
    async get(keys) {
      if (failOnce) {
        failOnce = false;
        throw new Error('transient');
      }
      return backing.get(keys);
    },
    set: backing.set.bind(backing),
    remove: backing.remove.bind(backing),
  };
  const h = makeRouterHarness({ session: flakySession });
  await h.router.setMode('quiet');
  h.router.registerOrigin({ correlation: 'c-first', tabId: 1, documentId: 'd1', url: 'https://site.test/' });
  await h.router.emitReceipt({ correlation: 'c-first', outcome: 'accepted', ref: 't1' });

  h.router.registerOrigin({ correlation: 'c-before-restart', tabId: 1, documentId: 'd1', url: 'https://site.test/' });
  const r2 = await h.router.emitReceipt({ correlation: 'c-before-restart', outcome: 'accepted', ref: 't2' });
  assert.equal(r2.duplicate, true);
  assert.equal(r2.shown, false);
});

test('review: content card rejects empty/URL-only title without mounting and rejects sender.tab', () => {
  const ui = makeContentHarness();
  ui.emit({ type: 'feedbackNotice', correlation: 'c-tab-sender', rev: 1, title: 'Injected' }, { id: 'ext-id-123', tab: { id: 1 } });
  assert.equal(ui.host(), null);

  ui.emit({ type: 'feedbackNotice', correlation: 'c-url-title', rev: 5, title: 'https://evil.test/?secret=1' });
  assert.equal(ui.host(), null);

  // Lower rev valid message on same batch must still display because rejected notice did not advance rev.
  ui.emit({ type: 'feedbackNotice', correlation: 'c-valid-after', batchId: 'c-url-title', rev: 1, outcome: 'accepted', title: 'Added to Sluice', ttlMs: 3000 });
  assert.ok(ui.host());
  assert.equal(ui.host().hidden, false);
});

test('review: screen reader announces a new download after the previous card hides', () => {
  const ui = makeContentHarness();
  ui.emit({ type: 'feedbackNotice', correlation: 'c-sr-1', rev: 1, count: 1, outcome: 'accepted', title: 'Added to Sluice', name: 'a.zip', ttlMs: 3000 });
  const live = ui.shadow().querySelectorAll((el) => el.getAttribute('aria-live') === 'polite')[0];
  assert.ok(live.textContent.includes('Added to Sluice'));
  ui.advance(3200);
  assert.equal(live.textContent, '');

  // Same outcome, title and count after auto-dismiss must re-announce.
  ui.emit({ type: 'feedbackNotice', correlation: 'c-sr-2', rev: 2, count: 1, outcome: 'accepted', title: 'Added to Sluice', name: 'b.zip', ttlMs: 3000 });
  assert.ok(live.textContent.includes('b.zip'), `expected new announcement, got ${JSON.stringify(live.textContent)}`);
});

// --- Reviewer round 2 regression tests -------------------------------------

test('r2: factory recordCapture handles background.js capture shapes (ok, declined, timeout, awaiting)', async () => {
  const h = makeRouterHarness();
  await h.router.setMode('quiet');
  assert.equal(typeof h.router.recordCapture, 'function');

  const origin = (correlation, tabId = 1, documentId = 'd1') => ({
    correlation,
    tabId,
    documentId,
    frameId: 0,
    url: 'https://site.test/files',
    incognito: false,
  });

  // Reply::Ok from host.js
  const okRes = await h.router.recordCapture(
    origin('bg-ok'),
    { outcome: 'accept', message: { reply: 'ok', id: 'task-ok' } },
    { ref: 'task-ok', name: 'ok.zip', state: 'queued', received: 0, total: null, speed: null, eta: null, rev: 1 },
  );
  assert.equal(okRes.outcome, 'accepted');
  assert.equal(okRes.channel, 'page');

  // Reply::Task with awaiting state (future desktop shape)
  const awRes = await h.router.recordCapture(
    origin('bg-aw'),
    { outcome: 'accept', message: { reply: 'task', task: { id: 'task-aw', state: 'awaiting_confirm' } } },
    { ref: 'task-aw', name: 'aw.zip', state: 'awaiting', received: 0, total: null, speed: null, eta: null, rev: 1 },
  );
  assert.equal(awRes.outcome, 'awaiting');
  assert.equal(h.router.awaitingCount(), 1);

  // Explicit awaiting outcome shape
  const aw2Res = await h.router.recordCapture(
    origin('bg-aw2'),
    { outcome: 'awaiting', ref: 'task-aw2' },
  );
  assert.equal(aw2Res.outcome, 'awaiting');
  assert.equal(h.router.awaitingCount(), 2);

  // Reply::Declined from host.js
  const decRes = await h.router.recordCapture(
    origin('bg-dec'),
    { outcome: 'decline', message: { reply: 'declined', reason: 'disabled' } },
    { ref: 'task-dec', name: 'secret.zip', state: 'running', received: 50, total: 100, speed: 1024, rev: 1 },
  );
  assert.equal(decRes.outcome, 'refused');
  const decMsg = h.sent.find((s) => s.message.correlation === 'bg-dec').message;
  assert.equal(decMsg.title, 'Chrome will download this instead');
  assert.equal(decMsg.name, '');

  // Timeout / disconnect / error from host.js -> unknown, never accepted
  for (const rawOutcome of ['timeout', 'disconnect', 'error', 'invalid']) {
    const corr = `bg-${rawOutcome}`;
    const res = await h.router.recordCapture(origin(corr), { outcome: rawOutcome });
    assert.equal(res.outcome, 'unknown', rawOutcome);
    const msg = h.sent.find((s) => s.message.correlation === corr).message;
    assert.equal(msg.title, 'Status unknown', rawOutcome);
  }
});

test('r2: content script adds no DOM, no extra listeners and no timers before first message', () => {
  const ui = makeContentHarness();
  assert.equal(ui.doc.documentElement.children.length, 0);
  assert.equal(ui.host(), null);
  assert.equal(ui.doc._shadowCalls.length, 0);
  assert.equal(ui.doc.listenerCount(), 0, 'no document listeners (including fullscreenchange) before first message');
  assert.equal(ui.runtimeListenerCount(), 1, 'only chrome.runtime.onMessage listener registered');
  assert.equal(ui.activeTimers(), 0);
  assert.deepEqual(ui.doc._focusCalls, []);
});

test('r2: revoking consent removes in-flight card and ignores later notices in content script', () => {
  const ui = makeContentHarness();
  ui.emit({ type: 'feedbackNotice', correlation: 'c-before-revoke', rev: 1, outcome: 'accepted', title: 'Added to Sluice', name: 'a.zip', ttlMs: 3000 });
  assert.ok(ui.host());
  assert.equal(ui.activeTimers(), 1);
  assert.equal(ui.doc.listenerCount('fullscreenchange'), 1);

  // Untrusted sender must NOT be able to clear/disable the card.
  ui.emit({ type: 'feedbackClear' }, { id: 'evil-ext' });
  assert.ok(ui.host());
  ui.emit({ type: 'feedbackClear' }, { id: 'ext-id-123', tab: { id: 1 } });
  assert.ok(ui.host());

  // Trusted SW revoke removes card, cancels timer, detaches listener.
  ui.emit({ type: 'feedbackClear' });
  assert.equal(ui.host(), null);
  assert.equal(ui.doc.documentElement.children.length, 0);
  assert.equal(ui.activeTimers(), 0);
  assert.equal(ui.doc.listenerCount('fullscreenchange'), 0);

  // Later messages after consent revoke are ignored.
  ui.emit({ type: 'feedbackNotice', correlation: 'c-after-revoke', rev: 2, outcome: 'accepted', title: 'Added to Sluice', name: 'b.zip', ttlMs: 3000 });
  assert.equal(ui.host(), null);
  assert.equal(ui.activeTimers(), 0);
});

test('r2: SW router fails closed without consent, re-checks before sending and clears on revoke', async () => {
  // Missing isAllowed must fail closed.
  const defaultRouter = createFeedbackRouter({
    session: makeMemoryStorage(),
    local: makeMemoryStorage({ feedbackMode: 'quiet' }),
    sendToDocument: async () => { throw new Error('must not send without consent'); },
    setBadge: async () => { throw new Error('must not badge without consent'); },
  });
  defaultRouter.registerOrigin({ correlation: 'c-def', tabId: 1, documentId: 'd1', url: 'https://site.test/' });
  const defRes = await defaultRouter.emitReceipt({ correlation: 'c-def', outcome: 'accepted', ref: 't1' });
  assert.equal(defRes.shown, false);
  assert.equal(defRes.channel, 'none');

  // Consent revoked during async local.get prevents sendToDocument and badge.
  let allowed = true;
  let releaseGet;
  const gate = new Promise((r) => { releaseGet = r; });
  const slowLocal = makeMemoryStorage({ feedbackMode: 'quiet' });
  const origGet = slowLocal.get.bind(slowLocal);
  let gated = false;
  slowLocal.get = async (keys) => {
    if (!gated) {
      gated = true;
      allowed = false;
      await gate;
    }
    return origGet(keys);
  };
  const h = makeRouterHarness({ local: slowLocal, isAllowed: async () => allowed });
  h.router.registerOrigin({ correlation: 'c-rev-mid', tabId: 5, documentId: 'd5', url: 'https://site.test/' });
  const pending = h.router.emitReceipt({ correlation: 'c-rev-mid', outcome: 'awaiting', ref: 't-rev' });
  releaseGet();
  const midRes = await pending;
  assert.equal(midRes.shown, false);
  assert.equal(midRes.channel, 'none');
  assert.equal(h.sent.length, 0);
  assert.equal(h.badges.length, 0);

  // updateTaskSummary also respects consent.
  const sumRes = await h.router.updateTaskSummary({ ref: 't-rev-2', state: 'awaiting', rev: 1 });
  assert.equal(sumRes.awaitingCount, 0);
  assert.equal(h.badges.length, 0);

  // revokeConsent sends feedbackClear to active origins and clears awaiting.
  allowed = true;
  const clearMsgs = [];
  const h2 = makeRouterHarness({
    isAllowed: async () => allowed,
    sendToDocument: async (target, message) => {
      clearMsgs.push({ target, message });
      return true;
    },
  });
  await h2.router.setMode('quiet');
  h2.router.registerOrigin({ correlation: 'c-live', tabId: 8, documentId: 'd8', url: 'https://site.test/' });
  await h2.router.updateTaskSummary({ ref: 't-live', state: 'awaiting', rev: 1 });
  assert.equal(typeof h2.router.revokeConsent, 'function');
  await h2.router.revokeConsent();
  assert.ok(clearMsgs.some((m) => m.target.tabId === 8 && m.target.documentId === 'd8' && m.message.type === 'feedbackClear'));
  assert.equal(h2.router.awaitingCount(), 0);
});

test('r2: forged senders and hostile name, ttl, progress and byte inputs are neutralized', () => {
  const ui = makeContentHarness();
  // Another extension (sender.id differs)
  ui.emit({ type: 'feedbackNotice', correlation: 'c-ext', rev: 1, outcome: 'accepted', title: 'Evil' }, { id: 'another-extension-id' });
  assert.equal(ui.host(), null);
  // Frame with sender.tab set
  ui.emit({ type: 'feedbackNotice', correlation: 'c-frame', rev: 1, outcome: 'accepted', title: 'Evil' }, { id: 'ext-id-123', tab: { id: 3 } });
  assert.equal(ui.host(), null);

  // Oversized name, RTL override, javascript:, file path
  const huge = `${'a'.repeat(5000)}.zip`;
  const trunc = sanitizeDisplayName(huge, 'fallback');
  assert.ok(trunc.length <= 40 && trunc.endsWith('.zip'), trunc);

  const rtl = sanitizeDisplayName('report\u202egnp.exe', 'fallback');
  assert.equal(rtl.includes('\u202e'), false);

  assert.equal(sanitizeDisplayName('javascript:alert(1)', 'fallback'), 'fallback');
  assert.equal(sanitizeDisplayName('javascript://x', 'fallback'), 'fallback');
  assert.equal(sanitizeDisplayName('file:///C:/secret.txt', 'fallback'), 'fallback');
  assert.equal(sanitizeDisplayName('C:\\Users\\alice\\Downloads\\secret.pdf', 'fallback'), 'secret.pdf');
  assert.equal(sanitizeDisplayName('/home/alice/secret.pdf', 'fallback'), 'secret.pdf');

  // Same hostile names rendered inside content/feedback.js
  for (const [idx, badName] of [
    [1, huge],
    [2, 'report\u202egnp.exe'],
    [3, 'javascript:alert(1)'],
    [4, 'file:///C:/secret.txt'],
    [5, 'C:\\Users\\alice\\Downloads\\secret.pdf'],
    [6, '/home/alice/secret.pdf'],
  ]) {
    ui.emit({ type: 'feedbackNotice', correlation: `c-bad-name-${idx}`, rev: idx, outcome: 'accepted', title: 'Added to Sluice', name: badName, ttlMs: 3000 });
    const text = ui.shadow().textContent;
    assert.equal(text.includes('\u202e'), false);
    assert.equal(/javascript:/i.test(text), false);
    assert.equal(/file:\/\/\//i.test(text), false);
    assert.equal(text.includes('C:\\Users'), false);
    assert.equal(text.includes('/home/alice'), false);
    const nameEl = ui.shadow().querySelectorAll((el) => el.className === 'sf-name')[0];
    assert.ok(nameEl.textContent.length <= 40);
  }

  // Nonsense TTL values clamp to [1000, 10000] or default 3000
  for (const [i, ttl] of [[10, NaN], [11, Infinity], [12, -500], [13, 999_999_999], [14, 'fast'], [15, null]]) {
    ui.emit({ type: 'feedbackNotice', correlation: `c-ttl-${i}`, rev: i, outcome: 'accepted', title: 'Added to Sluice', ttlMs: ttl });
    const delay = ui.timerDelays[ui.timerDelays.length - 1];
    assert.ok(Number.isFinite(delay) && delay >= 1000 && delay <= 10000, `ttl ${String(ttl)} -> ${delay}`);
  }

  // NaN progress and negative bytes never leak NaN or negative values
  const pNan = formatProgressText({ state: 'running', received: NaN, total: NaN, speed: NaN, eta: NaN });
  assert.equal(pNan, 'Downloading');
  assert.equal(/NaN|Infinity|-/.test(pNan), false);

  const pNeg = formatProgressText({ state: 'running', received: -100, total: -50, speed: -10, eta: -5 });
  assert.equal(pNeg, 'Downloading');
  assert.equal(/NaN|Infinity|-/.test(pNeg), false);

  const sBad = sanitizeSummary({ ref: 't-bad', state: 'running', received: NaN, total: -50, speed: -10, eta: -1 });
  assert.equal(sBad.received, 0);
  assert.equal(sBad.total, null);
  assert.equal(sBad.speed, null);
  assert.equal(sBad.eta, null);
});

test('r2: SW restart with lost dedupe state never double-shows or re-shows finished task in live card', async () => {
  const ui = makeContentHarness();
  const bridgeSend = async (_target, message) => {
    ui.emit(message);
    return true;
  };

  // SW instance 1 shows a card for c-mid and finishes.
  const sw1 = makeRouterHarness({ sendToDocument: bridgeSend });
  await sw1.router.setMode('quiet');
  sw1.router.registerOrigin({ correlation: 'c-mid', tabId: 3, documentId: 'd3', url: 'https://site.test/' });
  const r1 = await sw1.router.emitReceipt(
    { correlation: 'c-mid', outcome: 'accepted', ref: 't-mid' },
    { ref: 't-mid', name: 'video.mp4', state: 'done', received: 100, total: 100, rev: 2 },
  );
  assert.equal(r1.shown, true);
  assert.equal(ui.host().hidden, false);

  // Card auto-hides after task finished.
  ui.advance(3200);
  assert.equal(ui.host().hidden, true);

  // SW restarts with session storage WIPED (dedupe state lost!).
  const sw2 = makeRouterHarness({ session: makeMemoryStorage(), local: makeMemoryStorage({ feedbackMode: 'quiet' }), sendToDocument: bridgeSend });
  sw2.router.registerOrigin({ correlation: 'c-mid', tabId: 3, documentId: 'd3', url: 'https://site.test/' });
  await sw2.router.emitReceipt(
    { correlation: 'c-mid', outcome: 'accepted', ref: 't-mid' },
    { ref: 't-mid', name: 'video.mp4', state: 'done', received: 100, total: 100, rev: 3 },
  );
  assert.equal(ui.host().hidden, true, 'finished task must not re-show after SW restart with lost dedupe state');
  assert.equal(ui.activeTimers(), 0);
});

test('r2: two captures with same correlation inside 3s show exactly one card', async () => {
  const h = makeRouterHarness();
  await h.router.setMode('quiet');
  h.router.registerOrigin({ correlation: 'c-dup-3s', tabId: 4, documentId: 'd4', url: 'https://site.test/' });

  const [a, b] = await Promise.all([
    h.router.emitReceipt({ correlation: 'c-dup-3s', outcome: 'accepted', ref: 't1' }, { ref: 't1', name: 'one.zip', state: 'queued', rev: 1 }),
    h.router.emitReceipt({ correlation: 'c-dup-3s', outcome: 'accepted', ref: 't1' }, { ref: 't1', name: 'one.zip', state: 'queued', rev: 1 }),
  ]);
  assert.equal(h.sent.length, 1);
  assert.equal(h.sent[0].message.count, 1);
  assert.equal([a, b].filter((r) => r.duplicate).length, 1);

  // Second call 1s later (still inside 3s window) also ignored.
  h.advance(1000);
  h.router.registerOrigin({ correlation: 'c-dup-3s', tabId: 4, documentId: 'd4', url: 'https://site.test/' });
  const c = await h.router.emitReceipt({ correlation: 'c-dup-3s', outcome: 'accepted', ref: 't1' });
  assert.equal(c.duplicate, true);
  assert.equal(h.sent.length, 1);
});

test('r2: reply for tab A after navigation to another origin never renders on new page', async () => {
  const h = makeRouterHarness();
  await h.router.setMode('quiet');
  h.router.registerOrigin({ correlation: 'c-nav-origin', tabId: 12, documentId: 'doc-origin-a', url: 'https://origin-a.test/' });
  // Tab navigates to another origin.
  h.router.onTabReset(12);
  const res = await h.router.emitReceipt({ correlation: 'c-nav-origin', outcome: 'accepted', ref: 't-a' });
  assert.equal(res.shown, false);
  assert.equal(res.channel, 'badge');
  assert.equal(h.sent.length, 0);

  // Even without onTabReset, documentId mismatch blocks rendering on the new document.
  h.router.registerOrigin({ correlation: 'c-doc-origin', tabId: 12, documentId: 'doc-origin-a', url: 'https://origin-a.test/' });
  const res2 = await h.router.emitReceipt({ correlation: 'c-doc-origin', documentId: 'doc-origin-b', outcome: 'accepted', ref: 't-b' });
  assert.equal(res2.shown, false);
  assert.equal(res2.channel, 'badge');
  assert.equal(h.sent.length, 0);
});

test('r2: unknown outcome never renders success wording in en or zh_CN', async () => {
  const banned = /success|successfully|added|done|downloaded|downloading|成功|已交给|已完成|下载中/i;
  for (const [label, dict] of [['en', enMessages], ['zh_CN', zhMessages]]) {
    for (const k of ['feedbackUnknown', 'feedbackAwaiting', 'feedbackAwaitingHint', 'feedbackAwaitingBadge']) {
      const msg = dict[k]?.message || '';
      assert.ok(msg.length > 0 && msg.length <= 60, `${label}.${k} length: ${msg}`);
      assert.equal(banned.test(msg), false, `${label}.${k} leaked success wording: ${msg}`);
    }
    const h = makeRouterHarness({ messages: dict });
    await h.router.setMode('quiet');
    h.router.registerOrigin({ correlation: `c-unk-${label}`, tabId: 2, documentId: 'd2', url: 'https://site.test/' });
    await h.router.emitReceipt(
      { correlation: `c-unk-${label}`, outcome: 'unknown', ref: 't-u' },
      { ref: 't-u', name: 'done.zip', state: 'done', received: 10, total: 10, rev: 1 },
    );
    const sentMsg = h.sent[0].message;
    assert.equal(sentMsg.title, dict.feedbackUnknown.message);
    assert.equal(banned.test(sentMsg.title + ' ' + sentMsg.detail), false);

    // Even if a caller passes misleading title with outcome=unknown, content card enforces neutral wording.
    const ui = makeContentHarness({ messages: dict });
    ui.emit({
      type: 'feedbackNotice',
      correlation: `c-unk-ui-${label}`,
      rev: 1,
      outcome: 'unknown',
      title: 'Downloaded successfully',
      detail: '100%',
      name: 'done.zip',
      ttlMs: 3000,
    });
    assert.equal(ui.shadow().textContent.includes(dict.feedbackUnknown.message), true);
    assert.equal(banned.test(ui.shadow().textContent), false);
  }
});

// --- Reviewer round 3 tests (wording, a11y, narrow 320px, contrast, Z3) ----

function hexLuminance(hex) {
  const h = hex.trim().replace(/^#/, '');
  const rgb = [0, 2, 4].map((i) => parseInt(h.slice(i, i + 2), 16) / 255);
  const lin = rgb.map((c) => (c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4));
  return 0.2126 * lin[0] + 0.7152 * lin[1] + 0.0722 * lin[2];
}

function contrastRatio(a, b) {
  const [hi, lo] = [hexLuminance(a), hexLuminance(b)].sort((x, y) => y - x);
  return (hi + 0.05) / (lo + 0.05);
}

function parseCssVars(block) {
  const vars = {};
  for (const m of block.matchAll(/(--sf-[a-z]+):\s*(#[0-9a-f]{6})/gi)) {
    vars[m[1]] = m[2];
  }
  return vars;
}

test('r3: every feedback locale key is non-empty, jargon-free and explains refused/unknown clearly', async () => {
  const enKeys = Object.keys(enMessages).filter((k) => k.startsWith('feedback')).sort();
  const zhKeys = Object.keys(zhMessages).filter((k) => k.startsWith('feedback')).sort();
  assert.deepEqual(enKeys, zhKeys);

  const jargon = /handshake|native|correlation|successfully/i;
  for (const k of enKeys) {
    const en = enMessages[k].message;
    const zh = zhMessages[k].message;
    assert.ok(en && en.trim().length > 0, `en.${k} empty`);
    assert.ok(zh && zh.trim().length > 0, `zh_CN.${k} empty`);
    assert.equal(jargon.test(en), false, `en.${k} contains jargon: ${en}`);
    assert.equal(/[!！]/.test(en + zh), false, `${k} contains exclamation`);
  }

  // refused tells the user Chrome will download instead
  assert.match(enMessages.feedbackRefused.message, /chrome/i);
  assert.match(enMessages.feedbackRefused.message, /download/i);
  assert.match(zhMessages.feedbackRefused.message, /Chrome/i);
  assert.match(zhMessages.feedbackRefused.message, /下载/);

  // unknown says it may or may not have started and points to the toolbar
  assert.ok('feedbackUnknownHint' in enMessages, 'feedbackUnknownHint required');
  assert.match(enMessages.feedbackUnknownHint.message, /may or may not/i);
  assert.match(enMessages.feedbackUnknownHint.message, /toolbar/i);
  assert.match(zhMessages.feedbackUnknownHint.message, /可能已开始或未开始/);
  assert.match(zhMessages.feedbackUnknownHint.message, /工具栏/);

  // unknown outcome includes the neutral hint in both SW and content script
  for (const [label, dict] of [['en', enMessages], ['zh_CN', zhMessages]]) {
    const h = makeRouterHarness({ messages: dict });
    await h.router.setMode('quiet');
    h.router.registerOrigin({ correlation: `c-r3-unk-${label}`, tabId: 2, documentId: 'd2', url: 'https://site.test/' });
    await h.router.emitReceipt({ correlation: `c-r3-unk-${label}`, outcome: 'unknown', ref: 't-u' });
    const msg = h.sent[0].message;
    assert.equal(msg.title, dict.feedbackUnknown.message);
    assert.equal(msg.detail, dict.feedbackUnknownHint.message);
    assert.equal(msg.name, '');

    const ui = makeContentHarness({ messages: dict });
    ui.emit({ ...msg, rev: 1 });
    assert.ok(ui.shadow().textContent.includes(dict.feedbackUnknownHint.message));
  }
});

test('r3: card CSS handles 320px viewport, long CJK/no-space names, dark contrast >= 4.5:1, reduced motion and no tabindex', () => {
  const ui = makeContentHarness();
  const longName = `${'测试下载文件'.repeat(20)}${'a'.repeat(120)}.zip`;
  ui.emit({ type: 'feedbackNotice', correlation: 'c-320', rev: 1, outcome: 'accepted', title: 'Added to Sluice', name: longName, ttlMs: 3000 });
  const host = ui.host();
  const shadow = ui.shadow();
  const css = shadow.children.find((c) => c.tagName === 'STYLE').textContent;

  assert.match(css, /max-width:\s*min\(320px/);
  assert.match(css, /overflow-wrap:\s*anywhere/);
  assert.match(css, /line-clamp:\s*2/);
  assert.match(css, /pointer-events:\s*none/);
  assert.match(css, /@media\s*\(prefers-reduced-motion:\s*reduce\)[\s\S]*transition:\s*none/);

  // Contrast check parsed directly from CSS custom properties for light and dark themes.
  const [lightPart, darkPart = ''] = css.split('@media (prefers-color-scheme: dark)');
  const light = parseCssVars(lightPart);
  const dark = parseCssVars(darkPart.split('.sf-card')[0]);
  for (const [name, vars] of [['light', light], ['dark', dark]]) {
    for (const fg of ['--sf-text', '--sf-muted', '--sf-accent', '--sf-danger']) {
      assert.ok(vars['--sf-card'] && vars[fg], `${name} missing ${fg}`);
      const cr = contrastRatio(vars['--sf-card'], vars[fg]);
      assert.ok(cr >= 4.5, `${name} ${fg} (${vars[fg]}) on ${vars['--sf-card']} contrast ${cr.toFixed(2)} < 4.5`);
    }
  }

  // Card never has tabindex and never accepts focusable/interactive elements.
  assert.equal(host.getAttribute('tabindex'), null);
  assert.equal(shadow.querySelectorAll((el) => el.getAttribute('tabindex') !== null).length, 0);
  assert.equal(shadow.querySelectorAll((el) => ['BUTTON', 'A', 'INPUT', 'SELECT'].includes(el.tagName)).length, 0);
  const nameEl = shadow.querySelectorAll((el) => el.className === 'sf-name')[0];
  assert.ok(nameEl.textContent.length <= 40);
});

test('r3: screen reader announces once per outcome change and stays silent on progress ticks', () => {
  const ui = makeContentHarness();
  ui.emit({ type: 'feedbackNotice', correlation: 'c-sr-t1', batchId: 'b-sr', rev: 1, outcome: 'accepted', title: 'Added to Sluice', detail: 'Downloading · 10%', name: 'film.mp4', ttlMs: 3000 });
  const live = ui.shadow().querySelectorAll((el) => el.getAttribute('aria-live') === 'polite')[0];
  let announcements = 0;
  let currentText = live._textContent;
  Object.defineProperty(live, 'textContent', {
    get: () => currentText,
    set: (v) => {
      announcements += 1;
      currentText = v == null ? '' : String(v);
    },
  });

  // Progress ticks on the same outcome/title/count must NOT trigger extra announcements.
  ui.emit({ type: 'feedbackNotice', correlation: 'c-sr-t2', batchId: 'b-sr', rev: 2, outcome: 'accepted', title: 'Added to Sluice', detail: 'Downloading · 45%', name: 'film.mp4', ttlMs: 3000 });
  ui.emit({ type: 'feedbackNotice', correlation: 'c-sr-t3', batchId: 'b-sr', rev: 3, outcome: 'accepted', title: 'Added to Sluice', detail: 'Downloading · 90%', name: 'film.mp4', ttlMs: 3000 });
  assert.equal(announcements, 0, 'progress ticks must not announce');

  // Outcome change announces exactly once.
  ui.emit({ type: 'feedbackNotice', correlation: 'c-sr-t4', batchId: 'b-sr', rev: 4, outcome: 'awaiting', title: 'Waiting for confirmation', detail: 'Open Sluice in the toolbar to confirm or cancel', name: 'film.mp4', ttlMs: 3000 });
  assert.equal(announcements, 1);
  assert.ok(currentText.includes('Waiting for confirmation'));
});

test('r3: silent awaiting queues global awaiting badge without page card', async () => {
  const h = makeRouterHarness();
  await h.router.setMode('silent');
  h.router.registerOrigin({ correlation: 'c-sil-aw', tabId: 6, documentId: 'd6', url: 'https://site.test/' });
  const res = await h.router.emitReceipt({ correlation: 'c-sil-aw', outcome: 'awaiting', ref: 't-sil-aw' });
  assert.equal(res.shown, false);
  assert.equal(res.channel, 'badge');
  assert.equal(h.sent.length, 0);
  assert.equal(h.router.awaitingCount(), 1);
  const awBadges = h.badges.filter((b) => b.kind === 'awaiting');
  assert.equal(awBadges.length, 1);
  assert.equal(awBadges[0].tabId, -1);
  assert.equal(awBadges[0].text, '1');
});

// --- 0.3.8 Dynamic Island choreography, hover-hold & click-to-dismiss --------

test('0.3.8: hover-to-pause holds card under pointer/mouse and resumes after 1200ms or remaining TTL', () => {
  for (const [enterEv, leaveEv] of [['pointerenter', 'pointerleave'], ['mouseenter', 'mouseleave']]) {
    const ui = makeContentHarness();
    ui.emit({
      type: 'feedbackNotice',
      correlation: `c-hover-${enterEv}`,
      rev: 1,
      outcome: 'accepted',
      title: 'Added to Sluice',
      name: 'clip.mp4',
      ttlMs: 3000,
    });
    const host = ui.host();
    const card = ui.card();
    assert.ok(host && card);

    // Advance 2500ms (500ms remaining < 1200ms), then hover for 8 seconds.
    ui.advance(2500);
    card.dispatch(enterEv);
    // Double-dispatching both pointerenter + mouseenter is idempotent.
    card.dispatch(enterEv === 'pointerenter' ? 'mouseenter' : 'pointerenter');
    assert.equal(ui.activeTimers(), 0, 'hide timer paused while hovered');

    ui.advance(8000);
    assert.equal(host.hidden, false, 'card never vanishes while hovered');
    assert.equal(card.getAttribute('data-leaving'), null);

    // Leaving schedules 1200ms calm linger + 140ms exit transition.
    card.dispatch(leaveEv);
    card.dispatch(leaveEv === 'pointerleave' ? 'mouseleave' : 'pointerleave');
    ui.advance(1199);
    assert.equal(host.hidden, false);
    assert.equal(card.getAttribute('data-leaving'), null);

    ui.advance(2); // t = 1201ms after leave -> entering 140ms exit choreography
    assert.equal(host.hidden, false);
    assert.equal(card.getAttribute('data-leaving'), '1');

    ui.advance(145);
    assert.equal(host.hidden, true);
    assert.equal(card.getAttribute('data-leaving'), null);
    assert.equal(ui.activeTimers(), 0);
  }

  // When remaining TTL is longer than 1200ms, leave preserves remaining TTL.
  const uiLong = makeContentHarness();
  uiLong.emit({
    type: 'feedbackNotice',
    correlation: 'c-hover-long',
    rev: 1,
    outcome: 'accepted',
    title: 'Added to Sluice',
    ttlMs: 6000,
  });
  uiLong.advance(1000); // 5000ms remaining
  uiLong.card().dispatch('pointerenter');
  uiLong.advance(400);
  uiLong.card().dispatch('pointerleave');
  uiLong.advance(4900);
  assert.equal(uiLong.host().hidden, false, 'longer remaining TTL (5000ms) preserved on leave');
  assert.equal(uiLong.card().getAttribute('data-leaving'), null);
  uiLong.advance(110); // passes 5000ms -> data-leaving
  assert.equal(uiLong.card().getAttribute('data-leaving'), '1');
  uiLong.advance(150);
  assert.equal(uiLong.host().hidden, true);
});

test('0.3.8: smooth 140ms data-leaving exit is cancelled cleanly when a new notice arrives mid-exit', () => {
  const ui = makeContentHarness();
  ui.emit({
    type: 'feedbackNotice',
    correlation: 'c-exit-1',
    batchId: 'b-exit',
    rev: 1,
    outcome: 'accepted',
    title: 'Added to Sluice',
    name: 'part1.zip',
    ttlMs: 2000,
  });
  const host = ui.host();
  const card = ui.card();
  const css = ui.shadow().children.find((c) => c.tagName === 'STYLE').textContent;
  assert.match(css, /border-radius:\s*14px/);
  assert.match(css, /\.sf-card\[data-leaving="1"\][\s\S]*translateY\(-4px\)\s*scale\(0\.97\)/);

  // Reach 2050ms: hideTimer fired at 2000ms, now 50ms into the 140ms exit transition.
  ui.advance(2050);
  assert.equal(host.hidden, false);
  assert.equal(card.getAttribute('data-leaving'), '1');
  assert.equal(ui.activeTimers(), 1);

  // New notice arrives mid-exit: cancels pending exit timer and clears data-leaving!
  ui.emit({
    type: 'feedbackNotice',
    correlation: 'c-exit-2',
    batchId: 'b-exit',
    rev: 2,
    outcome: 'accepted',
    title: 'Added 2 downloads',
    name: 'part2.zip',
    ttlMs: 3000,
  });
  assert.equal(host.hidden, false);
  assert.equal(card.getAttribute('data-leaving'), null);
  assert.ok(ui.shadow().textContent.includes('Added 2 downloads'));

  // Advancing past the old 140ms exit window must NOT hide the refreshed card.
  ui.advance(300);
  assert.equal(host.hidden, false);
  assert.equal(card.getAttribute('data-leaving'), null);

  // Full new TTL + 140ms hides cleanly.
  ui.advance(2900);
  assert.equal(host.hidden, true);
  assert.equal(ui.activeTimers(), 0);
});

test('0.3.8: clicking passive feedback card dismisses it cleanly without focus calls', () => {
  const ui = makeContentHarness();
  ui.emit({
    type: 'feedbackNotice',
    correlation: 'c-click-dismiss',
    rev: 1,
    outcome: 'accepted',
    title: 'Added to Sluice',
    name: 'archive.tar.zst',
    ttlMs: 8000,
  });
  const host = ui.host();
  const card = ui.card();
  card.dispatch('pointerenter');
  const { stopped } = card.dispatch('click');
  assert.equal(stopped, true);
  assert.equal(card.getAttribute('data-leaving'), '1');
  // Trailing pointerleave after click must not re-arm a 1200ms timer.
  card.dispatch('pointerleave');
  ui.advance(145);
  assert.equal(host.hidden, true);
  assert.equal(card.getAttribute('data-leaving'), null);
  assert.equal(ui.activeTimers(), 0);
  assert.deepEqual(ui.doc._focusCalls, []);
});

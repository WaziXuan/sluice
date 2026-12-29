// Apple Design Kit + Sluice 0.3.8 HIG UI tests:
// 1. Popup sliding tab pill thumb, initial-paint no-jump arming, ResizeObserver updates & smooth progress CSS.
// 2. Content capsule (.pill) data-sent 1.2s checkmark confirmation & anchored spring panel transformOrigin.
// 3. Locale & palette invariants (no blue/purple accents, zero exclamation marks).
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { runInNewContext } from 'node:vm';

const read = (p) => fs.readFileSync(new URL('../' + p, import.meta.url), 'utf8');
const en = JSON.parse(read('_locales/en/messages.json'));
const zh = JSON.parse(read('_locales/zh_CN/messages.json'));
const popupCss = read('popup/popup.css');
const contentJs = read('content/content.js');
const mediaJs = read('content/media.js');

function camelToDash(key) {
  return 'data-' + key.replace(/[A-Z]/g, (m) => '-' + m.toLowerCase());
}

function makeMockElement(tag, id = '') {
  const attrs = new Map();
  const listeners = new Map();
  const styleProps = new Map();
  const style = new Proxy({}, {
    get(_t, prop) {
      if (prop === 'setProperty') return (k, v) => { styleProps.set(k, String(v)); };
      if (prop === 'getPropertyValue') return (k) => styleProps.get(k) || '';
      return styleProps.get(prop) ?? '';
    },
    set(_t, prop, value) {
      styleProps.set(prop, String(value));
      return true;
    },
  });
  const dataset = new Proxy({}, {
    get(_t, prop) {
      if (typeof prop !== 'string') return undefined;
      return attrs.get(camelToDash(prop));
    },
    set(_t, prop, value) {
      attrs.set(camelToDash(String(prop)), String(value));
      return true;
    },
    deleteProperty(_t, prop) {
      attrs.delete(camelToDash(String(prop)));
      return true;
    },
  });
  let text = '';
  let focusCalls = 0;
  const node = {
    tag: String(tag).toLowerCase(),
    tagName: String(tag).toUpperCase(),
    id,
    className: '',
    hidden: false,
    disabled: false,
    checked: false,
    value: '',
    tabIndex: 0,
    offsetLeft: 0,
    offsetWidth: 0,
    clientWidth: 360,
    isConnected: true,
    children: [],
    options: [],
    parentNode: null,
    style,
    dataset,
    get textContent() {
      if (!this.children.length) return text;
      return text + this.children.map((c) => c.textContent).join('');
    },
    set textContent(v) {
      text = String(v ?? '');
      this.children = [];
    },
    get focusCalls() { return focusCalls; },
    focus() { focusCalls += 1; },
    matches() { return false; },
    setAttribute(name, value) { attrs.set(name, String(value)); },
    getAttribute(name) { return attrs.has(name) ? attrs.get(name) : null; },
    removeAttribute(name) { attrs.delete(name); },
    appendChild(child) {
      child.parentNode = this;
      this.children.push(child);
      return child;
    },
    append(...items) {
      for (const item of items) this.appendChild(item);
    },
    querySelector(sel) {
      const m = /option\[value="([a-z_]+)"\]/.exec(sel);
      if (m) return this.options.find((o) => o.value === m[1]) || null;
      return null;
    },
    querySelectorAll() { return []; },
    addEventListener(type, fn) {
      if (!listeners.has(type)) listeners.set(type, []);
      listeners.get(type).push(fn);
    },
    removeEventListener(type, fn) {
      const list = listeners.get(type);
      if (!list) return;
      const idx = list.indexOf(fn);
      if (idx >= 0) list.splice(idx, 1);
    },
    dispatch(type, extra = {}) {
      let defaulted = false;
      const ev = {
        type,
        target: this,
        preventDefault() { defaulted = true; },
        ...extra,
      };
      for (const fn of [...(listeners.get(type) || [])]) fn(ev);
      return { ev, defaulted };
    },
  };
  return node;
}

test('0.3.8 popup CSS: sliding tab indicator, smooth task progress fill, tactile scale and reduced motion', () => {
  assert.match(popupCss, /\.tabs::before\s*\{[\s\S]*width:\s*var\(--tab-w,\s*0px\)/);
  assert.match(popupCss, /\.tabs::before\s*\{[\s\S]*transform:\s*translateX\(var\(--tab-x,\s*2px\)\)/);
  assert.match(
    popupCss,
    /\.tabs\[data-tab-ready="true"\]::before\s*\{\s*transition:\s*transform 180ms cubic-bezier\(0\.22,\s*1,\s*0\.36,\s*1\),\s*width 180ms cubic-bezier\(0\.22,\s*1,\s*0\.36,\s*1\);/,
  );
  assert.match(popupCss, /\.task-progress-fill\s*\{[^}]*transition:\s*width 180ms ease/);
  assert.match(popupCss, /\.tab:active\s*\{\s*transform:\s*scale\(0\.97\)/);
  assert.match(popupCss, /\.action:active,\s*\.task-btn:active\s*\{[^}]*transform:\s*scale\(0\.97\)/);
  assert.match(popupCss, /@media\s*\(prefers-reduced-motion:\s*reduce\)/);
  assert.doesNotMatch(popupCss, /\b(?:blue|purple|violet|indigo)\b/i);
});

test('0.3.8 popup JS: sliding tab thumb avoids first-paint jump, slides on click/keyboard, and updates on resize', async () => {
  const nodes = new Map();
  const getEl = (id) => {
    if (!nodes.has(id)) nodes.set(id, makeMockElement('div', id));
    return nodes.get(id);
  };
  // Pre-seed key elements matching popup.html layout metrics
  const tabs = getEl('tabs');
  tabs.hidden = true;
  const tabPage = getEl('tabPage');
  tabPage.offsetLeft = 2;
  tabPage.offsetWidth = 112;
  const tabTasks = getEl('tabTasks');
  tabTasks.offsetLeft = 116;
  tabTasks.offsetWidth = 112;
  const tabOptions = getEl('tabOptions');
  tabOptions.offsetLeft = 230;
  tabOptions.offsetWidth = 104;

  const feedbackMode = getEl('feedbackMode');
  feedbackMode.options = ['standard', 'quiet', 'silent'].map((v) => ({ value: v, textContent: '' }));
  const siteRule = getEl('siteRule');
  siteRule.options = ['follow', 'direct', 'ask', 'browser'].map((v) => ({ value: v, textContent: '', disabled: false }));

  const rafQueue = [];
  const resizeCallbacks = [];
  const prevGlobals = {
    document: globalThis.document,
    window: globalThis.window,
    chrome: globalThis.chrome,
    ResizeObserver: globalThis.ResizeObserver,
    requestAnimationFrame: globalThis.requestAnimationFrame,
    cancelAnimationFrame: globalThis.cancelAnimationFrame,
    sluiceMedia: globalThis.sluiceMedia,
  };

  const body = makeMockElement('body');
  const docEl = makeMockElement('html');
  globalThis.document = {
    title: '',
    body,
    documentElement: docEl,
    getElementById: getEl,
    createElement: (tag) => makeMockElement(tag),
    querySelectorAll: () => [],
  };
  globalThis.window = {
    addEventListener() {},
    close() {},
  };
  globalThis.requestAnimationFrame = (fn) => {
    rafQueue.push(fn);
    return rafQueue.length;
  };
  globalThis.cancelAnimationFrame = (id) => {
    if (rafQueue[id - 1]) rafQueue[id - 1] = null;
  };
  globalThis.ResizeObserver = class {
    constructor(cb) { resizeCallbacks.push(cb); }
    observe() {}
    disconnect() {}
  };
  const mediaCtx = { document: globalThis.document };
  runInNewContext(mediaJs, mediaCtx);
  globalThis.sluiceMedia = mediaCtx.sluiceMedia;
  globalThis.chrome = {
    i18n: {
      getUILanguage: () => 'en',
      getMessage: (k) => en[k]?.message || '',
    },
    tabs: { query: async () => [{ id: 1 }] },
    storage: {
      local: { get: async () => ({ floating: false }), set: async () => {} },
      onChanged: { addListener() {} },
    },
    runtime: {
      id: 'self',
      getManifest: () => ({ version: '0.3.7' }),
      onMessage: { addListener() {} },
      connect: () => ({
        onMessage: { addListener() {} },
        onDisconnect: { addListener() {} },
        disconnect() {},
      }),
      sendMessage: async (m) => {
        if (m.type === 'popupState') return { entries: [{ id: 'e1', kind: 'video', name: 'Demo' }], hidden: false };
        if (m.type === 'taskList') return { ok: true, stamp: 1, tasks: [], connected: true, actionsSupported: true };
        if (m.type === 'connectionStatus') return { status: 'ready', mode: 'ask', checkedAt: 1000 };
        if (m.type === 'recoveryStatus') return { supported: true, session: null };
        if (m.type === 'getFeedbackMode') return { mode: 'quiet' };
        return { ok: true };
      },
    },
  };

  try {
    await import('../popup/popup.js');
    await new Promise((r) => setTimeout(r, 20));

    // Before first animation frame completes: measured position is applied WITHOUT data-tab-ready transition!
    assert.equal(tabs.hidden, false);
    assert.equal(tabs.getAttribute('data-tab-measured'), 'true');
    assert.equal(tabs.getAttribute('data-tab-ready'), null, 'must not transition on initial paint');
    assert.equal(tabs.style.getPropertyValue('--tab-x'), '2px');
    assert.equal(tabs.style.getPropertyValue('--tab-w'), '112px');
    assert.equal(tabs.style.getPropertyValue('--tab-index'), '0');

    // Flush first rAF: transitions are now armed for user interactions.
    for (const fn of rafQueue.splice(0)) if (fn) fn();
    assert.equal(tabs.getAttribute('data-tab-ready'), 'true');

    // Click Tasks tab: thumb coordinates update smoothly with data-tab-ready remaining true.
    tabTasks.dispatch('click');
    assert.equal(tabs.getAttribute('data-tab-ready'), 'true');
    assert.equal(tabs.style.getPropertyValue('--tab-x'), '116px');
    assert.equal(tabs.style.getPropertyValue('--tab-w'), '112px');
    assert.equal(tabs.style.getPropertyValue('--tab-index'), '1');
    assert.equal(tabTasks.getAttribute('aria-selected'), 'true');
    assert.equal(tabPage.getAttribute('aria-selected'), 'false');

    // ArrowRight keyboard navigation moves to Options tab and focuses it.
    tabs.dispatch('keydown', { key: 'ArrowRight' });
    assert.equal(tabs.style.getPropertyValue('--tab-x'), '230px');
    assert.equal(tabs.style.getPropertyValue('--tab-w'), '104px');
    assert.equal(tabs.style.getPropertyValue('--tab-index'), '2');
    assert.equal(tabOptions.focusCalls, 1);

    // Badge count change widening Options tab triggers ResizeObserver re-sync.
    tabOptions.offsetLeft = 224;
    tabOptions.offsetWidth = 110;
    for (const cb of resizeCallbacks) cb();
    assert.equal(tabs.style.getPropertyValue('--tab-x'), '224px');
    assert.equal(tabs.style.getPropertyValue('--tab-w'), '110px');
  } finally {
    for (const [k, v] of Object.entries(prevGlobals)) {
      if (v === undefined) delete globalThis[k];
      else globalThis[k] = v;
    }
  }
});

test('0.3.8 content UI: capsule pill data-sent 1.2s confirmation & dynamic 4-quadrant panel transformOrigin', async () => {
  let now = 5000;
  let nextTimer = 1;
  const timers = new Map();
  const advance = (ms) => {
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
  };

  let shadow = null;
  let frame = null;
  let downloadOk = true;
  const root = makeMockElement('html');
  root.clientWidth = 1100;
  const win = makeMockElement('window');
  win.innerHeight = 700;

  let videoRect = { left: 120, top: 80, right: 920, bottom: 520 };
  const video = {
    ...makeMockElement('video'),
    isConnected: true,
    paused: false,
    ended: false,
    offsetWidth: 800,
    offsetHeight: 440,
    currentSrc: 'https://cdn.test/clip.mp4',
    matches: (s) => s === 'video' || s === 'video, audio',
    checkVisibility: () => true,
    querySelectorAll: () => [],
    getBoundingClientRect: () => ({ ...videoRect }),
  };

  function makeContentEl(tag) {
    const n = makeMockElement(tag);
    if (tag === 'div') {
      n.attachShadow = () => {
        shadow = makeMockElement('shadow');
        return shadow;
      };
    }
    if (tag === 'button') n.offsetWidth = 104;
    return n;
  }

  const doc = {
    ...makeMockElement('document'),
    documentElement: root,
    readyState: 'complete',
    querySelector: () => video,
    querySelectorAll: () => [video],
    createElement: makeContentEl,
  };

  const groupItem = {
    id: 'g1',
    groupId: 'g1',
    entryId: 'g1',
    docGen: '1',
    name: 'Ocean Documentary',
    kind: 'video',
    typeKey: 'typeVideo',
    choices: [],
    protected: false,
  };

  const env = {
    window: win,
    document: doc,
    URL,
    Date: { now: () => now },
    setTimeout: (fn, ms) => {
      const id = nextTimer++;
      timers.set(id, { fn, at: now + ms });
      return id;
    },
    clearTimeout: (id) => { timers.delete(id); },
    requestAnimationFrame: (fn) => { frame = fn; return 1; },
    ResizeObserver: class { observe() {} unobserve() {} },
    MutationObserver: class { observe() {} },
    chrome: {
      i18n: { getMessage: (k) => en[k]?.message || k },
      storage: {
        local: { get: async () => ({ floating: true }) },
        onChanged: { addListener() {} },
      },
      runtime: {
        id: 'self',
        onMessage: { addListener() {} },
        sendMessage: async (m) => {
          if (m.type === 'getState') {
            return {
              allowed: true,
              docGen: '1',
              entries: [groupItem],
              groups: { docGen: '1', current: [groupItem], others: [] },
            };
          }
          if (m.type === 'downloadEntry') {
            return downloadOk ? { ok: true, outcome: 'accepted' } : { ok: false, message: 'Failed' };
          }
          return { ok: true, docGen: '1' };
        },
      },
    },
  };

  runInNewContext(mediaJs, env);
  runInNewContext(contentJs, env);
  await new Promise((r) => setImmediate(r));

  const styleCss = shadow.children[0].textContent;
  assert.match(styleCss, /\.pill\s*\{[\s\S]*border-radius:\s*999px/);
  assert.match(styleCss, /\.pill:active\s*\{[^}]*transform:\s*scale\(0\.97\)/);
  assert.match(styleCss, /\.pill\[data-sent="true"\]\s+\.dot\s*\{\s*color:\s*var\(--success\)/);
  assert.match(styleCss, /\.panel\s*\{[\s\S]*140ms cubic-bezier\(0\.22,\s*1,\s*0\.36,\s*1\)/);
  assert.match(styleCss, /@starting-style\s*\{\s*\.panel\s*\{[\s\S]*scale\(0\.97\)\s*translateY\(/);

  const [pill, panel] = shadow.children[1].children;

  // Quadrant 1: top-left of player -> panel unfolds below & right from top-left anchor.
  assert.equal(panel.style.transformOrigin, 'top left');
  assert.equal(panel.getAttribute('data-above'), 'false');

  // Quadrant 2: player near right edge -> pill on right side of shifted panel -> top right.
  videoRect = { left: 930, top: 80, right: 1090, bottom: 520 };
  video.offsetWidth = 160;
  win.dispatch('scroll');
  frame();
  assert.equal(panel.style.transformOrigin, 'top right');
  assert.equal(panel.getAttribute('data-above'), 'false');

  // Quadrant 3: player near bottom-right -> panel opens above & shifted left -> bottom right.
  videoRect = { left: 930, top: 510, right: 1090, bottom: 700 };
  win.dispatch('scroll');
  frame();
  assert.equal(panel.style.transformOrigin, 'bottom right');
  assert.equal(panel.getAttribute('data-above'), 'true');

  // Quadrant 4: player near bottom-left -> panel opens above & aligned left -> bottom left.
  videoRect = { left: 80, top: 510, right: 500, bottom: 700 };
  video.offsetWidth = 420;
  win.dispatch('scroll');
  frame();
  assert.equal(panel.style.transformOrigin, 'bottom left');
  assert.equal(panel.getAttribute('data-above'), 'true');

  // Open panel and trigger download: failed download must NOT set data-sent="true".
  pill.dispatch('click');
  assert.equal(panel.hidden, false);
  const findDownloadBtn = (node) => {
    if (node.getAttribute?.('data-part') === 'get') return node;
    for (const c of node.children || []) {
      const found = findDownloadBtn(c);
      if (found) return found;
    }
    return null;
  };

  downloadOk = false;
  findDownloadBtn(panel).dispatch('click');
  await new Promise((r) => setImmediate(r));
  assert.equal(pill.getAttribute('data-sent'), null);

  // Successful download sets data-sent="true" for 1200ms, and repeat success resets the 1200ms timer.
  downloadOk = true;
  findDownloadBtn(panel).dispatch('click');
  await new Promise((r) => setImmediate(r));
  assert.equal(pill.getAttribute('data-sent'), 'true');

  advance(900);
  assert.equal(pill.getAttribute('data-sent'), 'true');

  // Repeat click at 900ms resets the 1200ms confirmation timer cleanly.
  findDownloadBtn(panel).dispatch('click');
  await new Promise((r) => setImmediate(r));
  assert.equal(pill.getAttribute('data-sent'), 'true');

  advance(900); // 1800ms since first click, only 900ms since second click -> still active!
  assert.equal(pill.getAttribute('data-sent'), 'true');

  advance(310); // 1210ms since second click -> cleared!
  assert.equal(pill.getAttribute('data-sent'), null);
});

test('0.3.8 locale copywriting: zero exclamation marks across all en and zh_CN messages', () => {
  for (const [key, entry] of Object.entries(en)) {
    assert.equal(/[!！]/.test(entry.message), false, `exclamation mark in en.${key}: ${entry.message}`);
  }
  for (const [key, entry] of Object.entries(zh)) {
    assert.equal(/[!！]/.test(entry.message), false, `exclamation mark in zh_CN.${key}: ${entry.message}`);
  }
});

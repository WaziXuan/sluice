// Popup UI invariants: leading tab icons preserved across i18n fills,
// semantic one-shot hover animations with reduced-motion disabled,
// 360px fixed width invariant, and floating defaulting to ON unless explicitly false.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { runInNewContext } from 'node:vm';

const read = (p) => fs.readFileSync(new URL('../' + p, import.meta.url), 'utf8');
const popupHtml = read('popup/popup.html');
const popupCss = read('popup/popup.css');
const mediaJs = read('content/media.js');
const en = JSON.parse(read('_locales/en/messages.json'));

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
      return attrs.get('data-' + prop.replace(/[A-Z]/g, (m) => '-' + m.toLowerCase()));
    },
    set(_t, prop, value) {
      attrs.set('data-' + String(prop).replace(/[A-Z]/g, (m) => '-' + m.toLowerCase()), String(value));
      return true;
    },
    deleteProperty(_t, prop) {
      attrs.delete('data-' + String(prop).replace(/[A-Z]/g, (m) => '-' + m.toLowerCase()));
      return true;
    },
  });
  let text = '';
  return {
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
    focus() {},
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
    async dispatch(type, extra = {}) {
      const ev = { type, target: this, preventDefault() {}, ...extra };
      for (const fn of [...(listeners.get(type) || [])]) await fn(ev);
    },
  };
}

async function runPopup(caseName, initialStorage) {
  const nodes = new Map();
  const getEl = (id) => {
    if (!nodes.has(id)) nodes.set(id, makeMockElement('div', id));
    return nodes.get(id);
  };
  const svgOf = (id) => {
    const svg = makeMockElement('svg', '');
    svg.className = 'tab-ico';
    svg.setAttribute('aria-hidden', 'true');
    const label = getEl(id + 'Label');
    const tab = getEl(id);
    tab.offsetWidth = 100;
    tab.appendChild(svg);
    tab.appendChild(label);
    return { tab, svg, label };
  };
  const tabPage = svgOf('tabPage');
  const tabTasks = svgOf('tabTasks');
  const tabOptions = svgOf('tabOptions');

  const feedbackMode = getEl('feedbackMode');
  feedbackMode.options = ['standard', 'quiet', 'silent'].map((v) => ({ value: v, textContent: '' }));
  const siteRule = getEl('siteRule');
  siteRule.options = ['follow', 'direct', 'ask', 'browser'].map((v) => ({ value: v, textContent: '', disabled: false }));

  const stored = { ...initialStorage };
  const setCalls = [];

  const prevGlobals = {
    document: globalThis.document,
    window: globalThis.window,
    chrome: globalThis.chrome,
    ResizeObserver: globalThis.ResizeObserver,
    requestAnimationFrame: globalThis.requestAnimationFrame,
    cancelAnimationFrame: globalThis.cancelAnimationFrame,
    sluiceMedia: globalThis.sluiceMedia,
  };

  globalThis.document = {
    title: '',
    body: makeMockElement('body'),
    documentElement: makeMockElement('html'),
    getElementById: getEl,
    createElement: (tag) => makeMockElement(tag),
    querySelectorAll: () => [],
  };
  globalThis.window = { addEventListener() {}, close() {} };
  globalThis.requestAnimationFrame = () => 1;
  globalThis.cancelAnimationFrame = () => {};
  globalThis.ResizeObserver = class { observe() {} disconnect() {} };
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
      local: {
        get: async () => ({ ...stored }),
        set: async (patch) => {
          setCalls.push(patch);
          Object.assign(stored, patch);
        },
      },
      onChanged: { addListener() {} },
    },
    runtime: {
      id: 'self',
      getManifest: () => ({ version: '0.3.8' }),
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
        if (m.type === 'getFeedbackMode') return { mode: 'standard' };
        return { ok: true };
      },
    },
  };

  const restore = () => {
    for (const [k, v] of Object.entries(prevGlobals)) {
      if (v === undefined) delete globalThis[k];
      else globalThis[k] = v;
    }
  };
  try {
    await import(`../popup/popup.js?popup-ui=${caseName}`);
    await new Promise((r) => setTimeout(r, 20));
    return { getEl, tabPage, tabTasks, tabOptions, stored, setCalls, restore };
  } catch (err) {
    restore();
    throw err;
  }
}

test('popup.html: all three tabs keep a leading .tab-ico SVG before their label span', () => {
  for (const [tabId, labelId] of [
    ['tabPage', 'tabPageLabel'],
    ['tabTasks', 'tabTasksLabel'],
    ['tabOptions', 'tabOptionsLabel'],
  ]) {
    const tabRe = new RegExp(
      `<button[^>]*id="${tabId}"[^>]*>\\s*`
      + '<svg class="tab-ico" viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1\\.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">[\\s\\S]*?<\\/svg>\\s*'
      + `<span id="${labelId}"><\\/span>`,
    );
    assert.match(popupHtml, tabRe, `${tabId} should contain leading .tab-ico SVG before #${labelId}`);
  }
});

test('popup.css: 360px width invariant, .tab-ico one-shot hover keyframes, and reduced motion', () => {
  assert.match(popupCss, /html,\s*body\s*\{[\s\S]*width:\s*360px;[\s\S]*min-width:\s*360px;/);
  assert.doesNotMatch(popupCss, /100vw/i);
  assert.match(popupCss, /\.tab-ico\s*\{[^}]*flex:\s*none;[^}]*transform-origin:\s*center;/);

  for (const [selector, name, durRe, kfSnippet] of [
    ['#tabPage:hover .tab-ico', 'tab-ico-bob', /200ms/, /translateY\(1\.8px\)/],
    ['#tabTasks:hover .tab-ico', 'tab-ico-pop', /200ms/, /scale\(1\.15\)\s*translateY\(-1px\)/],
    ['#tabOptions:hover .tab-ico', 'tab-ico-turn', /220ms/, /rotate\(28deg\)/],
  ]) {
    const escSel = selector.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    const rule = popupCss.match(new RegExp(`${escSel}\\s*\\{([^}]*)\\}`));
    assert.ok(rule, `missing hover rule for ${selector}`);
    assert.match(rule[1], new RegExp(`animation:\\s*${name}\\s+${durRe.source}\\s+cubic-bezier\\([^)]+\\)\\s+1\\b`));
    const kf = popupCss.match(new RegExp(`@keyframes\\s+${name}\\s*\\{([\\s\\S]*?)\\n\\}`));
    assert.ok(kf, `missing @keyframes ${name}`);
    assert.match(kf[1], kfSnippet);
  }

  assert.match(
    popupCss,
    /@media\s*\(prefers-reduced-motion:\s*reduce\)\s*\{\s*\*,\s*\*::before,\s*\*::after\s*\{[\s\S]*animation:\s*none\s*!important;/,
  );
});

test('popup.js: defaults floating to ON when unset and preserves all tab icons after i18n fill', async () => {
  const { getEl, tabPage, tabTasks, tabOptions, restore } = await runPopup('unset', {});
  try {
    assert.equal(getEl('floating').checked, true);
    assert.equal(getEl('toggleButton').hidden, false);

    for (const [{ tab, svg, label }, expected] of [
      [tabPage, en.taskTabPage.message],
      [tabTasks, en.taskTabTasks.message],
      [tabOptions, en.tabOptions.message],
    ]) {
      assert.equal(tab.children[0], svg, `${tab.id} must retain its leading .tab-ico SVG`);
      assert.equal(tab.children[1], label, `${tab.id} must retain its label span`);
      assert.equal(label.textContent, expected);
    }
  } finally {
    restore();
  }
});

test('popup.js: respects explicit floating=false and persists user toggle changes', async () => {
  const off = await runPopup('explicit-false', { floating: false });
  try {
    assert.equal(off.getEl('floating').checked, false);
    assert.equal(off.getEl('toggleButton').hidden, true);

    off.getEl('floating').checked = true;
    await off.getEl('floating').dispatch('change');
    assert.equal(off.stored.floating, true);
    assert.equal(off.getEl('toggleButton').hidden, false);

    off.getEl('floating').checked = false;
    await off.getEl('floating').dispatch('change');
    assert.equal(off.stored.floating, false);
    assert.equal(off.getEl('toggleButton').hidden, true);
    assert.deepEqual(off.setCalls, [{ floating: true }, { floating: false }]);
  } finally {
    off.restore();
  }
});

// Popup site-rules section tests (task 07): host, effective mode and reason
// are shown; the rule select, pause/resume and delete send the right messages;
// the floating-button footer stays independent; locale keys and CSS rules hold.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';

import { fillSiteLabels, formatRemaining, initSiteSection, siteViewText } from '../popup/sites.js';

const read = (p) => fs.readFileSync(new URL('../' + p, import.meta.url), 'utf8');
const en = JSON.parse(read('_locales/en/messages.json'));
const zh = JSON.parse(read('_locales/zh_CN/messages.json'));
const msgEn = (k, fb = '') => en[k]?.message || fb || k;

function el(id) {
  const node = {
    id, hidden: false, disabled: false, value: 'follow', _text: '', attrs: {}, listeners: {}, options: new Map(),
    get textContent() { return this._text; },
    set textContent(v) { this._text = String(v ?? ''); },
    setAttribute(name, value) { this.attrs[name] = value; this[name] = value; },
    getAttribute(name) { return this.attrs[name] ?? null; },
    addEventListener(event, fn) { this.listeners[event] = fn; },
    click() { if (this.listeners.click) this.listeners.click(); },
    change(value) { this.value = value; if (this.listeners.change) this.listeners.change(); },
    querySelector(sel) {
      const m = /option\[value="([a-z]+)"\]/.exec(sel);
      if (!m) return null;
      if (!this.options.has(m[1])) this.options.set(m[1], { textContent: '', disabled: false });
      return this.options.get(m[1]);
    },
  };
  return node;
}

function harness(initialSite) {
  const ids = ['siteSection', 'siteHost', 'siteMode', 'siteReason', 'siteRule', 'sitePause', 'siteResume',
    'siteDelete', 'sitePauseInfo', 'sitePauseHint', 'siteHeading', 'siteRuleLabel'];
  const nodes = Object.fromEntries(ids.map((id) => [id, el(id)]));
  nodes.siteSection.hidden = true;
  const sent = [];
  let tabId = 5;
  let site = initialSite;
  let now = 1_000_000;
  const section = initSiteSection({
    getEl: (id) => nodes[id],
    msg: msgEn,
    sendMessage: async (m) => {
      sent.push(m);
      if (m.type === 'popupState') return site?.needsConsent ? site : { site };
      return { ok: true, site };
    },
    getTabId: () => tabId,
    getNow: () => now,
  });
  return { nodes, sent, section, setTab: (v) => { tabId = v; }, setSite: (v) => { site = v; }, setNow: (v) => { now = v; } };
}

const activePauseSite = {
  host: 'site-a.test',
  rule: 'follow',
  effectiveMode: 'browser',
  ruleSource: 'temporary-pause',
  bypassReason: 'pause',
  paused: true,
  pauseRemainingMs: 14 * 60 * 1000 + 5000,
  canDelete: false,
  overrideSupported: false,
  globalMode: 'ask',
};

test('07 popup clears old rule data and ignores site data without consent', async () => {
  const { nodes, section, setSite } = harness({ ...activePauseSite, rule: 'browser', canDelete: true });
  await section.refresh();
  assert.equal(nodes.siteRule.value, 'browser');
  setSite({ needsConsent: true, site: activePauseSite });
  await section.refresh();
  assert.equal(nodes.siteSection.hidden, true);
  assert.equal(nodes.siteRule.value, 'follow');
  for (const id of ['siteHost', 'siteMode', 'siteReason', 'sitePauseInfo']) {
    assert.equal(nodes[id].textContent, '');
  }
});

test('07 popup uses locale-named native controls and flat theme tokens in both modes', () => {
  const html = read('popup/popup.html').match(/<section\b[^>]*id="siteSection"[\s\S]*?<\/section>/)[0];
  const controls = [...html.matchAll(/<(button|select)\b[^>]*id="([^"]+)"[^>]*>/g)]
    .map(([, tag, id]) => [tag, id]);
  assert.deepEqual(controls, [
    ['select', 'siteRule'], ['button', 'sitePause'], ['button', 'siteResume'], ['button', 'siteDelete'],
  ]);
  assert.doesNotMatch(html, /<(?:input|textarea|a)\b|\b(?:tabindex|role|onclick)\s*=/i);
  assert.match(html, /<label\b[^>]*id="siteRuleLabel"[^>]*for="siteRule"/);
  const { nodes } = harness(null);
  for (const locale of [en, zh]) {
    fillSiteLabels({ getEl: (id) => nodes[id], msg: (k) => locale[k]?.message });
    for (const [, id] of controls) {
      const key = id === 'siteRule' ? 'siteRuleLabel' : id;
      assert.ok(locale[key]?.message.trim());
      assert.equal(nodes[key].textContent, locale[key].message);
    }
  }
  const css = read('popup/popup.css').replace(/\/\*[\s\S]*?\*\//g, '');
  const siteCss = css.slice(css.indexOf('.site {'));
  assert.ok(siteCss.startsWith('.site {'));
  assert.doesNotMatch(siteCss, /gradient\s*\(|blur\s*\(|box-shadow\s*:|#[a-f0-9]{3,8}\b|(?:rgb|hsl|oklch|color)\s*\(|\b(?:blue|purple|violet|indigo)\b/i);
  assert.deepEqual([...css.matchAll(/--accent:\s*(#[a-f0-9]+);/gi)].map(([, color]) => color.toLowerCase()),
    ['#0f6256', '#63c7ad']);
  assert.match(css, /@media\s*\(prefers-color-scheme:\s*dark\)/);
  assert.match(css, /@media\s*\(prefers-reduced-motion:\s*reduce\)/);
});

test('07 privacy policy explains local site rule storage', () => {
  assert.match(read('PRIVACY.md'), /Host names of sites with a rule are stored locally and never sent anywhere\./);
});

test('07 popup: shows the current host, effective mode and reason in plain text', async () => {
  const h = harness({
    host: 'site-a.test', rule: 'browser', effectiveMode: 'browser', ruleSource: 'site',
    bypassReason: 'site-browser', paused: false, pauseRemainingMs: 0, canDelete: true,
    overrideSupported: false, globalMode: 'ask',
  });
  await h.section.refresh();
  assert.equal(h.nodes.siteSection.hidden, false);
  assert.equal(h.nodes.siteHost.textContent, 'site-a.test');
  assert.equal(h.nodes.siteMode.textContent, `${en.siteModeBrowser.message} · ${en.siteSourceSite.message}`);
  assert.equal(h.nodes.siteReason.textContent, en.siteReasonSiteBrowser.message);
  assert.equal(h.nodes.siteReason.hidden, false);
  assert.equal(h.nodes.siteRule.value, 'browser');
  assert.equal(h.nodes.sitePause.hidden, false);
  assert.equal(h.nodes.siteResume.hidden, true);
  assert.equal(h.nodes.siteDelete.hidden, false);
  // Unsupported ask/direct are shown as not available and cannot be picked,
  // while a stored rule is still displayed.
  assert.equal(h.nodes.siteRule.options.get('direct').disabled, true);
  assert.equal(h.nodes.siteRule.options.get('ask').disabled, true);
  assert.equal(h.nodes.siteRule.options.get('browser').disabled, false);
  assert.equal(h.nodes.siteRule.options.get('follow').disabled, false);
  assert.ok(h.nodes.siteRule.options.get('direct').textContent.includes(en.siteOverridePending.message));
  // Stored direct rule without support: select shows direct, disabled option stays.
  h.setSite({ host: 'site-a.test', rule: 'direct', effectiveMode: 'ask', ruleSource: 'global', bypassReason: 'override-unsupported', paused: false, pauseRemainingMs: 0, canDelete: true, overrideSupported: false });
  await h.section.refresh();
  assert.equal(h.nodes.siteRule.value, 'direct');
  assert.equal(h.nodes.siteRule.options.get('direct').disabled, true);
  // Global mode with no rule: no reason line, no delete button.
  h.setSite({ host: 'site-b.test', rule: 'follow', effectiveMode: 'ask', ruleSource: 'global', bypassReason: null, paused: false, pauseRemainingMs: 0, canDelete: false, overrideSupported: true });
  await h.section.refresh();
  assert.equal(h.nodes.siteHost.textContent, 'site-b.test');
  assert.equal(h.nodes.siteMode.textContent, `${en.siteModeAsk.message} · ${en.siteSourceGlobal.message}`);
  assert.equal(h.nodes.siteReason.hidden, true);
  assert.equal(h.nodes.siteDelete.hidden, true);
  // No host (chrome:// page): the whole section stays hidden.
  h.setSite({ host: '', rule: 'follow', effectiveMode: 'ask', ruleSource: 'global', bypassReason: null, paused: false, pauseRemainingMs: 0, canDelete: false });
  await h.section.refresh();
  assert.equal(h.nodes.siteSection.hidden, true);
});

test('07 popup: choosing a mode sends siteSetRule; pause, resume and delete send their messages', async () => {
  const h = harness({
    host: 'site-a.test', rule: 'follow', effectiveMode: 'ask', ruleSource: 'global',
    bypassReason: null, paused: false, pauseRemainingMs: 0, canDelete: false, overrideSupported: true,
  });
  await h.section.refresh();
  assert.equal(h.nodes.siteRule.options.get('direct').disabled, false);
  assert.equal(h.nodes.siteRule.options.get('ask').disabled, false);
  h.nodes.siteRule.change('browser');
  await new Promise((r) => setTimeout(r, 0));
  assert.deepEqual(h.sent.at(-1), { type: 'siteSetRule', tabId: 5, mode: 'browser' });
  // An unknown mode is never sent.
  const before = h.sent.length;
  h.nodes.siteRule.change('raw');
  await new Promise((r) => setTimeout(r, 0));
  assert.equal(h.sent.length, before);
  h.nodes.sitePause.click();
  await new Promise((r) => setTimeout(r, 0));
  assert.deepEqual(h.sent.at(-1), { type: 'sitePause', tabId: 5 });
  h.nodes.siteResume.click();
  await new Promise((r) => setTimeout(r, 0));
  assert.deepEqual(h.sent.at(-1), { type: 'siteResume', tabId: 5 });
  h.nodes.siteDelete.click();
  await new Promise((r) => setTimeout(r, 0));
  assert.deepEqual(h.sent.at(-1), { type: 'siteDeleteRule', tabId: 5 });
  // No active tab: nothing is sent.
  const idless = harness(null);
  idless.setTab(-1);
  await idless.section.refresh();
  assert.equal(idless.sent.length, 0);
});

test('07 popup: active pause shows remaining time, a Resume button, and no Pause button', async () => {
  const h = harness(activePauseSite);
  await h.section.refresh();
  assert.equal(h.nodes.sitePause.hidden, true);
  assert.equal(h.nodes.siteResume.hidden, false);
  assert.equal(h.nodes.sitePauseInfo.hidden, false);
  assert.equal(h.nodes.sitePauseInfo.textContent, '14:05 left');
  assert.equal(h.nodes.siteMode.textContent, `${en.siteModeBrowser.message} · ${en.siteSourcePause.message}`);
  assert.equal(h.nodes.siteReason.textContent, en.siteReasonPause.message);
  // The local countdown uses one bounded timeout and recomputes from the deadline.
  h.setNow(1_000_000 + 30_000);
  await new Promise((r) => setTimeout(r, 1100));
  assert.equal(h.nodes.sitePauseInfo.textContent, '13:35 left');
  h.section.stop();
  // formatRemaining never shows negative or NaN.
  assert.equal(formatRemaining(0, msgEn), '');
  assert.equal(formatRemaining(-5, msgEn), '');
  assert.equal(formatRemaining(NaN, msgEn), '');
  assert.equal(formatRemaining(59_600, msgEn), '1:00 left');
  assert.equal(formatRemaining(500, msgEn), '0:01 left');
  // siteViewText tolerates junk.
  const junk = siteViewText({ effectiveMode: 'future', ruleSource: 'weird', bypassReason: 'unknown' }, msgEn);
  assert.equal(junk.modeText, `${en.siteModeAsk.message} · ${en.siteSourceGlobal.message}`);
  assert.equal(junk.reasonText, '');
});

test('07 popup: labels and all site* locale keys exist in both languages, no exclamation, no jargon', () => {
  const h = harness(null);
  globalThis.document = { querySelectorAll: () => [] };
  try {
    fillSiteLabels({ getEl: (id) => h.nodes[id], msg: msgEn });
  } finally {
    delete globalThis.document;
  }
  assert.equal(h.nodes.siteHeading.textContent, en.siteHeading.message);
  assert.equal(h.nodes.sitePause.textContent, en.sitePause.message);
  for (const key of Object.keys(en).filter((k) => k.startsWith('site'))) {
    assert.ok(key in zh, `zh lacks ${key}`);
    assert.ok(en[key].message.trim().length > 0, key);
    assert.ok(zh[key].message.trim().length > 0, key);
    assert.equal(/[!！]/.test(en[key].message + zh[key].message), false, key);
  }
  for (const key of Object.keys(zh).filter((k) => k.startsWith('site'))) {
    assert.ok(key in en, `en lacks ${key}`);
  }
  // The pause text makes clear it is temporary and global; resume is immediate.
  assert.ok(/15/.test(en.sitePause.message) && /15/.test(zh.sitePause.message));
  assert.ok(/temporary|every site/i.test(en.sitePauseHint.message));
  assert.ok(/临时|所有网站/.test(zh.sitePauseHint.message));
  assert.ok(/now|立即/i.test(en.siteResume.message + zh.siteResume.message));
});

test('07 popup: site CSS is flat, keyboard focusable, wraps long hosts and respects reduced motion', () => {
  const css = read('popup/popup.css');
  const html = read('popup/popup.html');
  assert.equal(/linear-gradient|radial-gradient|backdrop-filter|box-shadow:\s*0 0/i.test(css), false);
  assert.ok(css.includes('.site-select:focus-visible'));
  assert.ok(css.includes('.site-actions .link:focus-visible') || css.includes('.link:focus-visible'));
  assert.ok(/\.site-host\s*\{[^}]*overflow-wrap:\s*anywhere/.test(css));
  assert.ok(css.includes('[hidden] { display: none !important; }'));
  assert.ok(css.includes('@media (prefers-reduced-motion: reduce)') || read('popup/popup.css').includes('prefers-reduced-motion'));
  // The section sits outside the footer: hiding the floating button control
  // cannot hide or disable the site rules.
  const footAt = html.indexOf('id="foot"');
  const siteAt = html.indexOf('id="siteSection"');
  assert.ok(footAt > 0 && siteAt > 0 && siteAt < footAt, 'site section is its own block');
  assert.ok(html.includes('id="floating"'), 'floating button toggle still present');
  assert.ok(html.includes('data-msg="siteRuleFollow"'));
  // No blue/purple accent introduced for the site block.
  const siteCss = css.slice(css.indexOf('/* Site rules (task 07)'));
  assert.equal(/#[0-9a-f]*(?:[0-9a-f]{2})?(?:0000ff|4b00|6f42c1|7c3aed)/i.test(siteCss), false);
  assert.equal(/\b(blue|purple|violet)\b/i.test(siteCss), false);
});

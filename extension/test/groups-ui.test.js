// Round 3 tests for task 01: plain wording (no jargon), locale parity,
// 360px popup & narrow layout CSS, keyboard Escape focus return, ARIA roles,
// collapsible other-videos section, and prefers-reduced-motion.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { runInNewContext } from 'node:vm';

const read = (p) => fs.readFileSync(new URL('../' + p, import.meta.url), 'utf8');
const en = JSON.parse(read('_locales/en/messages.json'));
const zh = JSON.parse(read('_locales/zh_CN/messages.json'));
const popupCss = read('popup/popup.css');
const contentJs = read('content/content.js');

function el(tag) {
  let text = '';
  let focusCount = 0;
  return {
    tag, isConnected: true, children: [], listeners: {}, style: {}, attrs: {},
    get textContent() { return text; },
    set textContent(v) { text = String(v ?? ''); if (text === '') this.children = []; },
    get focusCount() { return focusCount; },
    focus() { focusCount += 1; },
    appendChild(child) { this.children.push(child); },
    setAttribute(name, value) { this.attrs[name] = value; this[name] = value; },
    getAttribute(name) { return this.attrs[name] ?? null; },
    addEventListener(event, fn) { this.listeners[event] = fn; },
    removeEventListener(event, fn) { if (this.listeners[event] === fn) delete this.listeners[event]; },
  };
}

test('R3-wording: en and zh_CN have exact key parity, non-empty text, required phrasing, and no jargon', () => {
  const enKeys = Object.keys(en).sort();
  const zhKeys = Object.keys(zh).sort();
  assert.deepEqual(enKeys, zhKeys);
  for (const key of enKeys) {
    assert.ok(typeof en[key].message === 'string' && en[key].message.trim().length > 0, `empty en:${key}`);
    assert.ok(typeof zh[key].message === 'string' && zh[key].message.trim().length > 0, `empty zh:${key}`);
  }
  assert.equal(zh.groupUnconfirmed.message.includes('可能不是正在看的视频'), true);
  assert.equal(zh.protected.message, '受保护，不能下载');
  assert.equal(zh.groupAudioOnly.message, '仅音频');
  assert.equal(en.groupAudioOnly.message, 'Audio only');
  assert.ok(en.groupCurrent.message.length > 0);
  assert.ok(en.groupOthers.message.length > 0);
  assert.ok(en.groupAutoOnlyExternalAudio.message.length > 0);

  const checkedPrefixes = ['type', 'protected', 'quality', 'group'];
  const jargon = /\b(hls|master|variant|drm)\b/i;
  for (const key of enKeys) {
    if (!checkedPrefixes.some((p) => key.startsWith(p))) continue;
    assert.equal(jargon.test(en[key].message), false, `jargon in en.${key}: ${en[key].message}`);
    assert.equal(jargon.test(zh[key].message), false, `jargon in zh_CN.${key}: ${zh[key].message}`);
  }
});

test('R3-aria: media.js renders current first, collapses others in <details>, sets roles and labels', () => {
  const env = { document: { createElement: el } };
  runInNewContext(read('content/media.js'), env);
  const { renderGroupedList } = env.sluiceMedia;
  const msg = (k, fb = '') => zh[k]?.message || fb || k;

  const cur = {
    groupId: 'g-cur', entryId: 'g-cur', docGen: '1', name: 'Main Video', kind: 'hls',
    typeKey: 'typeHls', choices: [{ id: 'c1', label: '720p' }], confidence: 'high',
    protected: false, autoOnlyReason: null, mergedCount: 2,
  };
  const aud = {
    groupId: 'g-aud', entryId: 'g-aud', docGen: '1', name: 'Podcast Track', kind: 'audio',
    typeKey: 'typeAudio', choices: [], confidence: 'low', protected: false, autoOnlyReason: null,
  };
  const prot = {
    groupId: 'g-prot', entryId: 'g-prot', docGen: '1', name: 'Locked Stream', kind: 'video',
    typeKey: 'typeVideo', choices: [], confidence: 'low', protected: true, autoOnlyReason: null,
  };

  const container = el('div');
  renderGroupedList(container, { docGen: '1', current: [cur], others: [aud, prot] }, { msg });
  assert.equal(container.getAttribute('role'), 'group');
  assert.equal(container.children[0].textContent, zh.groupCurrent.message);
  assert.equal(container.children[1].getAttribute('role'), 'group');
  assert.equal(container.children[1].getAttribute('data-group-id'), 'g-cur');
  const select = container.children[1].children[0].children[1].children.find((n) => n.tag === 'select');
  assert.equal(select?.tag, 'select');
  assert.ok(select.getAttribute('aria-label').includes('Main Video'));

  const details = container.children[2];
  assert.equal(details.tag, 'details');
  assert.equal(details.children[0].tag, 'summary');
  assert.equal(details.children[0].textContent, '其他视频（2）');
  assert.equal(details.children[1].children[0].children[1].children[0].textContent, '仅音频');
  const protBtn = details.children[2].children[1];
  assert.equal(protBtn.disabled, true);

  // Sound: a second button, and a choice only when the page has one to add.
  const picked = [];
  const withSound = el('div');
  const mates = [{ id: 'a1', label: 'a.m4a · 3 MB' }];
  renderGroupedList(withSound, { docGen: '1', current: [{ ...cur, kind: 'video', soundOnly: true, sounds: mates }], others: [] },
    { msg, onDownload: (group, choice, action, sound) => picked.push(sound) });
  const [meta, actions] = withSound.children[1].children;
  const sound = meta.children[1].children.find((n) => n.getAttribute?.('aria-label')?.startsWith(zh.soundLabel.message));
  assert.deepEqual(sound.children.map((o) => o.textContent), ['不另加声音', '+ a.m4a · 3 MB']);
  assert.deepEqual(actions.children.map((b) => b.textContent), ['下载', '仅音频']);
  sound.value = 'a1';
  for (const button of actions.children) button.listeners.click();
  assert.deepEqual(picked, ['a1', 'only']);

  // Unconfirmed fallback renders directly (not collapsed) with plain uncertainty label.
  const fallback = el('div');
  renderGroupedList(fallback, { docGen: '1', current: [], others: [aud] }, { msg });
  assert.equal(fallback.children[0].textContent, '可能不是正在看的视频（1）');
  assert.equal(fallback.children[1].getAttribute('data-group-id'), 'g-aud');

  // Rich metadata tags, dropdown option estimated sizes, safe mini thumbnail, and hover highlight.
  const hovered = [];
  const sampleThumb = 'data:image/webp;base64,UklGRiIAAABXRUJQVlA4IBYAAAAwAQCdASoBAAEAAUAmJaQAA3AA/vuUAAA=';
  const richCur = {
    groupId: 'g-rich', entryId: 'g-rich', docGen: '1', playerId: 'p-1',
    name: '青桃 — 又发现了一个有趣的的GIF，我要保存', kind: 'hls', typeKey: 'typeHls',
    thumb: sampleThumb,
    durationLabel: '0:06', resolutionLabel: '720×900', sizeLabel: '~1.2 MB',
    nativeChoices: [
      { id: 'nc-720', label: '720×900', resolutionLabel: '720×900', sizeLabel: '~1.2 MB' },
      { id: 'nc-480', label: '480×600', resolutionLabel: '480×600', sizeLabel: '~620 KB' },
    ],
    choices: [], confidence: 'high', protected: false, autoOnlyReason: 'externalAudio',
  };
  const unsafeThumbOther = {
    groupId: 'g-other', entryId: 'g-other', docGen: '1', playerId: 'p-2',
    name: 'Live Stream', kind: 'hls', typeKey: 'typeHls',
    thumb: 'https://evil.example/leak.jpg', live: true,
    choices: [], confidence: 'low', protected: false, autoOnlyReason: null,
  };
  const richBox = el('div');
  renderGroupedList(richBox, { docGen: '1', current: [richCur], others: [unsafeThumbOther] }, {
    msg,
    onHover: (g) => hovered.push(g ? g.playerId : null),
  });
  const richRow = richBox.children[1];
  assert.equal(richRow.children[0].tag, 'img');
  assert.equal(richRow.children[0].className, 'thumb');
  assert.equal(richRow.children[0].src, sampleThumb);
  const richTags = richRow.children[1].children[1];
  const tagTexts = richTags.children.filter((n) => n.tag === 'span').map((n) => n.textContent);
  assert.deepEqual(tagTexts, ['流媒体视频', '0:06', '720×900', '~1.2 MB']);
  const richSelect = richTags.children.find((n) => n.tag === 'select');
  assert.deepEqual(
    richSelect.children.map((o) => o.textContent),
    ['自动', '720×900 · ~1.2 MB', '480×600 · ~620 KB'],
  );
  richSelect.value = 'nc-480';
  richSelect.listeners.change();
  assert.deepEqual(
    richTags.children.filter((n) => n.tag === 'span').map((n) => n.textContent),
    ['流媒体视频', '0:06', '480×600', '~620 KB'],
  );
  richRow.listeners.pointerenter();
  richRow.listeners.pointerleave();
  assert.deepEqual(hovered, ['p-1', null]);

  // Unsafe http(s) thumb is rejected by UI defense-in-depth, and live stream renders 直播 badge.
  const otherRow = richBox.children[2].children[1];
  assert.equal(otherRow.children[0].className, 'meta');
  assert.deepEqual(
    otherRow.children[0].children[1].children.filter((n) => n.tag === 'span').map((n) => n.textContent),
    ['流媒体视频', '直播'],
  );
});

test('R3-keyboard: Escape closes in-page chooser, restores focus to player button, sets region role', async () => {
  const root = el('html');
  root.clientWidth = 320;
  const win = { ...el('window'), innerHeight: 600 };
  let shadow;
  const video = {
    ...el('video'), isConnected: true, paused: false, currentSrc: 'https://cdn.test/a.mp4',
    matches: (s) => s === 'video' || s === 'video, audio',
    checkVisibility: () => true,
    querySelectorAll: () => [],
    getBoundingClientRect: () => ({ left: 10, top: 20, right: 310, bottom: 200 }),
  };
  const doc = {
    ...el('document'), documentElement: root, readyState: 'complete', title: 'Narrow',
    querySelectorAll: () => [video],
    createElement(tag) {
      const n = el(tag);
      n.attachShadow = () => { shadow = el('shadow'); return shadow; };
      return n;
    },
  };
  const env = {
    window: win, document: doc, URL,
    requestAnimationFrame(fn) { fn(); return 1; },
    ResizeObserver: class { observe() {} unobserve() {} },
    MutationObserver: class { observe() {} },
    chrome: {
      i18n: { getMessage: (k) => en[k]?.message || k },
      storage: { local: { get: async () => ({ floating: true }) }, onChanged: { addListener() {} } },
      runtime: {
        id: 'self',
        sendMessage: async (m) => m.type === 'getState'
          ? { allowed: true, docGen: '1', entries: [{ id: 'e1', kind: 'video', name: 'Long '.repeat(30) }], groups: { docGen: '1', current: [], others: [{ id: 'e1', groupId: 'e1', entryId: 'e1', docGen: '1', name: 'Long '.repeat(30), kind: 'video', typeKey: 'typeVideo', choices: [], protected: false }] } }
          : { ok: true },
      },
    },
  };
  runInNewContext(read('content/media.js'), env);
  runInNewContext(contentJs, env);
  await new Promise((r) => setImmediate(r));
  const [pill, panel] = shadow.children[1].children;
  assert.equal(panel.getAttribute('role'), 'region');
  assert.ok(panel.getAttribute('aria-label').length > 0);
  pill.listeners.click();
  assert.equal(panel.hidden, false);
  doc.listeners.keydown({ key: 'Escape' });
  assert.equal(panel.hidden, true);
  assert.equal(pill.focusCount, 1);
});

test('R3-css: 360px popup, title wrap/clamp, focus rings, reduced motion, no gradients/glass', () => {
  assert.match(popupCss, /width:\s*360px/);
  assert.match(popupCss, /min-width:\s*360px/);
  assert.equal(/max-width:\s*100vw/i.test(popupCss), false, 'max-width: 100vw traps Chrome ExtensionPopup at initial ~100px width');
  for (const [label, css] of [['popup.css', popupCss], ['content.js', contentJs]]) {
    assert.match(css, /overflow-wrap:\s*anywhere/, `${label}: missing wrap`);
    assert.match(css, /-webkit-line-clamp:\s*2/, `${label}: missing clamp`);
    assert.match(css, /:focus-visible/, `${label}: missing focus ring`);
    assert.match(css, /prefers-reduced-motion:\s*reduce/, `${label}: missing reduced motion`);
    assert.equal(/linear-gradient|radial-gradient|backdrop-filter/i.test(css), false, `${label}: forbidden effect`);
  }
  assert.match(contentJs, /\.pill\[data-idle="true"\]:not\(:hover\):not\(:focus-visible\)\s*\{\s*opacity:\s*0\.72;\s*\}/);
  assert.match(contentJs, /opacity\s+140ms\s+ease/);
  assert.match(contentJs, /@keyframes\s+sluice-pill-bob/);
  assert.match(contentJs, /\.pill:hover:not\(\[data-sent="true"\]\)\s*\.dot\s*\{\s*animation:\s*sluice-pill-bob\s+210ms\s+cubic-bezier\(0\.22,\s*1,\s*0\.36,\s*1\)\s+1;\s*\}/);
});

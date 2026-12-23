// Tests for 01: player-scoped grouping, evidence matching, variant/audio preservation,
// query-parameter safety, generation/player invalidation, and privacy boundaries.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { runInNewContext } from 'node:vm';

import {
  buildGroups,
  canMergeSameVersion,
  canSubmitSelection,
  dedupeEntries,
  matchPlayerToEntry,
  safeTitle,
} from '../lib/groups.js';
import { inspectMasterPlaylist } from '../lib/m3u8.js';

const fixture = JSON.parse(
  fs.readFileSync(new URL('./fixtures/multi-player.json', import.meta.url), 'utf8'),
);

function loadScript(file, context) {
  runInNewContext(fs.readFileSync(new URL('../' + file, import.meta.url), 'utf8'), context);
}

function el(tag) {
  let text = '';
  return {
    tag, isConnected: true, children: [], listeners: {}, style: {}, attrs: {},
    get textContent() { return text; },
    set textContent(v) { text = String(v ?? ''); if (text === '') this.children = []; },
    appendChild(child) { this.children.push(child); },
    setAttribute(name, value) { this.attrs[name] = value; this[name] = value; },
    getAttribute(name) { return this.attrs[name] ?? null; },
    addEventListener(event, fn) { this.listeners[event] = fn; },
    removeEventListener(event, fn) { if (this.listeners[event] === fn) delete this.listeners[event]; },
  };
}

test('01A: chooseAnchor prefers recently interacted smaller player, pins open menu, drops removed player', () => {
  const doc = { createElement: el };
  const env = { document: doc };
  loadScript('content/media.js', env);
  const { chooseAnchor } = env.sluiceMedia;
  const candidates = [
    { playerId: 'p-large', pos: { area: 640 * 360, x: 20, y: 20 } },
    { playerId: 'p-small', pos: { area: 320 * 180, x: 700, y: 20 } },
  ];
  // Without interaction, largest visible area wins.
  assert.equal(chooseAnchor(candidates, { panelOpen: false }).playerId, 'p-large');
  // After explicit interaction with smaller player, smaller player wins.
  assert.equal(
    chooseAnchor(candidates, { panelOpen: false, lastInteractedPlayerId: 'p-small' }).playerId,
    'p-small',
  );
  // While menu is open, anchor remains locked even if another player was interacted with.
  assert.equal(
    chooseAnchor(candidates, { panelOpen: true, lockedPlayerId: 'p-small', lastInteractedPlayerId: 'p-large' }).playerId,
    'p-small',
  );
  // If the locked player was removed, do not silently jump to another player.
  assert.equal(
    chooseAnchor([candidates[0]], { panelOpen: true, lockedPlayerId: 'p-small' }),
    null,
  );
});

test('01A: content script clicks smaller player, keeps it first across pause/scroll, and invalidates on removal', async () => {
  const root = el('html');
  root.clientWidth = 1200;
  const win = { ...el('window'), innerHeight: 800 };
  let shadow;
  let frame;
  const sent = [];
  const makeVideo = (left, width, src, title) => ({
    ...el('video'), isConnected: true, paused: false, left, width,
    currentSrc: src, title,
    matches: (sel) => sel === 'video' || sel === 'video, audio',
    checkVisibility: () => true,
    querySelectorAll: () => [],
    getBoundingClientRect() {
      return { left: this.left, top: 80, right: this.left + this.width, bottom: 440 };
    },
  });
  const large = makeVideo(40, 640, 'https://cdn.test/large.mp4', 'Large Video');
  const small = makeVideo(720, 320, 'https://cdn.test/small.mp4', 'Small Video');
  const doc = {
    ...el('document'), documentElement: root, readyState: 'complete', title: 'Two Videos',
    querySelectorAll: () => [large, small],
    createElement(tag) {
      const node = el(tag);
      node.attachShadow = () => { shadow = el('shadow'); return shadow; };
      return node;
    },
  };
  const env = {
    window: win, document: doc, URL,
    requestAnimationFrame(fn) { frame = fn; return 1; },
    ResizeObserver: class { observe() {} unobserve() {} },
    MutationObserver: class { observe() {} },
    chrome: {
      i18n: { getMessage: (k) => k },
      storage: { local: { get: async () => ({ floating: true }) }, onChanged: { addListener() {} } },
      runtime: {
        id: 'self',
        sendMessage: async (m) => {
          sent.push(m);
          if (m.type === 'getState') {
            const activePlayerId = m.playerId || null;
            const groups = buildGroups({
              entries: [
                { id: 'e-large', url: large.currentSrc, kind: 'video', name: 'large.mp4', ts: 100 },
                { id: 'e-small', url: small.currentSrc, kind: 'video', name: 'small.mp4', ts: 110 },
              ],
              players: [
                { playerId: 'p1', frameId: 0, title: large.title, srcHint: large.currentSrc, playing: true, playTs: 100 },
                { playerId: 'p2', frameId: 0, title: small.title, srcHint: small.currentSrc, playing: true, playTs: 110 },
              ],
              activePlayerId,
              docGen: 'gen-1',
              pageTitle: doc.title,
            });
            return { allowed: true, docGen: 'gen-1', entries: groups.groups, groups };
          }
          if (m.type === 'downloadEntry') {
            return { ok: true };
          }
          return { ok: true };
        },
      },
    },
  };
  loadScript('content/media.js', env);
  loadScript('content/content.js', env);
  await new Promise((r) => setImmediate(r));
  const host = root.children[0];
  const [button, panel] = shadow.children[1].children;
  // Initially anchored to the larger video.
  assert.equal(host.style.left, '50px');
  // User interacts with the smaller video.
  doc.listeners.pointerdown({ target: small, isTrusted: true, composedPath: () => [small] });
  // Anchor moves to the smaller video.
  assert.equal(host.style.left, '730px');
  // Open menu on smaller video.
  button.listeners.click();
  assert.equal(panel.hidden, false);
  // Pause and scroll.
  small.paused = true;
  doc.listeners.pause({ target: small });
  large.left = 80;
  win.listeners.scroll();
  if (frame) frame();
  assert.equal(host.style.left, '730px');
  assert.equal(panel.hidden, false);
  // Removing the smaller video must close/invalidate it so old selection cannot submit.
  small.isConnected = false;
  win.listeners.scroll();
  if (frame) frame();
  assert.equal(panel.hidden, true);
  assert.equal(sent.filter((m) => m.type === 'downloadEntry').length, 0);
});

test('01A: canSubmitSelection rejects stale generation, removed player, protected, and auto-only choices', () => {
  const group = {
    groupId: 'g1',
    entryId: 'e1',
    docGen: 'gen-2',
    playerId: 'p-1',
    protected: false,
    autoOnlyReason: null,
    choices: [{ id: 'c-720', label: '720p' }],
  };
  const active = new Set(['p-1']);
  assert.equal(
    canSubmitSelection({ selection: { docGen: 'gen-2', playerId: 'p-1', choice: 'c-720' }, currentDocGen: 'gen-2', activePlayerIds: active, group }).ok,
    true,
  );
  assert.equal(
    canSubmitSelection({ selection: { docGen: 'gen-1', playerId: 'p-1', choice: 'c-720' }, currentDocGen: 'gen-2', activePlayerIds: active, group }).ok,
    false,
  );
  assert.equal(
    canSubmitSelection({ selection: { docGen: 'gen-2', playerId: 'p-removed', choice: 'c-720' }, currentDocGen: 'gen-2', activePlayerIds: active, group }).ok,
    false,
  );
  assert.equal(
    canSubmitSelection({ selection: { docGen: 'gen-2', playerId: 'p-1', choice: 'c-unknown' }, currentDocGen: 'gen-2', activePlayerIds: active, group }).ok,
    false,
  );
  assert.equal(
    canSubmitSelection({ selection: { docGen: 'gen-2', playerId: 'p-1', choice: '' }, currentDocGen: 'gen-2', activePlayerIds: active, group: { ...group, protected: true } }).ok,
    false,
  );
  assert.equal(
    canSubmitSelection({ selection: { docGen: 'gen-2', playerId: 'p-1', choice: 'c-720' }, currentDocGen: 'gen-2', activePlayerIds: active, group: { ...group, autoOnlyReason: 'externalAudio', choices: [] } }).ok,
    false,
  );
});

test('01B: master playlist with 4 variants, duplicate requests, and external audio produces one auto-only group', () => {
  const base = 'https://cdn-a.example/videos/doc-ep1/master.m3u8';
  const masterText = [
    '#EXTM3U',
    '#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="aud-en",NAME="English",LANGUAGE="en",URI="audio-en/index.m3u8"',
    '#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="aud-zh",NAME="Chinese",LANGUAGE="zh",URI="audio-zh/index.m3u8"',
    '#EXT-X-STREAM-INF:BANDWIDTH=5000000,RESOLUTION=1920x1080,FRAME-RATE=30,CODECS="avc1.640028,mp4a.40.2",AUDIO="aud-en"',
    '1080p/index.m3u8',
    '#EXT-X-STREAM-INF:BANDWIDTH=2800000,RESOLUTION=1280x720,FRAME-RATE=30,CODECS="avc1.4d401f,mp4a.40.2",AUDIO="aud-en"',
    '720p/index.m3u8',
    '#EXT-X-STREAM-INF:BANDWIDTH=1200000,RESOLUTION=854x480,FRAME-RATE=30,CODECS="avc1.4d401f,mp4a.40.2",AUDIO="aud-en"',
    '480p/index.m3u8',
    '#EXT-X-STREAM-INF:BANDWIDTH=700000,RESOLUTION=640x360,FRAME-RATE=30,CODECS="avc1.4d401e,mp4a.40.2",AUDIO="aud-en"',
    '360p/index.m3u8',
  ].join('\n');
  const info = inspectMasterPlaylist(masterText, base);
  assert.equal(info.hasExternalAudio, true);
  assert.equal(info.autoOnlyReason, 'externalAudio');
  assert.deepEqual(info.choices, []);
  assert.equal(info.childUrls.includes('https://cdn-a.example/videos/doc-ep1/720p/index.m3u8'), true);
  assert.equal(info.childUrls.includes('https://cdn-a.example/videos/doc-ep1/audio-zh/index.m3u8'), true);

  // Grouping the multi-player fixture collapses child 720p and audio-zh into e-master.
  const grouped = buildGroups({
    entries: fixture.entries,
    players: fixture.players,
    activePlayerId: 'p-main',
    docGen: fixture.docGen,
    pageTitle: fixture.pageTitle,
  });
  assert.equal(grouped.current.length, 1);
  assert.equal(grouped.current[0].groupId, 'e-master');
  assert.equal(grouped.current[0].confidence, 'high');
  assert.equal(grouped.current[0].evidence, 'exact-src');
  assert.equal(grouped.current[0].mergedCount, 3);
  assert.equal(grouped.others.some((g) => g.groupId === 'e-child-720'), false);
  assert.equal(grouped.others.some((g) => g.groupId === 'e-audio-zh'), false);
  // No raw URL or query string may ever leak in the public group shape.
  const serialized = JSON.stringify(grouped);
  assert.equal(serialized.includes('https://'), false);
  assert.equal(serialized.includes('aaa111'), false);
  assert.equal(serialized.includes('exp='), false);
  assert.equal(serialized.includes('url'), false);
  // Ads and previews must NOT inherit the main video title.
  const ad = grouped.others.find((g) => g.groupId === 'e-ad');
  assert.equal(ad.name.includes('Main Documentary'), false);
  assert.equal(ad.name, 'promo.mp4');
});

test('01B: muxed HLS variants preserve distinct audio group, bitrate, codecs, and frame rate', () => {
  const base = 'https://cdn-a.example/muxed/master.m3u8';
  const masterText = [
    '#EXTM3U',
    '#EXT-X-STREAM-INF:BANDWIDTH=5000000,RESOLUTION=1920x1080,FRAME-RATE=30,CODECS="avc1.640028,mp4a.40.2"',
    '1080p/index.m3u8',
    '#EXT-X-STREAM-INF:BANDWIDTH=2800000,RESOLUTION=1280x720,FRAME-RATE=30,CODECS="avc1.4d401f,mp4a.40.2"',
    '720p30/index.m3u8',
    '#EXT-X-STREAM-INF:BANDWIDTH=4200000,RESOLUTION=1280x720,FRAME-RATE=60,CODECS="avc1.640020,mp4a.40.2"',
    '720p60/index.m3u8',
    '#EXT-X-STREAM-INF:BANDWIDTH=1800000,RESOLUTION=1280x720,FRAME-RATE=30,CODECS="hev1.1.6.L93.B0,mp4a.40.2"',
    '720p-hevc/index.m3u8',
    '#EXT-X-STREAM-INF:BANDWIDTH=2800000,RESOLUTION=1280x720,FRAME-RATE=30,CODECS="avc1.4d401f,mp4a.40.2",AUDIO="alt"',
    '720p-alt/index.m3u8',
  ].join('\n');
  const info = inspectMasterPlaylist(masterText, base);
  assert.equal(info.hasExternalAudio, false);
  assert.equal(info.autoOnlyReason, null);
  assert.equal(info.choices.length, 5);
  // Labels must distinguish every variant cleanly.
  assert.equal(new Set(info.choices.map((c) => c.label)).size, 5);
  // 720p choices resolve strictly to 720p child URLs, never 1080p.
  const c720 = info.choices.filter((c) => c.label.startsWith('720p'));
  assert.equal(c720.length, 4);
  assert.ok(c720.every((c) => c.url.includes('720p')));
});

test('01C: same name different episodes and same path different content params never merge', () => {
  const ep1 = { id: 'e1', url: 'https://cdn.example/play.mp4?ep=1', name: 'video.mp4', kind: 'video', size: 50000000, etag: '"abc"', ts: 100 };
  const ep2 = { id: 'e2', url: 'https://cdn.example/play.mp4?ep=2', name: 'video.mp4', kind: 'video', size: 50000000, etag: '"abc"', ts: 110 };
  assert.equal(canMergeSameVersion(ep1, ep2).merge, false);
  assert.equal(dedupeEntries([ep1, ep2]).length, 2);

  const idA = { id: 'a', url: 'https://cdn.example/stream?id=101&quality=720', name: 'stream', kind: 'video', ts: 100 };
  const idB = { id: 'b', url: 'https://cdn.example/stream?id=102&quality=720', name: 'stream', kind: 'video', ts: 110 };
  assert.equal(canMergeSameVersion(idA, idB).merge, false);
  assert.equal(dedupeEntries([idA, idB]).length, 2);

  // Same path differing ONLY in rotating signature WITHOUT corroboration must NOT merge.
  const sigNoProof1 = { id: 's1', url: 'https://cdn.example/movie.mp4?exp=100&sig=aaa', kind: 'video', ts: 100 };
  const sigNoProof2 = { id: 's2', url: 'https://cdn.example/movie.mp4?exp=200&sig=bbb', kind: 'video', ts: 200 };
  assert.equal(canMergeSameVersion(sigNoProof1, sigNoProof2).merge, false);
  assert.equal(dedupeEntries([sigNoProof1, sigNoProof2]).length, 2);

  // Same path differing ONLY in rotating signature WITH matching etag merges and keeps latest URL.
  const sigOk1 = { id: 'v1', url: 'https://cdn.example/movie.mp4?exp=100&sig=aaa', kind: 'video', etag: '"v1"', protected: true, ts: 100 };
  const sigOk2 = { id: 'v2', url: 'https://cdn.example/movie.mp4?exp=200&sig=bbb', kind: 'video', etag: '"v1"', protected: false, ts: 200 };
  assert.equal(canMergeSameVersion(sigOk1, sigOk2).merge, true);
  const merged = dedupeEntries([sigOk1, sigOk2]);
  assert.equal(merged.length, 1);
  assert.equal(merged[0].url, sigOk2.url);
  // Protection is sticky across signature rotation!
  assert.equal(merged[0].protected, true);
});

test('01C/01E: timing proximity alone and cross-origin iframe fall back to unconfirmed list', () => {
  const blobPlayer = fixture.players.find((p) => p.playerId === 'p-blob');
  const dynamicEntry = fixture.entries.find((e) => e.id === 'e-dynamic');
  const match = matchPlayerToEntry(blobPlayer, dynamicEntry);
  assert.equal(match.evidence, 'timing-clue');
  assert.equal(match.confidence, 'low');
  assert.equal(match.reliable, false);

  const groupedBlob = buildGroups({
    entries: fixture.entries,
    players: fixture.players,
    activePlayerId: 'p-blob',
    docGen: fixture.docGen,
    pageTitle: fixture.pageTitle,
  });
  assert.equal(groupedBlob.confirmed, false);
  assert.equal(groupedBlob.current.length, 0);
  assert.equal(groupedBlob.others.some((g) => g.groupId === 'e-dynamic'), true);

  const iframeGrouped = buildGroups({
    entries: fixture.entries,
    players: fixture.players,
    activePlayerId: 'p-iframe',
    docGen: fixture.docGen,
    pageTitle: fixture.pageTitle,
  });
  assert.equal(iframeGrouped.confirmed, false);
  assert.equal(iframeGrouped.current.length, 0);
});

test('safeTitle strips control chars, bidi overrides, and caps length', () => {
  assert.equal(safeTitle('  Hello\u202E\u0007  World  '), 'Hello World');
  assert.equal(safeTitle('a'.repeat(200)).length, 120);
  assert.equal(safeTitle(''), '');
  assert.equal(safeTitle(null), '');
});

test('hostile review: media.js never submits stale choice after choices disappear or change', () => {
  const doc = { createElement: el };
  const env = { document: doc };
  loadScript('content/media.js', env);
  const { renderGroupedList, setDocGen } = env.sluiceMedia;
  setDocGen('gen-1');
  const submitted = [];
  const onDownload = (group, choice) => submitted.push({ id: group.groupId, choice });
  const container = el('div');

  // First render with a 720p choice; user selects it.
  const g1 = {
    groupId: 'g-hls', entryId: 'g-hls', docGen: 'gen-1', name: 'Stream', kind: 'hls',
    typeKey: 'kindHls', choices: [{ id: 'c-720', label: '720p' }], protected: false, autoOnlyReason: null,
  };
  renderGroupedList(container, { docGen: 'gen-1', current: [g1], others: [] }, { msg: (k, fb) => fb || k, onDownload });
  const row1 = container.children[1];
  const select = row1.children[0].children[1].children[1];
  select.value = 'c-720';
  select.listeners.change();

  // Second render in same generation where choices became empty (e.g. downgraded/refreshed).
  const g2 = { ...g1, choices: [] };
  renderGroupedList(container, { docGen: 'gen-1', current: [g2], others: [] }, { msg: (k, fb) => fb || k, onDownload });
  const btn = container.children[1].children[1];
  btn.listeners.click();
  assert.equal(submitted.length, 1);
  assert.equal(submitted[0].choice, '');

  // Third render where choices were replaced with a different choice id.
  const g3 = { ...g1, choices: [{ id: 'c-1080', label: '1080p' }] };
  renderGroupedList(container, { docGen: 'gen-1', current: [g3], others: [] }, { msg: (k, fb) => fb || k, onDownload });
  const select3 = container.children[1].children[0].children[1].children[1];
  assert.equal(select3.children.some((o) => o.selected), false);
});

test('hostile review: bare t query param alone is not treated as volatile signature param', () => {
  const a = { id: 'a', url: 'https://cdn.example/clip.mp4?t=10', kind: 'video', etag: '"same"', ts: 100 };
  const b = { id: 'b', url: 'https://cdn.example/clip.mp4?t=90', kind: 'video', etag: '"same"', ts: 200 };
  assert.equal(canMergeSameVersion(a, b).merge, false);
});

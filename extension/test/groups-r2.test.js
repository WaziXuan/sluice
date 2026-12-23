// Round 2 regression tests for task 01:
// 1. Missing docGen rejected after reload / on multi-player pages / when playerId supplied.
// 2. Forged cross-tab (non-ownPage popupDownload & tab A id on tab B), cross-player, and removed-player clicks rejected.
// 3. Public group/state deep-scan proves no URL, query string, token=, etag, lastModified, or headers leak.
// 4. SW restart with stale activePlayerId falls back (never silently selects another player); late HLS probe dropped.
// 5. Five rapid reloads + navigated iframe players: no accumulation, no cross-frame leakage.
// 6. Duplicate clicks on the same variant within 300 ms produce one capture; click after protected flips true is refused.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';

import { buildGroups } from '../lib/groups.js';

const fixture = JSON.parse(
  fs.readFileSync(new URL('./fixtures/multi-player.json', import.meta.url), 'utf8'),
);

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
const sent = [];
const tabsById = new Map([
  [10, { id: 10, url: 'https://site-a.test/watch', title: 'Site A', incognito: false }],
  [20, { id: 20, url: 'https://site-b.test/watch', title: 'Site B', incognito: false }],
]);

globalThis.chrome = {
  i18n: { getMessage: (k) => k },
  storage: { local: localArea, session: sessionArea },
  action: new Proxy({}, { get: () => async () => {} }),
  cookies: { getAll: async () => [] },
  contextMenus: { removeAll: (fn) => fn(), create: () => {}, onClicked: on('menu') },
  downloads: { onCreated: on('download'), cancel: async () => {}, download: async () => 1 },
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
    onInstalled: on('installed'), onStartup: on('startup'), onMessage: on('message'),
    connectNative: () => {
      let answer;
      return {
        onMessage: { addListener: (fn) => { answer = fn; } },
        onDisconnect: { addListener: () => {} },
        disconnect: () => {},
        postMessage: (m) => {
          if (m.cmd === 'capture') sent.push(m);
          setTimeout(() => answer({ seq: m.seq, reply: m.cmd === 'hello' ? 'hello' : 'ok' }), 0);
        },
      };
    },
  },
};

await import('../background.js');

const ask = (message, sender) => new Promise((done) => { listeners.message(message, sender, done); });
const popup = { id: 'self', url: 'chrome-extension://self/popup/popup.html' };
const scriptA0 = { id: 'self', url: 'https://site-a.test/watch', tab: tabsById.get(10), frameId: 0 };
const scriptA1 = { id: 'self', url: 'https://frame-1.test/embed', tab: tabsById.get(10), frameId: 1 };
const scriptA2 = { id: 'self', url: 'https://frame-2.test/embed', tab: tabsById.get(10), frameId: 2 };
const scriptB0 = { id: 'self', url: 'https://site-b.test/watch', tab: tabsById.get(20), frameId: 0 };
const settle = (ms = 40) => new Promise((r) => setTimeout(r, ms));

async function resetAll() {
  sent.length = 0;
  await ask({ type: 'setConsent', allowed: true }, popup);
  listeners.updated(10, { status: 'loading' });
  listeners.updated(20, { status: 'loading' });
  await settle();
}

function deepScanNoLeaks(obj, label) {
  const badKey = /^(url|address|etag|lastmodified|headers|responseheaders|requestheaders|cookie|authorization|childurls)$/i;
  const badVal = /https?:\/\/|\?(?:token|sig|exp|auth|signature)=|token=|authorization/i;
  const walk = (node, path) => {
    if (typeof node === 'string') {
      assert.equal(badVal.test(node), false, `${label}: leaked value at ${path}: ${node}`);
      return;
    }
    if (Array.isArray(node)) {
      node.forEach((item, i) => walk(item, `${path}[${i}]`));
      return;
    }
    if (node && typeof node === 'object') {
      for (const [k, v] of Object.entries(node)) {
        assert.equal(badKey.test(k), false, `${label}: leaked key at ${path}.${k}`);
        walk(v, `${path}.${k}`);
      }
    }
  };
  walk(obj, '$');
}

test('R2-1: missing docGen is rejected after reload and on multi-player pages', async () => {
  await resetAll();
  const url1 = 'https://cdn.test/r2-1/a.mp4?token=secret1';
  const url2 = 'https://cdn.test/r2-1/b.mp4?token=secret2';
  listeners.received({
    url: url1, tabId: 10, frameId: 0, statusCode: 200,
    responseHeaders: [
      { name: 'content-type', value: 'video/mp4' },
      { name: 'content-length', value: '5000000' },
      { name: 'etag', value: '"etag-a"' },
      { name: 'last-modified', value: 'Mon, 01 Jan 2026 00:00:00 GMT' },
    ],
  });
  await settle();
  const stAfterReload = await ask({ type: 'popupState', tabId: 10 }, popup);
  assert.equal(stAfterReload.entries.length, 1);
  assert.ok(Number(stAfterReload.docGen) > 1);
  const noGenPopup = await ask({ type: 'popupDownload', tabId: 10, id: stAfterReload.entries[0].entryId }, popup);
  assert.equal(noGenPopup.ok, false);
  assert.equal(sent.length, 0);

  await ask({ type: 'setConsent', allowed: false }, popup);
  await ask({ type: 'setConsent', allowed: true }, popup);
  sent.length = 0;
  listeners.received({
    url: url1, tabId: 10, frameId: 0, statusCode: 200,
    responseHeaders: [{ name: 'content-type', value: 'video/mp4' }, { name: 'content-length', value: '5000000' }],
  });
  listeners.received({
    url: url2, tabId: 10, frameId: 0, statusCode: 200,
    responseHeaders: [{ name: 'content-type', value: 'video/mp4' }, { name: 'content-length', value: '6000000' }],
  });
  await settle();
  await ask({
    type: 'reportPlayers',
    players: [
      { playerId: 'p1', title: 'P1', srcHint: url1, playing: true, area: 100000 },
      { playerId: 'p2', title: 'P2', srcHint: url2, playing: true, area: 80000 },
    ],
    activePlayerId: 'p1',
  }, scriptA0);
  const stMulti = await ask({ type: 'getState', playerId: 'p1' }, scriptA0);
  assert.equal(stMulti.docGen, '1');
  const noGenMulti = await ask({ type: 'downloadEntry', id: stMulti.current[0].entryId }, scriptA0);
  assert.equal(noGenMulti.ok, false);
  const playerNoGen = await ask({ type: 'downloadEntry', id: stMulti.current[0].entryId, playerId: 'p1' }, scriptA0);
  assert.equal(playerNoGen.ok, false);
  assert.equal(sent.length, 0);
});

test('R2-2: forged cross-tab, non-ownPage popupDownload, cross-player, and removed-player ids are rejected', async () => {
  await resetAll();
  const urlA1 = 'https://cdn.test/r2-2/a1.mp4';
  const urlA2 = 'https://cdn.test/r2-2/a2.mp4';
  const urlB = 'https://cdn.test/r2-2/b.mp4';
  listeners.received({
    url: urlA1, tabId: 10, frameId: 0, statusCode: 200,
    responseHeaders: [{ name: 'content-type', value: 'video/mp4' }, { name: 'content-length', value: '5000000' }],
  });
  listeners.received({
    url: urlA2, tabId: 10, frameId: 0, statusCode: 200,
    responseHeaders: [{ name: 'content-type', value: 'video/mp4' }, { name: 'content-length', value: '6000000' }],
  });
  listeners.received({
    url: urlB, tabId: 20, frameId: 0, statusCode: 200,
    responseHeaders: [{ name: 'content-type', value: 'video/mp4' }, { name: 'content-length', value: '7000000' }],
  });
  await settle();
  await ask({
    type: 'reportPlayers',
    players: [
      { playerId: 'p1', title: 'P1', srcHint: urlA1, playing: true, area: 100000 },
      { playerId: 'p2', title: 'P2', srcHint: urlA2, playing: true, area: 80000 },
    ],
    activePlayerId: 'p1',
  }, scriptA0);
  const stA = await ask({ type: 'getState', playerId: 'p1' }, scriptA0);
  const stB = await ask({ type: 'getState' }, scriptB0);
  const idA1 = stA.current[0].entryId;
  const idA2 = stA.others[0].entryId;
  const idB = stB.entries[0].entryId;

  const crossTabPopup = await ask({ type: 'popupDownload', tabId: 20, id: idA1, docGen: stB.docGen }, popup);
  assert.equal(crossTabPopup.ok, false);
  const crossTabScript = await ask({ type: 'downloadEntry', id: idA1, docGen: stB.docGen }, scriptB0);
  assert.equal(crossTabScript.ok, false);
  const forgedPopup = await ask({ type: 'popupDownload', tabId: 20, id: idB, docGen: stB.docGen }, scriptA0);
  assert.equal(forgedPopup.ok, false);
  const crossPlayer = await ask({ type: 'downloadEntry', id: idA2, docGen: stA.docGen, playerId: 'p1' }, scriptA0);
  assert.equal(crossPlayer.ok, false);

  await ask({
    type: 'reportPlayers',
    docGen: stA.docGen,
    players: [{ playerId: 'p2', title: 'P2', srcHint: urlA2, playing: true, area: 80000 }],
    activePlayerId: 'p2',
  }, scriptA0);
  const removedPlayer = await ask({ type: 'downloadEntry', id: idA1, docGen: stA.docGen, playerId: 'p1' }, scriptA0);
  assert.equal(removedPlayer.ok, false);
  assert.equal(sent.length, 0);
});

test('R2-3: public groups/current/others contain no URL, query, token, etag, lastModified, or headers', async () => {
  const enrichedEntries = fixture.entries.map((e, i) => ({
    ...e,
    etag: `"secret-etag-${i}"`,
    lastModified: 'Mon, 01 Jan 2026 00:00:00 GMT',
    headers: { authorization: 'Bearer leaked', cookie: 'sid=leaked' },
  }));
  const built = buildGroups({
    entries: enrichedEntries,
    players: fixture.players,
    activePlayerId: 'p-main',
    docGen: fixture.docGen,
    pageTitle: fixture.pageTitle,
  });
  deepScanNoLeaks(built, 'buildGroups(fixture)');

  await resetAll();
  listeners.received({
    url: 'https://cdn.test/r2-3/movie.mp4?token=supersecret&exp=999999',
    tabId: 10, frameId: 0, statusCode: 200,
    responseHeaders: [
      { name: 'content-type', value: 'video/mp4' },
      { name: 'content-length', value: '9000000' },
      { name: 'etag', value: '"etag-private"' },
      { name: 'last-modified', value: 'Tue, 02 Jan 2026 00:00:00 GMT' },
      { name: 'set-cookie', value: 'sid=secret' },
    ],
  });
  await settle();
  const stateScript = await ask({ type: 'getState' }, scriptA0);
  const statePopup = await ask({ type: 'popupState', tabId: 10 }, popup);
  deepScanNoLeaks(stateScript, 'getState');
  deepScanNoLeaks(statePopup, 'popupState');
  assert.equal(JSON.stringify(stateScript).includes('supersecret'), false);
  assert.equal(JSON.stringify(stateScript).includes('etag-private'), false);
  assert.equal(JSON.stringify(statePopup).includes('Tue, 02 Jan 2026'), false);

  listeners.updated(10, { status: 'loading' });
  await settle();
  const afterNav = await sessionArea.get('tabs:10');
  assert.equal(afterNav['tabs:10'], undefined);
});

test('R2-4: SW restart stale activePlayerId falls back safely and late HLS probe after nav is dropped', async () => {
  await resetAll();
  const masterUrl = 'https://cdn.test/r2-4/master.m3u8';
  const otherUrl = 'https://cdn.test/r2-4/other.mp4';
  let resolveLateProbe;
  const savedFetch = globalThis.fetch;
  globalThis.fetch = () => new Promise((resolve) => {
    resolveLateProbe = () => resolve({
      ok: true, url: masterUrl, headers: new Headers(),
      text: async () => '#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=2000000,RESOLUTION=1280x720\n720p.m3u8',
    });
  });
  try {
    listeners.received({
      url: masterUrl, tabId: 10, frameId: 0, statusCode: 200,
      responseHeaders: [{ name: 'content-type', value: 'application/vnd.apple.mpegurl' }],
    });
    await settle();
    listeners.updated(10, { status: 'loading' });
    await settle();
    listeners.received({
      url: otherUrl, tabId: 10, frameId: 0, statusCode: 200,
      responseHeaders: [{ name: 'content-type', value: 'video/mp4' }, { name: 'content-length', value: '5000000' }],
    });
    await settle();
    if (resolveLateProbe) resolveLateProbe();
    await settle();
    const stAfter = await ask({ type: 'popupState', tabId: 10 }, popup);
    assert.equal(stAfter.entries.length, 1);
    assert.equal(stAfter.entries[0].kind, 'video');

    await sessionArea.set({
      'players:10': [{ playerId: 'p-survivor', frameId: 0, title: 'Other', srcHint: otherUrl, playing: true, area: 90000 }],
      'activePlayer:10': 'p-removed',
    });
    const stRestart = await ask({ type: 'popupState', tabId: 10 }, popup);
    assert.equal(stRestart.confirmed, false);
    assert.equal(stRestart.current.length, 0);
    assert.equal(stRestart.others.length, 1);
  } finally {
    globalThis.fetch = savedFetch;
  }
});

test('R2-5: five rapid reloads and iframe navigation do not accumulate or mix frames', async () => {
  await resetAll();
  for (let i = 0; i < 5; i += 1) {
    listeners.updated(10, { status: 'loading' });
    listeners.received({
      url: `https://cdn.test/r2-5/reload-${i}.mp4`, tabId: 10, frameId: 0, statusCode: 200,
      responseHeaders: [{ name: 'content-type', value: 'video/mp4' }, { name: 'content-length', value: '5000000' }],
    });
    await settle();
    const st = await ask({ type: 'popupState', tabId: 10 }, popup);
    assert.equal(st.entries.length, 1);
  }
  listeners.received({
    url: 'https://frame-1.test/f1.mp4', tabId: 10, frameId: 1, statusCode: 200,
    responseHeaders: [{ name: 'content-type', value: 'video/mp4' }, { name: 'content-length', value: '5000000' }],
  });
  listeners.received({
    url: 'https://frame-2.test/f2.mp4', tabId: 10, frameId: 2, statusCode: 200,
    responseHeaders: [{ name: 'content-type', value: 'video/mp4' }, { name: 'content-length', value: '5000000' }],
  });
  await settle();
  const genBefore = (await ask({ type: 'popupState', tabId: 10 }, popup)).docGen;
  await ask({
    type: 'reportPlayers', docGen: genBefore,
    players: [{ playerId: 'p-f1', title: 'Frame 1', srcHint: 'https://frame-1.test/f1.mp4', playing: true, area: 80000 }],
  }, scriptA1);
  await ask({
    type: 'reportPlayers', docGen: genBefore,
    players: [{ playerId: 'p-f2', title: 'Frame 2', srcHint: 'https://frame-2.test/f2.mp4', playing: true, area: 80000 }],
  }, scriptA2);
  await ask({
    type: 'reportPlayers', docGen: genBefore,
    players: [{ playerId: 'p-f2-spoof', title: 'Spoof', srcHint: 'https://frame-1.test/f1.mp4', playing: true, area: 80000 }],
  }, scriptA2);
  const stF2 = await ask({ type: 'getState', playerId: 'p-f2-spoof' }, scriptA2);
  assert.equal(stF2.current.length, 0);

  listeners.updated(10, { status: 'loading' });
  await settle();
  const staleF1 = await ask({
    type: 'reportPlayers', docGen: genBefore,
    players: [{ playerId: 'p-f1', title: 'Old Frame 1', srcHint: 'https://frame-1.test/f1.mp4', playing: true, area: 80000 }],
  }, scriptA1);
  assert.equal(staleF1.ok, false);
  assert.equal(staleF1.stale, true);
});

test('R2-6: duplicate clicks within 300ms create one capture and click after protected flips true is refused', async () => {
  await resetAll();
  const masterUrl = 'https://cdn.test/r2-6/master.m3u8';
  const savedFetch = globalThis.fetch;
  globalThis.fetch = async () => ({
    ok: true, url: masterUrl, headers: new Headers(),
    text: async () => '#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=2000000,RESOLUTION=1280x720\n720p.m3u8',
  });
  try {
    listeners.received({
      url: masterUrl, tabId: 10, frameId: 0, statusCode: 200,
      responseHeaders: [{ name: 'content-type', value: 'application/vnd.apple.mpegurl' }],
    });
    await settle();
    const st = await ask({ type: 'popupState', tabId: 10 }, popup);
    const entryId = st.entries[0].entryId;
    const choiceId = st.entries[0].choices[0].id;
    const [r1, r2] = await Promise.all([
      ask({ type: 'downloadEntry', id: entryId, choice: choiceId, docGen: st.docGen }, scriptA0),
      ask({ type: 'downloadEntry', id: entryId, choice: choiceId, docGen: st.docGen }, scriptA0),
    ]);
    assert.equal(sent.length, 1);
    assert.equal([r1.ok, r2.ok].filter(Boolean).length, 1);
    assert.equal([r1.ok, r2.ok].filter((x) => !x).length, 1);

    await ask({ type: 'eme' }, scriptA0);
    await settle(350);
    const afterProt = await ask({ type: 'downloadEntry', id: entryId, choice: choiceId, docGen: st.docGen }, scriptA0);
    assert.equal(afterProt.ok, false);
    assert.equal(sent.length, 1);
  } finally {
    globalThis.fetch = savedFetch;
  }
});

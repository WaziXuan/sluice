// Background integration test for 01: external-audio auto-only preservation,
// protected-master -> child rejection, stale docGen rejection, and removed playerId rejection.
import test from 'node:test';
import assert from 'node:assert/strict';

const listeners = {};
const on = (name) => ({ addListener: (fn) => { listeners[name] = fn; } });
const area = () => {
  let data = {};
  return {
    get: async (key) => (key in data ? { [key]: structuredClone(data[key]) } : {}),
    set: async (more) => { Object.assign(data, structuredClone(more)); },
    remove: async (key) => { for (const k of [key].flat()) delete data[k]; },
    clear: async () => { data = {}; },
  };
};
const sent = [];
const page = { id: 42, url: 'https://site.test/watch', title: 'Watch', incognito: false };
const masterUrl = 'https://cdn.test/ext/master.m3u8';
const childUrl = 'https://cdn.test/ext/720p/index.m3u8';

globalThis.chrome = {
  i18n: { getMessage: (k) => k },
  storage: { local: area(), session: area() },
  action: new Proxy({}, { get: () => async () => {} }),
  cookies: { getAll: async () => [] },
  contextMenus: { removeAll: (fn) => fn(), create: () => {}, onClicked: on('menu') },
  downloads: { onCreated: on('download'), cancel: async () => {}, download: async () => 1 },
  tabs: {
    get: async () => page,
    query: async () => [page],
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
const fetchOptsSeen = [];
globalThis.fetch = async (reqUrl, opts = {}) => {
  const href = String(reqUrl);
  fetchOptsSeen.push({ href, opts });
  if (href.endsWith('720p/index.m3u8')) {
    return {
      ok: true, url: childUrl, headers: new Headers(),
      text: async () => '#EXTM3U\n#EXTINF:3.2,\nseg0.ts\n#EXTINF:2.8,\nseg1.ts\n#EXT-X-ENDLIST\n',
    };
  }
  return {
    ok: true, url: masterUrl, headers: new Headers(),
    text: async () => [
      '#EXTM3U',
      '#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="a",NAME="Main",URI="audio/index.m3u8"',
      '#EXT-X-STREAM-INF:BANDWIDTH=2000000,RESOLUTION=720x900,AUDIO="a"',
      '720p/index.m3u8',
    ].join('\n'),
  };
};

await import('../background.js');

const ask = (message, sender) => new Promise((done) => { listeners.message(message, sender, done); });
const welcome = { id: 'self', url: 'chrome-extension://self/welcome/welcome.html' };
const script = { id: 'self', url: page.url, tab: page, frameId: 0 };
const settle = () => new Promise((r) => setTimeout(r, 40));

test('01/background: rejects child of protected master, auto-only choice, stale docGen, and removed player', async () => {
  await ask({ type: 'setConsent', allowed: true }, welcome);

  listeners.received({
    url: masterUrl, tabId: 42, frameId: 0, statusCode: 200,
    responseHeaders: [{ name: 'content-type', value: 'application/vnd.apple.mpegurl' }],
  });
  listeners.received({
    url: childUrl, tabId: 42, frameId: 0, statusCode: 200,
    responseHeaders: [{ name: 'content-type', value: 'application/vnd.apple.mpegurl' }],
  });
  await settle();
  await ask({
    type: 'reportPlayers',
    players: [{ playerId: 'p-1', title: 'Main', srcHint: masterUrl, playing: true, area: 100000 }],
    activePlayerId: 'p-1',
  }, script);
  const getState = () => ask({ type: 'getState', playerId: 'p-1' }, script);
  let st = await getState();
  const deadline = Date.now() + 2000;
  while ((!st.current?.[0]?.trackOptions || !st.current?.[0]?.durationLabel) && Date.now() < deadline) {
    await settle();
    st = await getState();
  }
  assert.equal(st.current.length, 1);
  assert.equal(st.current[0].autoOnlyReason, 'externalAudio');
  assert.equal(st.current[0].durationLabel, '0:06');
  assert.equal(st.current[0].resolutionLabel, '720×900');
  assert.ok(st.current[0].sizeLabel.startsWith('~'));
  const childFetches = fetchOptsSeen.filter((f) => f.href.endsWith('720p/index.m3u8'));
  assert.equal(childFetches.some((f) => f.opts?.redirect === 'error' && f.opts?.referrerPolicy === 'no-referrer'), true);
  assert.equal(st.current[0].choices.length, 0);
  assert.equal(st.current[0].mergedCount, 2);
  assert.equal(JSON.stringify(st).includes('https://'), false);

  // Non-empty choice on auto-only entry must be rejected.
  const badChoice = await ask({ type: 'downloadEntry', id: st.current[0].entryId, choice: 'c-0', docGen: st.docGen, playerId: 'p-1' }, script);
  assert.equal(badChoice.ok, false);
  // Removed playerId must be rejected.
  const badPlayer = await ask({ type: 'downloadEntry', id: st.current[0].entryId, choice: '', docGen: st.docGen, playerId: 'p-gone' }, script);
  assert.equal(badPlayer.ok, false);

  // Mark master protected: submitting the child entry directly must also be rejected.
  const rawBefore = await chrome.storage.session.get('tabs:42');
  const masterEntry = rawBefore['tabs:42'].find((e) => e.url === masterUrl);
  const childEntry = rawBefore['tabs:42'].find((e) => e.url === childUrl);
  const legacyChild = await ask({ type: 'downloadEntry', id: childEntry.id, choice: '', docGen: st.docGen }, script);
  assert.equal(legacyChild.ok, false);
  assert.equal(st.current[0].trackOptions[0].audio[0].name, 'Main');
  assert.equal(st.current[0].trackOptions[0].audio[0].external, true);
  assert.equal(sent.length, 0);
  const automatic = await ask({ type: 'downloadEntry', id: masterEntry.id, choice: '', docGen: st.docGen }, script);
  assert.equal(automatic.ok, true);
  assert.equal(sent.length, 1);
  assert.equal(sent[0].capture.request.url, masterUrl);
  // Opaque `master.m3u8` matched to player `Main` sends `Main` as both file_name and page_title!
  assert.equal(sent[0].capture.file_name, 'Main');
  assert.equal(sent[0].capture.page_title, 'Main');
  masterEntry.protected = true;
  await chrome.storage.session.set({ 'tabs:42': rawBefore['tabs:42'] });
  const bypassChild = await ask({ type: 'downloadEntry', id: childEntry.id, choice: '', docGen: st.docGen, playerId: 'p-1' }, script);
  assert.equal(bypassChild.ok, false);
  assert.equal(sent.length, 1);

  // Reload bumps docGen; old docGen and old reportPlayers must be rejected.
  listeners.updated(42, { status: 'loading' });
  await settle();
  const staleReport = await ask({
    type: 'reportPlayers',
    docGen: st.docGen,
    players: [{ playerId: 'p-1', title: 'Old', srcHint: masterUrl, playing: true, area: 100000 }],
    activePlayerId: 'p-1',
  }, script);
  assert.equal(staleReport.ok, false);
  assert.equal(staleReport.stale, true);
  const stale = await ask({ type: 'downloadEntry', id: masterEntry.id, choice: '', docGen: st.docGen }, script);
  assert.equal(stale.ok, false);
  assert.equal(sent.length, 1);
  await ask({ type: 'setConsent', allowed: false }, welcome);
});

// Separate sound, sound only and players in embedded pages: what is offered, to whom,
// and what is then sent to the app. Addresses never come from a page.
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
const ownDownloads = [];
let features = ['corr', 'sound'];
const page = { id: 7, url: 'https://site.test/watch', title: 'Watch', incognito: false };

globalThis.chrome = {
  i18n: { getMessage: (k) => k },
  storage: { local: area(), session: area() },
  action: new Proxy({}, { get: () => async () => {} }),
  cookies: { getAll: async ({ url }) => [{ name: 'for', value: new URL(url).pathname.slice(1) }] },
  contextMenus: { removeAll: (fn) => fn(), create: () => {}, onClicked: on('menu') },
  downloads: { onCreated: on('download'), cancel: async () => {}, download: async (d) => { ownDownloads.push(d); return 1; } },
  tabs: {
    get: async () => page, query: async () => [page], create: async () => {}, sendMessage: async () => {},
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
          if (m.cmd === 'capture') sent.push(m.capture);
          const reply = m.cmd === 'hello' ? { reply: 'hello', features }
            : { reply: 'capture_result', correlation: m.capture?.correlation, disposition: 'accepted', task: { id: 1, state: 'queued' } };
          setTimeout(() => answer({ seq: m.seq, ...reply }), 0);
        },
      };
    },
  },
};

await import('../background.js');
const { sniffResponse } = await import('../lib/sniff.js');

const ask = (message, sender) => new Promise((done) => { listeners.message(message, sender, done); });
const welcome = { id: 'self', url: 'chrome-extension://self/welcome/welcome.html' };
const inFrame = (frameId) => ({ id: 'self', url: page.url, tab: page, frameId });
const settle = () => new Promise((r) => setTimeout(r, 40));
let request = 0;
async function seen(path, type, { frameId = 0, status = 200, size = 5_000_000 } = {}) {
  const responseHeaders = status === 206
    ? [{ name: 'content-type', value: type }, { name: 'content-range', value: `bytes 0-9/${size}` }]
    : [{ name: 'content-type', value: type }, { name: 'content-length', value: String(size) }];
  request += 1;
  listeners.received({ url: `https://cdn.test/${path}`, tabId: page.id, frameId, requestId: `r${request}`, statusCode: status, responseHeaders });
  await settle();
}
const named = (state, name) => state.entries.find((e) => e.name === name);

test('a video can take the sound of a file from the same page, and only that', async () => {
  await ask({ type: 'setConsent', allowed: true }, welcome);
  await seen('v.mp4', 'video/mp4');
  await seen('a.m4a', 'audio/mp4');
  await seen('ad.m4a', 'audio/mp4', { frameId: 9 });
  const top = inFrame(0);
  const state = await ask({ type: 'getState' }, top);
  const video = named(state, 'v.mp4');
  const audio = named(state, 'a.m4a');
  assert.equal(video.soundOnly, true);
  assert.deepEqual(video.sounds.map((s) => s.id), [audio.id]);
  assert.match(video.sounds[0].label, /^a\.m4a · /);
  assert.equal(audio.soundOnly, undefined);
  assert.equal(JSON.stringify(state).includes('https://cdn.test'), false);

  const pick = (sound, id = video.id) => ask({ type: 'downloadEntry', id, docGen: state.docGen, sound }, top);
  assert.equal((await pick(audio.id)).ok, true);
  const { request: wanted } = sent.pop();
  const cookie = (headers) => headers.find(([name]) => name.toLowerCase() === 'cookie')?.[1];
  assert.equal(wanted.url, 'https://cdn.test/v.mp4');
  assert.equal(cookie(wanted.headers), 'for=v.mp4');
  assert.equal(wanted.sound.from.url, 'https://cdn.test/a.m4a');
  assert.equal(cookie(wanted.sound.from.headers), 'for=a.m4a');

  assert.equal((await pick('only')).ok, true);
  assert.equal(sent.pop().request.sound, 'only');
  // Not the sound of an advert, not an address, and not "only the sound" of a sound.
  const advert = named(state, 'ad.m4a');
  for (const [sound, id] of [[advert.id], ['https://evil.test/a'], [video.id], ['only', audio.id]]) {
    assert.equal((await pick(sound, id)).ok, false, sound);
  }
  assert.equal(sent.length, 0);
});

test('an app that cannot do it is not asked, and Chrome does not save the wrong thing instead', async () => {
  features = ['corr'];
  const top = inFrame(0);
  const state = await ask({ type: 'getState' }, top);
  const result = await ask({ type: 'downloadEntry', id: named(state, 'v.mp4').id, docGen: state.docGen, sound: 'only', choice: '' }, top);
  // The same choice was sent a moment ago, so wait for that guard first.
  if (result.duplicate) await new Promise((r) => setTimeout(r, 2100));
  const again = await ask({ type: 'downloadEntry', id: named(state, 'v.mp4').id, docGen: state.docGen, sound: 'only' }, top);
  assert.equal(again.ok, false);
  assert.equal(again.duplicate, undefined);
  assert.equal(sent.length, 0);
  assert.equal(ownDownloads.length, 0);
  features = ['corr', 'sound'];
});

test('an embedded player sees and downloads only what its own page asked for', async () => {
  await seen('inner.mp4', 'video/mp4', { frameId: 4 });
  const player = (title, src) => [{ playerId: 'p-1', title, srcHint: src, playing: true, area: 90_000 }];
  const top = inFrame(0);
  const inner = inFrame(4);
  await ask({ type: 'reportPlayers', players: player('Outside', 'https://cdn.test/v.mp4'), activePlayerId: 'p-1' }, top);
  await ask({ type: 'reportPlayers', players: player('Inside', 'https://cdn.test/inner.mp4'), activePlayerId: 'p-1' }, inner);

  // Both call their player p-1, and each gets its own.
  const outside = await ask({ type: 'getState', playerId: 'p-1' }, top);
  assert.deepEqual(outside.current.map((g) => g.name), ['Outside']);
  const inside = await ask({ type: 'getState', playerId: 'p-1' }, inner);
  assert.deepEqual(inside.entries.map((g) => g.name), ['Inside']);
  assert.equal(inside.confirmed, true);

  const get = (id) => ask({ type: 'downloadEntry', id, docGen: inside.docGen, playerId: 'p-1' }, inner);
  assert.equal((await get(outside.current[0].id)).ok, false);
  assert.equal((await get(inside.current[0].id)).ok, true);
  assert.equal(sent.pop().request.url, 'https://cdn.test/inner.mp4');

  // The popup shows the page's own player; without one, the embedded one.
  const popup = () => ask({ type: 'popupState', tabId: page.id }, welcome);
  assert.deepEqual((await popup()).current.map((g) => g.name), ['Outside']);
  await ask({ type: 'reportPlayers', players: [], activePlayerId: '' }, top);
  await ask({ type: 'reportPlayers', players: player('Inside', 'https://cdn.test/inner.mp4'), activePlayerId: 'p-1' }, inner);
  assert.deepEqual((await popup()).current.map((g) => g.name), ['Inside']);
});

test('one track read in ranges is a file; the pieces of a stream are not', () => {
  const sniff = (statusCode, size, type = 'video/mp4') => sniffResponse({
    url: 'https://cdn.test/30080.m4s', statusCode,
    responseHeaders: { 'content-type': type, ...(statusCode === 206 ? { 'content-range': `bytes 0-9/${size}` } : { 'content-length': String(size) }) },
  });
  assert.equal(sniff(206, 9_000_000).kind, 'video');
  assert.equal(sniff(206, 9_000_000, 'application/octet-stream').track, true);
  assert.equal(sniff(206, 9_000_000, 'audio/mp4').kind, 'audio');
  assert.equal(sniff(206, 9_000), null);
  assert.equal(sniff(206, '*'), null);
  assert.equal(sniff(200, 9_000_000), null);
  assert.equal(sniff(206, 9_000_000, 'video/iso.segment'), null);
});

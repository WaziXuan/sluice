import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { once } from 'node:events';
import test from 'node:test';
import { inspectMasterPlaylist } from '../lib/m3u8.js';

const base = 'http://127.0.0.1/final/master.m3u8';
const master = `#EXTM3U
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="main",NAME="English",LANGUAGE="en",DEFAULT=YES,AUTOSELECT=YES
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="main",NAME="中文",LANGUAGE="zh",URI="zh.m3u8",AUTOSELECT=YES
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="other",NAME="English",LANGUAGE="en",URI="other.m3u8"
#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID="subs",NAME="English",LANGUAGE="en",URI="en-vtt.m3u8",DEFAULT=YES,FORCED=YES
#EXT-X-STREAM-INF:BANDWIDTH=100,RESOLUTION=640x360,AUDIO="main",SUBTITLES="subs"
low.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=400,RESOLUTION=1280x720,AUDIO="main"
high.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=400,RESOLUTION=1280x720,AUDIO="other"
high.m3u8
`;

test('10C quality labels never echo untrusted codec or group text', () => {
  const input = `#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=400,RESOLUTION=1280x720,CODECS="https://127.0.0.1/private"
a.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=400,RESOLUTION=1280x720,CODECS="avc1.640028"
b.m3u8`;
  const { choices } = inspectMasterPlaylist(input, base);
  assert.equal(choices.length, 2);
  assert.ok(choices.every(({ label }) => !label.includes('/') && !label.includes('127')));
});

test('10A discovers embedded, external and forced tracks without collapsing equal variants', async () => {
  const { trackCatalog, trackOptions } = await import('../lib/tracks.js');
  const catalog = await trackCatalog(master, base);
  const options = trackOptions(catalog);
  assert.equal(options.length, 3);
  assert.equal(new Set(options.map((v) => v.id)).size, 3);
  assert.equal(catalog.variants[0].audio[1].url, 'http://127.0.0.1/final/zh.m3u8');
  assert.equal(options[0].audio[0].external, false);
  assert.equal(options[0].audio[1].autoselect, true);
  assert.equal(options[0].subtitles[0].forced, true);
  assert.equal(options[0].subtitles[0].default, true);
  assert.equal(JSON.stringify(options).includes('.m3u8'), false);
  assert.equal(inspectMasterPlaylist(master, base).autoOnlyReason, 'externalAudio');
});

test('10B quality switches preserve the same track or report stale, even for the same language', async () => {
  const { trackCatalog, selectTrack, trackOptions } = await import('../lib/tracks.js');
  const catalog = await trackCatalog(master, base);
  const [low, high, other] = trackOptions(catalog);
  const audio = low.audio[1].id;
  assert.equal(selectTrack(catalog, { variant: high.id, audio }).audio.language, 'zh');
  assert.equal(selectTrack(catalog, { variant: other.id, audio }).status, 'stale');
  assert.equal(selectTrack(catalog, { variant: low.id }).audio.language, 'en');
  assert.equal(selectTrack(catalog, { variant: low.id, mode: 'audio-only' }).status, 'unsupported');
  assert.equal(selectTrack(catalog, { variant: low.id, mode: 'audio-only', audio }).status, 'ready');
  const changed = await trackCatalog(master.replace('zh.m3u8', 'new.m3u8'), base);
  assert.equal(selectTrack(changed, { variant: low.id, audio }).status, 'stale');
});

test('10C rejects forged, foreign, redirected, expired and protected selections', async () => {
  const { trackCatalog, trackOptions, verifyTrackSelection } = await import('../lib/tracks.js');
  const catalog = await trackCatalog(master, base);
  const [low, , other] = trackOptions(catalog);
  const selected = { variant: low.id, audio: low.audio[1].id };
  async function verify(patch, selection = selected) {
    return verifyTrackSelection(base, selection, async (_url, options) => {
      assert.equal(options.redirect, 'error');
      return { ok: true, url: base, text: async () => master, ...patch };
    });
  }
  assert.equal((await verify({})).status, 'ready');
  assert.equal((await verify({}, { ...selected, audio: other.audio[0].id })).status, 'stale');
  assert.equal((await verify({}, { ...selected, audio: 'http://127.0.0.1/forged' })).status, 'stale');
  assert.equal((await verify({ url: 'http://127.0.0.1:2/redirect' })).status, 'unavailable');
  assert.equal((await verify({ ok: false })).status, 'unavailable');
  for (const method of ['SAMPLE-AES', 'AES-256']) {
    assert.equal((await verify({ text: async () => master + '#EXT-X-SESSION-KEY:METHOD=' + method })).status, 'unavailable');
  }
  assert.equal((await verify({
    text: async () => master + '#EXT-X-SESSION-KEY:METHOD=SAMPLE-AES,METHOD=NONE',
  })).status, 'unavailable');
  const another = await trackCatalog(master, new URL('another.m3u8', base));
  assert.equal((await verify({}, { ...selected, audio: trackOptions(another)[0].audio[1].id })).status, 'stale');
});

test('10C verifier never follows a cross-origin redirect on loopback', async (context) => {
  const { trackCatalog, trackOptions, verifyTrackSelection } = await import('../lib/tracks.js');
  async function server(handler) {
    const listener = createServer(handler).listen(0, '127.0.0.1');
    context.after(() => new Promise((done) => listener.close(done)));
    await once(listener, 'listening');
    return `http://127.0.0.1:${listener.address().port}`;
  }
  let foreignRequests = 0;
  const foreign = await server((_req, res) => {
    foreignRequests += 1;
    res.end(master);
  });
  let response = (res) => res.end(master);
  const origin = await server((_req, res) => response(res));
  const address = origin + '/master.m3u8';
  const catalog = await trackCatalog(master, address);
  const [low] = trackOptions(catalog);
  const selection = { variant: low.id, audio: low.audio[1].id };
  assert.equal((await verifyTrackSelection(address, selection)).status, 'ready');
  response = (res) => res.writeHead(302, { location: foreign + '/master.m3u8' }).end();
  assert.equal((await verifyTrackSelection(address, selection)).status, 'unavailable');
  assert.equal(foreignRequests, 0);
  response = (res) => res.writeHead(403).end();
  assert.equal((await verifyTrackSelection(address, selection)).status, 'unavailable');
  response = (res) => res.end('<html>Login required</html>');
  assert.equal((await verifyTrackSelection(address, selection)).status, 'unavailable');
});

test('10C track attributes reject duplicates and missing quotes but preserve quoted separators', async () => {
  const { trackCatalog, trackOptions } = await import('../lib/tracks.js');
  const edited = (line) => master.replace('NAME="English",LANGUAGE="en",DEFAULT=YES', line);
  const quoted = trackOptions(await trackCatalog(edited('NAME="English, commentary = main",LANGUAGE="en",DEFAULT=YES'), base));
  assert.equal(quoted[0].audio[0].name, 'English, commentary = main');
  assert.equal(await trackCatalog(edited('NAME="English",NAME="Other",LANGUAGE="en",DEFAULT=YES'), base), null);
  assert.equal(await trackCatalog(edited('NAME=English,LANGUAGE="en",DEFAULT=YES'), base), null);
});

test('10C group names are case-sensitive and an empty or ambiguous audio group cannot auto-select', async () => {
  const { trackCatalog, trackOptions, selectTrack } = await import('../lib/tracks.js');
  for (const bad of [
    master.replace('AUDIO="main",SUBTITLES', 'AUDIO="Main",SUBTITLES'),
    master.replace('AUDIO="main",SUBTITLES', 'AUDIO="",SUBTITLES'),
    master.replace('URI="zh.m3u8",AUTOSELECT=YES', 'URI="zh.m3u8",DEFAULT=YES,AUTOSELECT=YES'),
  ]) {
    const catalog = await trackCatalog(bad, base);
    const [option] = trackOptions(catalog);
    assert.notEqual(selectTrack(catalog, { variant: option?.id }).status, 'ready');
  }
});

test('10A final response URL resolves paths and distinguishes forced subtitles', async () => {
  const { trackCatalog, trackOptions } = await import('../lib/tracks.js');
  const source = master.replace('zh.m3u8', '../audio/zh.m3u8')
    .replace('en-vtt.m3u8', '/text/en.m3u8')
    .replace('#EXT-X-STREAM-INF:', '#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID="subs",NAME="French",LANGUAGE="fr",URI="/text/fr.m3u8"\n#EXT-X-STREAM-INF:');
  const catalog = await trackCatalog(source, 'http://127.0.0.1/redirected/final/master.m3u8');
  assert.equal(catalog.variants[0].audio[1].url, 'http://127.0.0.1/redirected/audio/zh.m3u8');
  assert.equal(catalog.variants[0].subtitles[0].url, 'http://127.0.0.1/text/en.m3u8');
  assert.deepEqual(trackOptions(catalog)[0].subtitles.map((sub) => sub.forced), [true, false]);
});

test('10C rejects unsafe child URLs and excludes bidi, control, and oversized labels', async () => {
  const { trackCatalog, trackOptions, selectTrack } = await import('../lib/tracks.js');
  for (const reference of ['http://user@127.0.0.1/a', 'file:///a']) {
    const catalog = await trackCatalog(master.replace('zh.m3u8', reference), base);
    const [option] = trackOptions(catalog);
    assert.equal(option.audio.length, 1);
    const unsafe = catalog.variants[0].audio[1].id;
    assert.equal(selectTrack(catalog, { variant: option.id, audio: unsafe }).status, 'unsupported');
  }
  for (const name of ['A\u202eB', 'A\u0001B', 'A'.repeat(100)]) {
    const catalog = await trackCatalog(master.replace('NAME="English"', `NAME="${name}"`), base);
    assert.equal(trackOptions(catalog)[0].audio[0].name, '');
  }
});

test('10C bounds 5000 entries, keeps a late default visible, and binds IDs to signed revisions', async () => {
  const { trackCatalog, visibleTrackOptions, selectTrack } = await import('../lib/tracks.js');
  const audio = Array.from({ length: 5000 }, (_, i) =>
    `#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="a",NAME="Audio ${i}",URI="a${i}.m3u8"${i === 4999 ? ',DEFAULT=YES' : ''}`);
  const source = ['#EXTM3U', ...audio, '#EXT-X-STREAM-INF:BANDWIDTH=1,AUDIO="a"', 'v.m3u8'].join('\n');
  const catalog = await trackCatalog(source, base + '?signature=one');
  const options = visibleTrackOptions(catalog);
  assert.equal(options[0].audio.length, 8);
  assert.ok(options[0].audio.some((track) => track.default && track.name === 'Audio 4999'));
  assert.deepEqual(visibleTrackOptions(await trackCatalog(source, base + '?signature=one')), options);
  assert.equal(selectTrack(catalog, { variant: options[0].id }).audio.name, 'Audio 4999');
  const next = await trackCatalog(source, base + '?signature=two');
  assert.equal(selectTrack(next, { variant: options[0].id }).status, 'stale');
  assert.equal(await trackCatalog(source + '\n#' + '汉'.repeat(700_000), base), null);
});

test('10C stops reading a streamed master at the byte limit', async () => {
  const { verifyTrackSelection } = await import('../lib/tracks.js');
  let stopped = false;
  let textCalled = false;
  const body = new ReadableStream({
    start(controller) { controller.enqueue(new Uint8Array(2 * 1024 * 1024 + 1)); },
    cancel() { stopped = true; },
  });
  const result = await verifyTrackSelection(base, {}, async () => ({
    ok: true, url: base, body, headers: new Headers(),
    text: async () => { textCalled = true; return master; },
  }));
  assert.equal(result.status, 'unavailable');
  assert.equal(stopped, true);
  assert.equal(textCalled, false);
});

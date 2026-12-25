import assert from 'node:assert/strict';
import test from 'node:test';
import { sendCapture } from '../host.js';
import { START_TIMEOUT_MS } from '../lib/capture.js';
import { trackCatalog } from '../lib/tracks.js';
import { captureReceiptFromResult } from '../sw/requests.js';

function fakeHost(t, answer) {
  const previous = globalThis.chrome;
  t.after(() => { globalThis.chrome = previous; });
  const captures = [];
  globalThis.chrome = { runtime: {
    connectNative() {
      let receive;
      return {
        onMessage: { addListener(listener) { receive = listener; } },
        onDisconnect: { addListener() {} },
        disconnect() {},
        postMessage(frame) {
          if (frame.cmd === 'capture') captures.push(frame.capture);
          const reply = answer(frame, captures.length);
          if (reply) queueMicrotask(() => receive({ seq: frame.seq, ...reply }));
        },
      };
    },
  } };
  return captures;
}

const capture = { request: { url: 'http://127.0.0.1/sample.m3u8' }, explicit: true };

test('new extension uses the old capture shape when hello has no features', async (t) => {
  const captures = fakeHost(t, ({ cmd }) => ({ reply: cmd === 'hello' ? 'hello' : 'task' }));
  assert.equal((await sendCapture(capture, 100)).outcome, 'accept');
  assert.deepEqual(captures, [capture]);
  assert.equal((await sendCapture(capture, 100, { selection: { variant: '123' } })).outcome, 'unsupported');
  assert.equal((await sendCapture(capture, 100, { saveAnyway: true })).outcome, 'unsupported');
  assert.deepEqual(captures, [capture]);
});

test('lost response retries with the original correlation and save anyway uses a fresh one', async (t) => {
  const captures = fakeHost(t, (frame, count) => {
    if (frame.cmd === 'hello') return { reply: 'hello', features: ['corr', 'track', 'qprio'] };
    if (count === 1) return null;
    return { reply: 'capture_result', correlation: frame.capture.correlation,
      disposition: 'accepted', task: { id: 1 } };
  });
  const selection = { variant: 'v1:0:0123456789abcdef0123456789abcdef', track: 't1:1:0123456789abcdef0123456789abcdef' };
  assert.equal((await sendCapture(capture, 45, { selection })).outcome, 'accept');
  assert.equal(captures.length, 2);
  assert.ok(captures[0].correlation);
  assert.deepEqual(captures[0], captures[1]);
  assert.equal(captures[1].track, selection.track);
  assert.equal((await sendCapture(capture, 100, { saveAnyway: true })).outcome, 'accept');
  assert.equal(captures[2].save_anyway, true);
  assert.notEqual(captures[2].correlation, captures[1].correlation);
});

test('starting the host does not use up the time the app has to look at the file', async (t) => {
  const { chrome: previous } = globalThis;
  t.after(() => { globalThis.chrome = previous; });
  let ports = 0;
  globalThis.chrome = { runtime: { connectNative() {
    ports += 1;
    let receive;
    return {
      onMessage: { addListener(fn) { receive = fn; } },
      onDisconnect: { addListener() {} },
      disconnect() {},
      postMessage({ seq, cmd, capture: sent }) {
        const reply = cmd === 'hello' ? { reply: 'hello', features: ['corr'] }
          : { reply: 'capture_result', correlation: sent.correlation, disposition: 'declined', reason: 'not-fetchable' };
        setTimeout(() => receive({ seq, ...reply }), 120);
      },
    };
  } } };
  const result = await sendCapture({ ...capture, explicit: false }, 200);
  assert.equal(result.outcome, 'decline');
  assert.equal(ports, 1);
  assert.equal(captureReceiptFromResult(result.correlation, result).reason, 'not-fetchable');
});

test('an ambiguous capture is never replayed through a host that lost corr', async (t) => {
  const captures = fakeHost(t, ({ cmd }, count) => cmd === 'hello'
    ? { reply: 'hello', features: count === 0 ? ['corr'] : [] }
    : null);
  assert.equal((await sendCapture(capture, 45)).outcome, 'unknown');
  assert.equal(captures.length, 1);
});

test('legacy hosts receive neither site nor relink and cannot consume a bound link', async (t) => {
  const frames = fakeHost(t, ({ cmd }) => ({ reply: cmd === 'hello' ? 'hello' : 'task' }));
  await sendCapture(capture, 100, { site: '127.0.0.1' });
  assert.deepEqual(frames, [capture]);
  assert.equal((await sendCapture(capture, 100, { relink: 'session_12345678' })).outcome, 'unsupported');
  assert.deepEqual(frames, [capture]);
});

test('a capable host receives only the initiating hostname and the bound token', async (t) => {
  const frames = fakeHost(t, ({ cmd }) => (
    cmd === 'hello' ? { reply: 'hello', features: ['site', 'relink', 'corr'] } : { reply: 'task' }
  ));
  assert.equal((await sendCapture(capture, 100, { site: '127.0.0.1', relink: 'session_12345678' })).outcome, 'accept');
  assert.deepEqual(frames, [{ ...capture, site: '127.0.0.1', relink: 'session_12345678' }]);
});

test('a capture storm keeps at most four hello and replay ports in flight', async (t) => {
  const prev = globalThis.chrome;
  t.after(() => { globalThis.chrome = prev; });
  let active = 0;
  let peak = 0;
  let captures = 0;
  globalThis.chrome = { runtime: { connectNative() {
    active += 1;
    peak = Math.max(peak, active);
    let receive;
    return {
      onMessage: { addListener(cb) { receive = cb; } },
      onDisconnect: { addListener() {} },
      disconnect() { active -= 1; },
      postMessage(frame) {
        if (frame.cmd === 'hello') {
          queueMicrotask(() => receive({ seq: frame.seq, reply: 'hello', features: ['corr'] }));
        } else {
          captures += 1;
        }
      },
    };
  } } };
  const results = await Promise.all(Array.from({ length: 20 }, () => sendCapture(capture, 40)));
  assert.ok(results.every(({ outcome }) => outcome === 'unknown'));
  assert.ok(peak <= 4);
  assert.equal(captures, 40);
  assert.equal(active, 0);
});

test('many captures at once wait for their turn, up to a limit, and are dropped when no longer wanted', async (t) => {
  const captures = fakeHost(t, ({ cmd }) => ({ reply: cmd === 'hello' ? 'hello' : 'task' }));
  const outcomes = async (count, options) => {
    const all = await Promise.all(Array.from({ length: count }, (_, i) => sendCapture({ ...capture, n: i }, 200, options)));
    return Object.groupBy(all, ({ outcome }) => outcome);
  };
  assert.equal((await outcomes(12)).accept.length, 12);
  assert.deepEqual(captures.map(({ n }) => n), Array.from({ length: 12 }, (_, i) => i));
  const { accept, busy } = await outcomes(70);
  assert.deepEqual([accept.length, busy.length], [68, 2]);
  captures.length = 0;
  assert.equal((await outcomes(6, { wanted: async () => false })).gone.length, 6);
  assert.equal(captures.length, 0);
  assert.equal((await outcomes(1)).accept.length, 1, 'every place was given back');
});

test('a legacy task sent in place of hello cannot accept an unsent capture', async (t) => {
  const frames = fakeHost(t, () => ({ reply: 'task', task: { id: 1 } }));
  assert.equal((await sendCapture(capture, 100)).outcome, 'invalid');
  assert.deepEqual(frames, []);
});

test('native catalog matches engine sort order and rendition indexes', async () => {
  const master = [
    '#EXTM3U',
    '#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID="s",NAME="English",URI="subtitle.m3u8"',
    '#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="a",NAME="English",URI="audio.m3u8"',
    '#EXT-X-STREAM-INF:BANDWIDTH=100,RESOLUTION=640x360,AUDIO="a"',
    'low.m3u8',
    '#EXT-X-STREAM-INF:BANDWIDTH=400,RESOLUTION=1280x720',
    'high.m3u8',
  ].join('\n');
  const result = await trackCatalog(master, capture.request.url);
  const low = result.nativeChoices.find((item) => item.track);
  assert.equal(low.label, '360p · English');
  assert.match(low.variant, /^v1:1:[0-9a-f]{32}$/);
  assert.equal(low.track, low.variant.replace(/^v1:1:/, 't1:1:'));
  const unsafe = await trackCatalog(master.replace('high.m3u8', '//other.test/high.m3u8'), capture.request.url);
  assert.deepEqual(unsafe.nativeChoices, []);
});

test('only a download asks the host to start Sluice, and it gets the time for that', async (t) => {
  const frames = [];
  fakeHost(t, (frame) => { frames.push(frame); return { reply: 'error', error: { kind: 'not_found' } }; });
  const { checkHost } = await import('../host.js');
  await checkHost(50);
  await sendCapture(capture, 50);
  assert.deepEqual(frames.map((f) => [f.cmd, f.start]), [['hello', undefined], ['hello', true]]);
  assert.ok(START_TIMEOUT_MS + 3000 > 5000);
});

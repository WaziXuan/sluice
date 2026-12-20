// Capture decision branches, payload shape and the flow that must never cancel
// the browser download unless the backend explicitly accepted it.
import test from 'node:test';
import assert from 'node:assert/strict';

import {
  buildCapture,
  CAPTURE_TIMEOUT_MS,
  decideCapture,
  hostReplyOutcome,
  HOST_NAME,
  PROTOCOL_VERSION,
  runCapture,
  schemeOf,
  shouldCancelBrowserDownload,
} from '../lib/capture.js';

const goodItem = {
  id: 7,
  url: 'https://cdn.test/files/report.pdf?x=1',
  filename: 'C:\\Users\\u\\Downloads\\report.pdf',
  referrer: 'https://site.test/page',
  totalBytes: 123456,
  state: 'in_progress',
  byExtensionId: undefined,
  method: 'GET',
  tabId: 3,
};

const ctx = {
  cookie: 'sid=abc',
  referrer: 'https://site.test/page',
  userAgent: 'Mozilla/5.0 Test',
  size: 123456,
  pageTitle: 'Report page',
};

function io(overrides = {}) {
  const calls = { cancelled: [], sent: [] };
  const base = {
    enrich: async () => ({}),
    send: async (capture) => {
      calls.sent.push(capture);
      return 'accept';
    },
    cancel: async (id) => {
      calls.cancelled.push(id);
    },
    ...overrides,
  };
  return { io: base, calls };
}

test('decision: a normal GET download over https is taken', () => {
  const d = decideCapture(goodItem, {});
  assert.deepEqual(d, { take: true, reason: 'ok' });
  assert.equal(decideCapture({ url: 'http://cdn.test/a.zip' }, {}).take, true);
});

test('decision: blob, data and other non-http schemes are never taken', () => {
  assert.equal(decideCapture({ url: 'blob:https://site.test/1234' }, {}).reason, 'blob');
  assert.equal(decideCapture({ url: 'data:text/plain;base64,AAAA' }, {}).reason, 'data');
  assert.equal(decideCapture({ url: 'chrome-extension://abc/a.pdf' }, {}).reason, 'scheme');
  assert.equal(decideCapture({ url: 'file:///C:/a.pdf' }, {}).reason, 'scheme');
  assert.equal(decideCapture({ url: 'javascript:alert(1)' }, {}).reason, 'scheme');
  assert.equal(decideCapture({ url: '' }, {}).reason, 'no-url');
  assert.equal(decideCapture(null, {}).reason, 'no-url');
  assert.equal(decideCapture({ url: 'https://bad host/a' }, {}).reason, 'invalid-url');
  assert.equal(schemeOf('HTTPS://a.test/x'), 'https');
  assert.equal(schemeOf('blob:https://a.test/1'), 'blob');
  assert.equal(schemeOf('not a url'), '');
});

test('decision: extension-triggered, incognito, POST, form-POST and Alt are skipped', () => {
  assert.equal(decideCapture({ ...goodItem, byExtensionId: 'selfid' }, {}).reason, 'extension');
  assert.equal(decideCapture(goodItem, { incognito: true }).reason, 'incognito');
  assert.equal(decideCapture({ ...goodItem, incognito: true }, {}).reason, 'incognito');
  assert.equal(decideCapture({ ...goodItem, method: 'POST' }, {}).reason, 'method');
  assert.equal(decideCapture({ ...goodItem, method: 'post' }, {}).reason, 'method');
  assert.equal(decideCapture(goodItem, { postRequest: true }).reason, 'post');
  assert.equal(decideCapture(goodItem, { altHeld: true }).reason, 'alt');
  // a completed or interrupted item is not ours to cancel
  assert.equal(decideCapture({ ...goodItem, state: 'complete' }, {}).reason, 'state');
  // a lowercase get is still a GET
  assert.equal(decideCapture({ ...goodItem, method: 'get' }, {}).take, true);
  // unknown method field is left to the request observation
  assert.equal(decideCapture({ ...goodItem, method: undefined }, {}).take, true);
});

test('capture payload matches protocol.rs Capture / RequestSpec', () => {
  const capture = buildCapture(goodItem, ctx);
  assert.deepEqual(Object.keys(capture).sort(), ['explicit', 'file_name', 'kind', 'page_title', 'request', 'size']);
  assert.equal(capture.request.url, goodItem.url);
  assert.deepEqual(capture.request.headers, [
    ['Cookie', 'sid=abc'],
    ['Referer', 'https://site.test/page'],
    ['User-Agent', 'Mozilla/5.0 Test'],
  ]);
  assert.equal(capture.file_name, 'report.pdf');
  assert.equal(capture.size, 123456);
  assert.equal(capture.page_title, 'Report page');
  assert.equal(capture.explicit, false);
  assert.equal(capture.kind, null);

  // explicit capture from the popup: no cookie -> header omitted
  const explicit = buildCapture({ url: 'https://cdn.test/a.m3u8' }, { explicit: true, cookie: '' });
  assert.equal(explicit.explicit, true);
  assert.equal(explicit.kind, 'hls');
  assert.equal(explicit.file_name, 'a.m3u8');
  assert.equal(explicit.size, null);
  assert.equal(explicit.page_title, null);
  assert.deepEqual(explicit.request.headers, []);

  // non-TaskKind sniff kinds are not sent as `kind`; the probe decides
  assert.equal(buildCapture({ url: 'https://cdn.test/v.mp4' }, { kind: 'video' }).kind, null);

  // size and name fall back to the item when the context has none
  const fallback = buildCapture(goodItem, {});
  assert.equal(fallback.size, 123456);
  assert.equal(fallback.file_name, 'report.pdf');
  assert.equal(buildCapture({ url: 'https://cdn.test/dir/x.mp4' }, {}).file_name, 'x.mp4');
});

test('host replies: only ok/task accept; declined/error/hello/events never do', () => {
  assert.equal(hostReplyOutcome({ reply: 'ok' }), 'accept');
  assert.equal(hostReplyOutcome({ reply: 'task', task: {} }), 'accept');
  assert.equal(hostReplyOutcome({ reply: 'declined' }), 'decline');
  assert.equal(hostReplyOutcome({ reply: 'error', error: { kind: 'network', message: 'x' } }), 'error');
  assert.equal(hostReplyOutcome({ reply: 'hello', version: 1 }), 'other');
  assert.equal(hostReplyOutcome({ reply: 'probe' }), 'other');
  assert.equal(hostReplyOutcome({ event: 'task' }), 'ignore');
  assert.equal(hostReplyOutcome(null), 'invalid');
  assert.equal(hostReplyOutcome('ok'), 'invalid');
  assert.equal(hostReplyOutcome({ reply: 'bogus' }), 'invalid');

  assert.equal(shouldCancelBrowserDownload('accept'), true);
  for (const other of ['decline', 'error', 'timeout', 'disconnect', 'ignore', 'invalid', 'other', undefined]) {
    assert.equal(shouldCancelBrowserDownload(other), false, String(other));
  }
});

test('flow: accept cancels; decline, error, timeout, disconnect never cancel', async () => {
  for (const [outcome, expected] of [
    ['accept', true],
    ['decline', false],
    ['error', false],
    ['timeout', false],
    ['disconnect', false],
    ['invalid', false],
  ]) {
    const { io: fake, calls } = io({ send: async () => outcome });
    const result = await runCapture(goodItem, ctx, fake);
    assert.equal(result.canceled, expected, outcome);
    assert.equal(result.taken, expected, outcome);
    assert.deepEqual(calls.cancelled, expected ? [7] : [], outcome);
  }
});

test('flow: send throwing or with no enrich/cancel callback never cancels', async () => {
  const sent = [];
  const result = await runCapture(goodItem, ctx, {
    send: async (c) => {
      sent.push(c);
      throw new Error('host gone');
    },
    cancel: async () => assert.fail('must not cancel after send threw'),
  });
  assert.equal(result.canceled, false);
  assert.equal(result.taken, false);
  assert.equal(sent.length, 1);
  // enrich throwing is tolerated and the capture still goes out with the context it had
  const { io: fake, calls } = io({ enrich: async () => { throw new Error('cookie store'); } });
  const second = await runCapture(goodItem, ctx, fake);
  assert.equal(second.canceled, true);
  assert.deepEqual(calls.cancelled, [7]);
  assert.equal(calls.sent[0].request.headers.some(([n]) => n === 'Cookie'), true);
  // without any cookie in context, the header is simply absent
  const bare = io({ enrich: async () => { throw new Error('x'); } });
  await runCapture(goodItem, { referrer: 'https://site.test/' }, bare.io);
  assert.equal(bare.calls.sent[0].request.headers.some(([n]) => n === 'Cookie'), false);
});

test('flow: skipped items never reach the host or cancel', async () => {
  for (const item of [
    { ...goodItem, url: 'blob:https://site.test/1' },
    { ...goodItem, url: 'data:application/pdf;base64,AAAA' },
    { ...goodItem, byExtensionId: 'self' },
    { ...goodItem, method: 'POST' },
  ]) {
    const { io: fake, calls } = io();
    const result = await runCapture(item, ctx, fake);
    assert.equal(result.taken, false);
    assert.equal(result.canceled, false);
    assert.equal(calls.sent.length, 0);
    assert.deepEqual(calls.cancelled, []);
  }
});

test('flow: conditions discovered during enrich (Alt, POST, incognito) abort before sending', async () => {
  for (const extra of [{ altHeld: true }, { postRequest: true }, { incognito: true }]) {
    const { io: fake, calls } = io({ enrich: async () => extra });
    const result = await runCapture(goodItem, ctx, fake);
    assert.equal(result.canceled, false);
    assert.equal(calls.sent.length, 0);
    assert.deepEqual(calls.cancelled, []);
  }
});

test('flow: cancel failing still reports the capture as handed over', async () => {
  const { io: fake } = io({
    send: async () => 'accept',
    cancel: async () => { throw new Error('download already gone'); },
  });
  const result = await runCapture(goodItem, ctx, fake);
  assert.equal(result.taken, true);
  assert.equal(result.canceled, false);
});

test('constants: host name, protocol version, 3 s timeout', () => {
  assert.equal(HOST_NAME, 'com.wazixuan.sluice');
  assert.equal(PROTOCOL_VERSION, 1);
  assert.equal(CAPTURE_TIMEOUT_MS, 3000);
});

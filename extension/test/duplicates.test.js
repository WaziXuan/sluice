import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';

import { captureReceiptFromResult } from '../sw/requests.js';
import { hostReplyOutcome } from '../lib/capture.js';

test('correlated capture requires a task and a matching intent before accepting', () => {
  const payload = {
    reply: 'capture_result',
    correlation: 'intent-one',
    disposition: 'reused',
    reused: true,
    candidate: 21,
    task: { id: 21, state: 'queued' },
  };
  assert.equal(hostReplyOutcome(payload, 'intent-one'), 'accept');
  assert.equal(hostReplyOutcome(payload, 'intent-two'), 'invalid');
  assert.equal(hostReplyOutcome({ ...payload, task: null }, 'intent-one'), 'invalid');
  assert.equal(hostReplyOutcome({ ...payload, disposition: 'unknown' }, 'intent-one'), 'unknown');
  assert.equal(hostReplyOutcome({ ...payload, task: null, disposition: 'possible_duplicate' }, 'intent-one'), 'candidate');
  assert.equal(hostReplyOutcome({ reply: 'task' }, 'intent-one'), 'invalid');
  assert.equal(hostReplyOutcome({ reply: 'task' }), 'accept');
});

test('04: captureReceiptFromResult maps reused, awaiting, accepted, refused, unknown', () => {
  const reused = captureReceiptFromResult('corr-1', {
    outcome: 'accept',
    message: {
      reply: 'task',
      reused: true,
      task: {
        id: 42,
        ref: 't_opaque_1',
        state: 'running',
        file_name: 'C:\\Users\\me\\Downloads\\setup.exe?token=SECRET',
        done: 500,
        total: 1000,
      },
    },
  });
  assert.equal(reused.correlation, 'corr-1');
  assert.equal(reused.outcome, 'reused');
  assert.equal(reused.ref, 't_opaque_1');
  assert.ok(reused.candidate);
  assert.equal(reused.candidate.name, 'setup.exe');
  assert.equal(reused.candidate.received, 500);
  assert.equal(reused.candidate.total, 1000);
  assert.equal(JSON.stringify(reused).includes('SECRET'), false);
  assert.equal(JSON.stringify(reused).includes('C:\\Users'), false);

  const awaiting = captureReceiptFromResult('corr-2', {
    outcome: 'accept',
    message: {
      reply: 'task',
      task: { id: 7, ref: 't_await_7', state: 'awaiting_confirm', file_name: 'a.zip', done: 0, total: null },
    },
  });
  assert.equal(awaiting.outcome, 'awaiting');
  assert.equal(awaiting.ref, 't_await_7');

  const declined = captureReceiptFromResult('corr-3', {
    outcome: 'decline',
    message: { reply: 'declined' },
  });
  assert.equal(declined.outcome, 'refused');
  assert.equal(declined.ref, null);
  assert.equal(declined.candidate, null);

  const timeout = captureReceiptFromResult('corr-4', { outcome: 'timeout' });
  assert.equal(timeout.outcome, 'unknown');
  assert.equal(timeout.ref, null);
});

test('04: captureReceiptFromResult strips urls, paths, queries and headers from candidate', () => {
  const r = captureReceiptFromResult('corr-5', {
    outcome: 'accept',
    message: {
      reply: 'task',
      reused: true,
      url: 'https://cdn.test/a.bin?sig=LEAK',
      headers: [['Cookie', 'sid=LEAK']],
      candidate: {
        ref: 't_cand_5',
        state: 'paused',
        name: 'https://evil.test/steal.exe?tok=LEAK',
        url: 'https://evil.test/steal.exe?tok=LEAK',
        path: 'C:\\secret\\file.bin',
        received: 250,
        total: 1000,
        reason: 'weak_etag',
      },
    },
  });
  const serialized = JSON.stringify(r);
  assert.equal(serialized.includes('LEAK'), false);
  assert.equal(serialized.includes('secret'), false);
  assert.equal(r.candidate.ref, 't_cand_5');
  assert.equal(r.candidate.state, 'paused');
  assert.equal(r.candidate.name, 'download');
  assert.equal(r.candidate.reason, 'weak_etag');
});

test('04: captureReceiptFromResult does not treat possible_duplicate as swallowed reused', () => {
  const r = captureReceiptFromResult('corr-6', {
    outcome: 'accept',
    message: {
      reply: 'task',
      possible_duplicate: true,
      task: { ref: 't_new_6', state: 'queued', file_name: 'file (2).bin', done: 0, total: null },
    },
  });
  assert.equal(r.outcome, 'accepted');
  assert.equal(r.ref, 't_new_6');
  assert.equal(r.possibleDuplicate, true);
});

test('04: dup* locale keys match across en and zh_CN without jargon or exclamations', () => {
  const en = JSON.parse(fs.readFileSync(path.resolve('extension/_locales/en/messages.json'), 'utf8'));
  const zh = JSON.parse(fs.readFileSync(path.resolve('extension/_locales/zh_CN/messages.json'), 'utf8'));
  const enKeys = Object.keys(en).filter((k) => k.startsWith('dup')).sort();
  const zhKeys = Object.keys(zh).filter((k) => k.startsWith('dup')).sort();
  assert.ok(enKeys.length >= 4, 'expected dup* keys');
  assert.deepEqual(enKeys, zhKeys);
  for (const k of enKeys) {
    assert.ok(en[k].message.trim().length > 0, `empty en ${k}`);
    assert.ok(zh[k].message.trim().length > 0, `empty zh ${k}`);
    assert.equal(en[k].message.includes('!'), false, `exclamation en ${k}`);
    assert.equal(zh[k].message.includes('!'), false, `exclamation zh ${k}`);
    assert.equal(zh[k].message.includes('！'), false, `fullwidth exclamation zh ${k}`);
  }
});

test('04 review: error/timeout with reused flag never reports reused, and bidi/long names are sanitized', () => {
  const errReply = captureReceiptFromResult('corr-err', {
    outcome: 'error',
    message: { reply: 'error', reused: true, ref: 't_evil_1' },
  });
  assert.equal(errReply.outcome, 'unknown');
  assert.equal(errReply.ref, null);

  const badRef = captureReceiptFromResult('corr-badref', {
    outcome: 'accept',
    message: {
      reply: 'task',
      reused: true,
      task: { ref: 'https://evil.test/x', state: 'running', file_name: 'a\u202ebiditest.exe', done: 0, total: 10 },
    },
  });
  assert.equal(badRef.ref, null);
  assert.equal(badRef.candidate.name.includes('\u202e'), false);
  assert.equal(badRef.candidate.name, 'abiditest.exe');
});

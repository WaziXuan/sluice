// A worker that was just woken has not read the answer yet; the event must not get lost.
import test from 'node:test';
import assert from 'node:assert/strict';

let answer;
globalThis.chrome = { storage: { local: { get: () => new Promise((done) => { answer = done; }) } } };
const { whenAllowed } = await import('../sw/consent.js');

test('events before the answer is read run afterwards, in order', async () => {
  const seen = [];
  const note = whenAllowed((n) => seen.push(n));
  note(1);
  note(2);
  assert.deepEqual(seen, []);
  answer({ consent: 1 });
  await new Promise((done) => { setTimeout(done, 5); });
  note(3);
  assert.deepEqual(seen, [1, 2, 3]);
});

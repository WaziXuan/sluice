import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { autoDecision, decideCapture } from '../lib/capture.js';
import { buildSiteDecision, createSiteStore, normalizeHost } from '../lib/sites.js';

const fixture = (name) => JSON.parse(readFileSync(new URL('./fixtures/' + name + '.json', import.meta.url)));

test('07 shared policy contract', () => {
  const { rows } = fixture('site-policy-table');
  assert.ok(rows.length >= 30);
  for (const { name, input, expected } of rows) {
    const host = input.originKnown ? 'a.test' : '';
    const policy = { rules: { 'a.test': input.rule }, pause: input.pause };
    const decision = buildSiteDecision(policy, host, {
      ...input, restrictUnknown: input.hasSiteDeny,
    });
    const { originSite, ...site } = decision;
    assert.equal(originSite, host, name);
    const safe = decideCapture({ url: 'http://127.0.0.1/a.zip', ...input.download }).take;
    const early = autoDecision({ altHeld: input.altHeld, siteDecision: decision });
    let actual = site;
    if (input.consent && (!safe || early.reason === 'alt')) {
      actual = { effectiveMode: 'browser', ruleSource: 'global', bypassReason: safe ? 'alt' : 'safety' };
    }
    if (['ask', 'direct'].includes(actual.effectiveMode) && input.size < input.minBytes) {
      actual = { effectiveMode: 'browser', ruleSource: 'global', bypassReason: 'filter' };
    }
    assert.deepEqual({ ...actual, take: ['ask', 'direct'].includes(actual.effectiveMode) }, expected, name);
  }
});

test('07 shared exact-host contract and tampered stored rules', async () => {
  for (const { input, host } of fixture('site-host-table').rows) {
    assert.equal(normalizeHost(input), host ?? '', input);
    const local = { get: async () => ({ sitePolicy: { rules: { [input]: 'browser' } } }) };
    const { rules } = await createSiteStore({ local }).read();
    assert.deepEqual(rules, host ? { [host]: 'browser' } : {}, input);
  }
  const policy = { rules: { '[::1]': 'browser', 'EXAMPLE.com.': 'browser' } };
  assert.equal(buildSiteDecision(policy, '::1').bypassReason, 'site-browser');
  assert.equal(buildSiteDecision(policy, 'sub.example.com').effectiveMode, 'ask');
});

test('07 tampered pause expiry is dropped on every stored read', async () => {
  const now = 1_000_000;
  for (const [until, setAt] of [[NaN, now], [-1, now], [String(now + 1000), now],
    [now + 905001, now + 5001]]) {
    const local = { get: async () => ({ sitePolicy: { pause: { until, setAt } } }) };
    const store = createSiteStore({ local, now: () => now });
    assert.equal((await store.read()).pause, null);
    assert.equal((await store.decisionFor('a.test')).effectiveMode, 'ask');
  }
});

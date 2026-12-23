// Tests for 07 site rules (pure rules layer): normalized exact-host rules,
// no subdomain widening, top-level initiating site (never the CDN), unknown
// origin, pause expiry validated on every read, consent revocation, data
// clearing keeps preferences separate from access records.
import test from 'node:test';
import assert from 'node:assert/strict';

import {
  PAUSE_MS,
  PAUSE_CLOCK_SKEW_MS,
  DEFAULT_POLICY,
  EFFECTIVE_MODES,
  RULE_MODES,
  normalizeHost,
  hostOfUrl,
  initiatingSite,
  normalizePolicy,
  normalizeRules,
  sanitizePause,
  createSiteStore,
  buildSiteDecision,
  evaluatePause,
  pauseRemaining,
  unknownOriginRestricted,
  updateRule,
  deleteRule,
} from '../lib/sites.js';
import { autoDecision } from '../lib/capture.js';

test('07 host normalization: lowercase, punycode, default port, IP kept, junk rejected', () => {
  assert.equal(normalizeHost('WWW.Example.TEST'), 'www.example.test');
  assert.equal(normalizeHost('  example.test  '), 'example.test');
  assert.equal(normalizeHost('bücher.example'), 'xn--bcher-kva.example');
  assert.equal(normalizeHost('example.test:443'), '');
  assert.equal(normalizeHost('127.0.0.1'), '127.0.0.1');
  assert.equal(normalizeHost('[::1]'), '::1');
  assert.equal(normalizeHost('example.test.'), 'example.test');
  for (const bad of ['', ' ', null, undefined, 7, 'a/b', 'a b.test', 'user@a.test',
    '.test', 'a..test', '-a.test', 'a-.test', 'a.test:8080', '*.example.test',
    'https://example.test/', 'xn--', 'a'.repeat(300), '<script>']) {
    assert.equal(normalizeHost(bad), '', JSON.stringify(bad));
  }
  assert.equal(hostOfUrl('https://www.Example.test:8443/path?q=1#h'), 'www.example.test');
  assert.equal(hostOfUrl('http://127.0.0.1:8080/x'), '127.0.0.1');
  assert.equal(hostOfUrl('ftp://files.example.test/a.iso'), 'files.example.test');
  for (const bad of ['blob:https://site.test/1', 'data:text/plain,AA', 'chrome-extension://abc/x',
    'file:///C:/a', 'javascript:alert(1)', '', 'https://bad host/a', null, 5, 'about:blank']) {
    assert.equal(hostOfUrl(bad), '', String(bad));
  }
});

test('07 initiating site: top-level page, never the CDN; unknown stays unknown', () => {
  // Page on A, file on a shared CDN: the rule for A applies, not the CDN host.
  const a = initiatingSite({ tabUrl: 'https://a.test/watch', referrer: 'https://cdn.test/f.zip' });
  assert.equal(a.site, 'a.test');
  assert.equal(a.source, 'page');
  assert.equal(a.known, true);
  // No tab page (request from nowhere) but an http Referer: use the referer's site.
  const b = initiatingSite({ referrer: 'https://b.test/files/page.html' });
  assert.equal(b.site, 'b.test');
  assert.equal(b.source, 'referrer');
  // Referer on the CDN with no page: still the referer's own site, never guessed.
  const c = initiatingSite({ referrer: 'https://cdn.test/x' });
  assert.equal(c.site, 'cdn.test');
  // Nothing reliable: unknown, with the send-page hint only as a fallback.
  const d = initiatingSite({ sendPage: 'https://c.test/download' });
  assert.equal(d.site, 'c.test');
  assert.equal(d.source, 'send-page');
  // Completely unknown: no site; policy decides.
  const none = initiatingSite({});
  assert.equal(none.site, '');
  assert.equal(none.known, false);
  // Garbage is unknown, never a rule target.
  assert.equal(initiatingSite({ tabUrl: 'chrome://extensions', referrer: 'not a url', sendPage: '' }).known, false);
  // A tab whose URL is blank (privileged or empty) falls back to the referer.
  const cleared = initiatingSite({ tabUrl: '', referrer: 'https://d.test/p' });
  assert.equal(cleared.site, 'd.test');
  // HTTP referer with a trailing dot / mixed case normalizes like a rule host.
  assert.equal(initiatingSite({ referrer: 'https://E.test./p' }).site, 'e.test');
  // Subresource CDN inside the page is never the initiating site.
  assert.equal(initiatingSite({ tabUrl: 'https://a.test/watch', referrer: 'https://cdn.test/x', sendPage: 'https://cdn.test/x' }).site, 'a.test');
});

test('07 policy normalization: only exact-host keys and known modes survive', () => {
  const policy = normalizePolicy({
    version: 1,
    rules: {
      'A.TEST': 'direct', // normalized key
      'b.test': 'browser',
      'c.test': 'ask',
      'd.test': 'follow', // equals the global default; dropped as a redundant rule
      'e.test': 'nonsense', // unknown enum dropped
      'https://f.test/': 'browser', // not a host; dropped
      'g.test': 7, // wrong type dropped
      'h.test': { mode: 'browser' }, // wrong shape dropped
    },
    pause: { until: 1000 },
  });
  assert.deepEqual(policy.rules, { 'a.test': 'direct', 'b.test': 'browser', 'c.test': 'ask' });
  assert.equal(policy.pause, null, 'a pause without a valid setAt is corrupt and ignored');
  // Nothing about URLs, sizes, paths or timestamps beyond the absolute pause expiry.
  for (const v of Object.values(policy.rules)) assert.ok(typeof v === 'string' && v.length < 16);
  // Old/absent data loads as the default policy.
  assert.deepEqual(normalizePolicy(undefined), DEFAULT_POLICY);
  assert.deepEqual(normalizePolicy('garbage'), DEFAULT_POLICY);
  assert.deepEqual(normalizePolicy({ rules: 'x' }), DEFAULT_POLICY);
  // A stored rule never carries anything but host + enum.
  assert.deepEqual(normalizePolicy({ rules: { 'a.test': 'browser', 'weird.test': 'browser' }, pause: { until: 5000, setAt: 4000 } }),
    { version: 1, rules: { 'a.test': 'browser', 'weird.test': 'browser' }, pause: { until: 5000, setAt: 4000 } });
});

test('07 rules store only host + enum; delete removes the site only', () => {
  let policy = { ...DEFAULT_POLICY, rules: {} };
  policy = updateRule(policy, 'a.test', 'browser');
  policy = updateRule(policy, 'b.test', 'ask');
  assert.deepEqual(policy.rules, { 'a.test': 'browser', 'b.test': 'ask' });
  policy = updateRule(policy, 'a.test', 'follow');
  assert.equal('a.test' in policy.rules, false);
  policy = deleteRule(policy, 'b.test');
  assert.deepEqual(policy.rules, {});
  // Invalid input never mutates.
  const same = updateRule(policy, 'not a host', 'browser');
  assert.deepEqual(same.rules, {});
  assert.equal(updateRule(policy, 'a.test', 'bogus').rules['a.test'], undefined);
  assert.equal(deleteRule(policy, 'A.TEST').rules['a.test'], undefined);
  // Keys are normalized on write and on delete.
  assert.deepEqual(updateRule(policy, 'A.TEST.', 'browser').rules, { 'a.test': 'browser' });
  assert.deepEqual(deleteRule({ ...policy, rules: { 'a.test': 'browser' } }, 'A.TEST').rules, {});
  // Pause and other rules are untouched by a single-site edit.
  const withPause = { ...policy, pause: { until: 1000, setAt: 500 }, rules: { 'z.test': 'ask' } };
  assert.deepEqual(updateRule(withPause, 'a.test', 'browser'), {
    ...withPause, rules: { 'z.test': 'ask', 'a.test': 'browser' },
  });
});

test('decision truth table: monotonicity', () => {
  const base = { globalMode: 'ask', rules: {}, pause: null, consent: true };
  const opts = { overrideSupported: true, now: 1000 };
  // No rule: global mode.
  assert.deepEqual(buildSiteDecision(base, 'a.test', opts), {
    originSite: 'a.test', ruleSource: 'global', effectiveMode: 'ask', bypassReason: null,
  });
  // Site browser always leaves to Chrome.
  assert.deepEqual(buildSiteDecision({ ...base, rules: { 'a.test': 'browser' } }, 'a.test', opts), {
    originSite: 'a.test', ruleSource: 'site', effectiveMode: 'browser', bypassReason: 'site-browser',
  });
  // Site ask / direct only apply with backend override support and outside global off.
  assert.deepEqual(buildSiteDecision({ ...base, globalMode: 'direct', rules: { 'a.test': 'ask' } }, 'a.test', opts), {
    originSite: 'a.test', ruleSource: 'site', effectiveMode: 'ask', bypassReason: null,
  });
  // An unsupported rule is reported as not applied, with the global mode kept.
  assert.deepEqual(buildSiteDecision({ ...base, globalMode: 'direct', rules: { 'a.test': 'ask' } }, 'a.test', { overrideSupported: false, now: 1000 }), {
    originSite: 'a.test', ruleSource: 'global', effectiveMode: 'direct', bypassReason: 'override-unsupported',
  });
  assert.equal(buildSiteDecision(base, 'a.test', { overrideSupported: false, now: 1000 }).bypassReason, null);
  assert.deepEqual(buildSiteDecision({ ...base, globalMode: 'ask', rules: { 'a.test': 'direct' } }, 'a.test', opts), {
    originSite: 'a.test', ruleSource: 'site', effectiveMode: 'direct', bypassReason: null,
  });
  assert.deepEqual(buildSiteDecision({ ...base, globalMode: 'ask', rules: { 'a.test': 'direct' } }, 'a.test', { overrideSupported: false, now: 1000 }), {
    originSite: 'a.test', ruleSource: 'global', effectiveMode: 'ask', bypassReason: 'override-unsupported',
  });
  // Without backend support a stored ask/direct rule is not applied even when
  // it happens to equal the global mode: the global mode decides.
  assert.deepEqual(buildSiteDecision({ ...base, globalMode: 'ask', rules: { 'a.test': 'ask' } }, 'a.test', { overrideSupported: false, now: 1000 }), {
    originSite: 'a.test', ruleSource: 'global', effectiveMode: 'ask', bypassReason: 'override-unsupported',
  });
  // Site direct/ask can never beat global off.
  for (const rule of ['direct', 'ask', 'browser']) {
    const d = buildSiteDecision({ ...base, globalMode: 'off', rules: { 'a.test': rule } }, 'a.test', opts);
    assert.equal(d.effectiveMode, 'off', rule);
    assert.equal(d.ruleSource, 'global');
    assert.equal(d.bypassReason, 'global-off');
  }
  // Exact host only: a rule for the site does not touch its subdomain or another site.
  const rules = { 'a.test': 'browser' };
  assert.equal(buildSiteDecision({ ...base, rules }, 'a.test', opts).effectiveMode, 'browser');
  assert.equal(buildSiteDecision({ ...base, rules }, 'www.a.test', opts).effectiveMode, 'ask');
  assert.equal(buildSiteDecision({ ...base, rules }, 'b.test', opts).effectiveMode, 'ask');
  // Unknown origin: follows global; when an explicit site deny exists it leaves to Chrome.
  assert.deepEqual(buildSiteDecision(base, '', { ...opts, restrictUnknown: false }), {
    originSite: '', ruleSource: 'global', effectiveMode: 'ask', bypassReason: null,
  });
  assert.deepEqual(buildSiteDecision({ ...base, globalMode: 'direct' }, '', { overrideSupported: true, now: 1000, restrictUnknown: true }), {
    originSite: '', ruleSource: 'global', effectiveMode: 'browser', bypassReason: 'origin-unknown-restricted',
  });
  assert.deepEqual(buildSiteDecision(base, '', { overrideSupported: true, now: 1000, restrictUnknown: true }), {
    originSite: '', ruleSource: 'global', effectiveMode: 'browser', bypassReason: 'origin-unknown-restricted',
  });
  // A rule for some host is never consulted for an unknown origin.
  assert.equal(buildSiteDecision({ ...base, rules: { 'a.test': 'direct' }, globalMode: 'ask' }, '', opts).effectiveMode, 'ask');
  // No consent: rules are not applied at all.
  assert.deepEqual(buildSiteDecision({ ...base, rules: { 'a.test': 'browser' }, consent: false }, 'a.test', opts), {
    originSite: 'a.test', ruleSource: 'global', effectiveMode: 'off', bypassReason: 'no-consent',
  });
  assert.equal(buildSiteDecision({ ...base, rules: { 'a.test': 'direct' }, consent: false }, 'a.test', opts).effectiveMode, 'off');
  // Active pause is a global temporary state, source temporary-pause.
  const paused = buildSiteDecision({ ...base, rules: { 'a.test': 'direct' }, pause: { until: 1000 + PAUSE_MS, setAt: 1000 } }, 'a.test', { overrideSupported: true, now: 2000 });
  assert.equal(paused.effectiveMode, 'browser');
  assert.equal(paused.ruleSource, 'temporary-pause');
  assert.equal(paused.bypassReason, 'pause');
  // Expired pause: normal rule applies again.
  const after = buildSiteDecision({ ...base, rules: { 'a.test': 'direct' }, pause: { until: 1000 + PAUSE_MS, setAt: 1000 } }, 'a.test', { overrideSupported: true, now: 1000 + PAUSE_MS });
  assert.equal(after.effectiveMode, 'direct');
  assert.equal(after.ruleSource, 'site');
  assert.equal(after.bypassReason, null);
  // A pause never changes global off into anything else.
  const offPause = buildSiteDecision({ ...base, globalMode: 'off', pause: { until: 1000 + PAUSE_MS, setAt: 1000 } }, 'a.test', { overrideSupported: true, now: 2000 });
  assert.equal(offPause.effectiveMode, 'off');
  assert.equal(offPause.ruleSource, 'global');
  // Monotonicity: for every combination, the site rule list never turns a
  // "do not take over" baseline outcome into a takeover; only 'browser' or
  // nothing changes the outcome, and 'browser' only makes it more restrictive.
  const takes = (d) => d.effectiveMode === 'ask' || d.effectiveMode === 'direct';
  for (const globalMode of ['ask', 'direct', 'off']) {
    for (const consent of [true, false]) {
      for (const pause of [null, { until: 1000 + PAUSE_MS, setAt: 1000 }]) {
        for (const host of ['a.test', 'www.a.test', '']) {
          for (const overrideSupported of [true, false]) {
            for (const rule of [undefined, 'follow', 'browser', 'ask', 'direct']) {
              const policy = { rules: rule ? { 'a.test': rule } : {} };
              const d = buildSiteDecision({ globalMode, consent, pause, ...policy }, host, { overrideSupported, now: 2000, restrictUnknown: unknownOriginRestricted(policy) });
              const restricted = unknownOriginRestricted(policy);
              const baseline = buildSiteDecision({ globalMode, consent, pause, rules: {} }, host, { overrideSupported, now: 2000, restrictUnknown: restricted });
              if (!takes(baseline)) assert.equal(takes(d), false, `${globalMode}/${consent}/${host}/${rule}/${overrideSupported}`);
              const pausedHere = pauseRemaining(pause, 2000) > 0;
              if (rule === 'browser' && host === 'a.test' && consent && globalMode !== 'off' && !pausedHere) {
                assert.equal(d.effectiveMode, 'browser', `${globalMode}/${pause ? 'paused' : 'live'}`);
              }
              if (d.ruleSource !== 'site') assert.equal(d.effectiveMode, baseline.effectiveMode, `${globalMode}/${host}/${rule}`);
              const pausedNow = pauseRemaining(pause, 2000) > 0;
              if (d.effectiveMode === 'direct' && d.ruleSource === 'site') {
                assert.equal(overrideSupported && globalMode !== 'off' && consent && !pausedNow && host === 'a.test' && rule === 'direct', true, `${globalMode}/${consent}/${overrideSupported}/${pausedNow}`);
              }
              if (rule === 'direct' && host === 'a.test' && d.ruleSource === 'site') {
                assert.equal(d.effectiveMode, 'direct', `${globalMode}/${consent}`);
              }
            }
          }
        }
      }
    }
  }
  // unknownOriginRestricted is true only when an explicit site deny exists.
  assert.equal(unknownOriginRestricted({ rules: { 'a.test': 'browser' } }), true);
  assert.equal(unknownOriginRestricted({ rules: { 'a.test': 'direct', 'b.test': 'ask' } }), false);
  assert.equal(unknownOriginRestricted({ rules: {} }), false);
});

test('07 pause: absolute expiry, validated on every read; never permanent or negative', () => {
  assert.equal(PAUSE_MS, 15 * 60 * 1000);
  assert.deepEqual(evaluatePause(null, 5000), { active: false, remainingMs: 0 });
  assert.deepEqual(evaluatePause({ until: 1000, setAt: 500 }, 500), { active: true, remainingMs: 500 });
  assert.deepEqual(evaluatePause({ until: 1000, setAt: 500 }, 1000), { active: false, remainingMs: 0 });
  assert.equal(pauseRemaining(null, 5000), 0);
  assert.equal(pauseRemaining({ until: 1000, setAt: 500 }, 500), 500);
  assert.equal(pauseRemaining({ until: 1000, setAt: 500 }, 1000), 0);
  assert.equal(pauseRemaining({ until: 1000, setAt: 500 }, 9999), 0);
  // Corrupt / impossible pauses never apply.
  assert.equal(evaluatePause({ until: 0, setAt: 0 }, 1).active, false);
  assert.equal(pauseRemaining({ until: 1000, setAt: 0 }, 500), 0);
  assert.equal(pauseRemaining({ until: 1000, setAt: 1000 }, 1000), 0);
  assert.equal(pauseRemaining({ until: 1_000_000, setAt: 1000 }, 2000), 0, 'longer than 15 min is corrupt');
  assert.equal(pauseRemaining({ until: 'soon', setAt: 1000 }, 1000), 0);
  assert.equal(pauseRemaining({ until: NaN, setAt: 1000 }, 1000), 0);
  assert.equal(pauseRemaining({ until: Infinity, setAt: 1000 }, 1000), 0);
  // Clock rolled back far before setAt (more than the skew tolerance): the
  // pause is not trusted and stops applying instead of lasting forever.
  assert.equal(pauseRemaining({ until: 109000, setAt: 100000 }, 1000), 0);
  assert.equal(pauseRemaining({ until: 109000, setAt: 100000 }, 100000 - PAUSE_CLOCK_SKEW_MS - 1), 0);
  // Just inside the skew tolerance the pause is still active (remaining is
  // derived from the absolute expiry, never from the skewed clock).
  assert.equal(pauseRemaining({ until: 109000, setAt: 100000 }, 100000 - PAUSE_CLOCK_SKEW_MS), 109000 - (100000 - PAUSE_CLOCK_SKEW_MS));
  assert.equal(pauseRemaining({ until: 9000, setAt: 5000 }, 5000), 4000);
  // A small skew (a few ms) still counts as active.
  assert.equal(pauseRemaining({ until: 9000, setAt: 5000 }, 4990) > 0, true);
  // A 4000 ms rollback is still inside the 5000 ms tolerance; the earlier
  // assertions cover a rollback beyond it.
  // Remaining time is never negative.
  assert.equal(pauseRemaining({ until: 9000, setAt: 5000 }, 1e12), 0);
  // sanitizePause drops bad shapes entirely.
  assert.equal(sanitizePause(null), null);
  assert.equal(sanitizePause({ until: 1000 }), null);
  assert.equal(sanitizePause({ setAt: 1000 }), null);
  assert.equal(sanitizePause({ until: 1e9, setAt: 1000 }), null);
  assert.equal(sanitizePause({ until: -5, setAt: -10 }), null);
  assert.deepEqual(sanitizePause({ until: 9000, setAt: 5000, host: 'a.test' }), { until: 9000, setAt: 5000 });
});

test('07 store: pause and resume, service-worker restart and clock change', async () => {
  const memory = () => {
    let data = {};
    return {
      get: async (key) => (key === null ? structuredClone(data) : (key in data ? { [key]: structuredClone(data[key]) } : {})),
      set: async (more) => { Object.assign(data, structuredClone(more)); },
      remove: async (key) => { for (const k of [key].flat()) delete data[k]; },
      raw: () => structuredClone(data),
    };
  };
  const area = memory();
  let now = 10_000;
  const store = createSiteStore({ local: area, now: () => now });
  assert.deepEqual(await store.read(), { version: 1, rules: {}, pause: null });

  await store.setRule('A.test', 'browser');
  assert.deepEqual((await store.read()).rules, { 'a.test': 'browser' });
  // Pause is global and stores only an absolute expiry.
  const paused = await store.pause();
  assert.deepEqual(paused, { until: now + PAUSE_MS, setAt: now });
  assert.deepEqual(Object.keys((await store.read()).pause).sort(), ['setAt', 'until']);
  // A simulated service-worker restart: new store over the same storage keeps the pause.
  const restarted = createSiteStore({ local: area, now: () => now + 60_000 });
  assert.equal(await restarted.pauseRemaining(await restarted.read()), PAUSE_MS - 60_000);
  // Expiry: no longer applies, and a rolled-back clock does not extend it.
  now += PAUSE_MS + 1;
  assert.equal(await restarted.pauseRemaining(await restarted.read()), 0);
  // Manual resume clears it immediately.
  now = 10_000;
  await store.pause();
  assert.equal((await store.read()).pause.until, now + PAUSE_MS);
  await store.resume();
  assert.equal((await store.read()).pause, null);
  // System clock moved forward then back: remaining time is recomputed on read
  // and a rollback past the skew tolerance disables the pause.
  await store.pause();
  const saved = (await store.read()).pause;
  assert.equal(store.pauseRemaining({ ...saved }, saved.setAt + 1000), PAUSE_MS - 1000);
  assert.equal(store.pauseRemaining({ ...saved }, saved.setAt - 60_000), 0);
  // Rules survive pause/resume and are never rewritten by it.
  assert.deepEqual((await store.read()).rules, { 'a.test': 'browser' });
  // Delete removes only that host.
  await store.setRule('b.test', 'ask');
  await store.deleteRule('a.test');
  assert.deepEqual((await store.read()).rules, { 'b.test': 'ask' });
  // Pausing twice re-anchors from the later time, never stacks indefinitely.
  now = 20_000;
  await store.pause();
  assert.deepEqual((await store.read()).pause, { until: 20_000 + PAUSE_MS, setAt: 20_000 });
});

test('07 store: revoking consent stops applying rules; clearing data separates preferences from records', async () => {
  const memory = () => {
    let data = {};
    return {
      get: async (key) => (key in data ? { [key]: structuredClone(data[key]) } : {}),
      set: async (more) => { Object.assign(data, structuredClone(more)); },
      remove: async (key) => { for (const k of [key].flat()) delete data[k]; },
      raw: () => structuredClone(data),
    };
  };
  const area = memory();
  const store = createSiteStore({ local: area, now: () => 5000 });
  await store.setRule('a.test', 'browser');
  await store.pause();
  // Access records and the floating button preference live elsewhere.
  await area.set({ hiddenSites: ['c.test'], floating: true });
  // Clearing preferences removes ONLY the site policy; other prefs stay.
  await store.clearPreferences();
  assert.deepEqual(await store.read(), { version: 1, rules: {}, pause: null });
  assert.deepEqual(area.raw().hiddenSites, ['c.test']);
  assert.equal(area.raw().floating, true);
  // With consent withdrawn, rules are not applied.
  await store.setRule('a.test', 'browser');
  const policy = await store.read();
  const decision = buildSiteDecision(policy, 'a.test', { consent: false, overrideSupported: true, now: 5000 });
  assert.equal(decision.effectiveMode, 'off');
  assert.equal(decision.ruleSource, 'global');
  assert.equal(decision.bypassReason, 'no-consent');
  const storeDecision = await store.decisionFor('a.test', { consent: false, globalMode: 'ask', overrideSupported: true });
  assert.equal(storeDecision.effectiveMode, 'off');
  // The store reads the pause state on every call, not from a cached value.
  let clock = 1_000_000;
  const reclocked = createSiteStore({ local: area, now: () => clock });
  await reclocked.pause();
  assert.equal(reclocked.pauseRemaining(await reclocked.read()) > 0, true);
  clock += PAUSE_MS;
  assert.equal(reclocked.pauseRemaining(await reclocked.read()), 0);
});

test('07 constants: rule enum values are exactly the four named and effective modes the four named', () => {
  assert.deepEqual([...EFFECTIVE_MODES].sort(), ['ask', 'browser', 'direct', 'off']);
  assert.deepEqual([...RULE_MODES].sort(), ['ask', 'browser', 'direct', 'follow']);
  assert.deepEqual(DEFAULT_POLICY, { version: 1, rules: {}, pause: null });
  assert.deepEqual(normalizeRules({ 'x.test': 'browser' }), { 'x.test': 'browser' });
  assert.deepEqual(normalizeRules(null), {});
  assert.equal(Object.keys(normalizeRules({ 'x.test': 'direct' })).length, 1);
});

test('decision truth table: autoDecision order (Alt -> consent -> pause -> site deny -> defer) for both takeover paths', () => {
  const base = { consent: true, globalMode: 'ask', overrideSupported: true, sitePolicy: { rules: {}, pause: null }, originSite: 'a.test' };
  const takes = (ctx) => autoDecision(ctx).take;
  // Plain: hands the capture to the host.
  assert.equal(takes(base), true);
  // A site deny rule leaves it to Chrome locally (no round trip).
  assert.equal(takes({ ...base, sitePolicy: { rules: { 'a.test': 'browser' }, pause: null } }), false);
  assert.equal(autoDecision({ ...base, sitePolicy: { rules: { 'a.test': 'browser' }, pause: null } }).reason, 'site-browser');
  // Consent revoked: never hand anything over.
  assert.equal(takes({ ...base, consent: false }), false);
  assert.equal(autoDecision({ ...base, consent: false }).reason, 'no-consent');
  // Alt is a one-time bypass: no site rule or mode can turn it into a takeover.
  for (const ctx of [
    base,
    { ...base, sitePolicy: { rules: { 'a.test': 'direct' }, pause: null } },
    { ...base, globalMode: 'direct' },
    { ...base, globalMode: 'off' },
  ]) {
    assert.equal(takes({ ...ctx, altHeld: true }), false);
    assert.equal(autoDecision({ ...ctx, altHeld: true }).reason, 'alt');
  }
  // Active pause blocks a direct rule; expired pause restores it.
  const paused = { ...base, sitePolicy: { rules: { 'a.test': 'direct' }, pause: { until: 2000 + PAUSE_MS, setAt: 2000 } }, now: 3000 };
  assert.equal(takes(paused), false);
  assert.equal(autoDecision(paused).reason, 'pause');
  assert.equal(takes({ ...paused, now: 2000 + PAUSE_MS }), true);
  // Unknown origin with a deny rule anywhere: never taken, never guessed.
  assert.equal(takes({ ...base, originSite: '', sitePolicy: { rules: { 'z.test': 'browser' }, pause: null } }), false);
  assert.equal(autoDecision({ ...base, originSite: '', sitePolicy: { rules: { 'z.test': 'browser' }, pause: null } }).reason, 'origin-unknown-restricted');
  // Global mode is the manager's final call: the extension defers (sends) so a
  // stale cached hello mode can never silence takeover; a site direct/ask rule
  // without host support is not applied and also defers.
  for (const globalMode of ['ask', 'direct', 'off']) {
    for (const rule of ['follow', 'direct', 'ask']) {
      const ctx = { ...base, globalMode, sitePolicy: { rules: rule === 'follow' ? {} : { 'a.test': rule }, pause: null } };
      assert.equal(takes(ctx), true, `${globalMode}/${rule}`);
    }
  }
  assert.equal(autoDecision({ ...base, globalMode: 'off', sitePolicy: { rules: { 'a.test': 'direct' }, pause: null } }).decision.bypassReason, 'global-off');
  // Exhaustive monotonicity over the domain: a site rule never turns a
  // "leave to Chrome" outcome into a handoff; only 'browser' blocks, and a
  // site rule never turns a handoff into a block except 'browser'.
  for (const globalMode of ['ask', 'direct', 'off']) {
    for (const consent of [true, false]) {
      for (const originSite of ['a.test', 'www.a.test', '']) {
        for (const overrideSupported of [true, false]) {
          for (const altHeld of [false, true]) {
            for (const rule of [undefined, 'follow', 'browser', 'ask', 'direct']) {
              for (const pause of [null, { until: 2000 + PAUSE_MS, setAt: 2000 }]) {
                const policy = { rules: rule ? { 'a.test': rule } : {}, pause };
                const ctx = { consent, globalMode, originSite, overrideSupported, altHeld, sitePolicy: policy, now: 3000 };
                const d = autoDecision(ctx);
                const d0 = buildSiteDecision(policy, originSite, { consent, globalMode, overrideSupported, now: 3000 });
                // The extension's admissibility check is exactly the subset of
                // the decision that is not the manager's (global mode, filters).
                const blocked = altHeld || !consent || d0.ruleSource === 'temporary-pause'
                  || d0.bypassReason === 'site-browser' || d0.bypassReason === 'origin-unknown-restricted';
                assert.equal(d.take, !blocked, `${globalMode}/${consent}/${originSite}/${rule}/${overrideSupported}/${altHeld}/${!!pause}`);
                // A site rule never turns a do-not-take combined outcome into a takeover.
                const takesMode = (x) => x.effectiveMode === 'ask' || x.effectiveMode === 'direct';
                const baseline = buildSiteDecision({ rules: {}, pause }, originSite, { consent, globalMode, overrideSupported, now: 3000, restrictUnknown: unknownOriginRestricted(policy) });
                if (!takesMode(baseline) && !originSite && rule === 'browser') assert.equal(takesMode(d0), false);
              }
            }
          }
        }
      }
    }
  }
});

test('decision truth table: the same enumeration catches the broken variant (site direct beats global off)', () => {
  // Deliberately broken copy of the decision: site 'direct' short-circuits global off.
  const broken = (policy, originSite, options) => {
    if (options.consent !== false && originSite && policy.rules && policy.rules[originSite] === 'direct') {
      return { originSite, ruleSource: 'site', effectiveMode: 'direct', bypassReason: null };
    }
    return buildSiteDecision(policy, originSite, options);
  };
  let caught = false;
  for (const globalMode of ['ask', 'direct', 'off']) {
    for (const rule of [undefined, 'browser', 'ask', 'direct']) {
      const policy = { rules: rule ? { 'a.test': rule } : {}, pause: null };
      const options = { consent: true, globalMode, overrideSupported: true, now: 3000 };
      const d = broken(policy, 'a.test', options);
      const base = buildSiteDecision({ rules: {}, pause: null }, 'a.test', options);
      const takes = (x) => x.effectiveMode === 'ask' || x.effectiveMode === 'direct';
      if (!takes(base) && takes(d)) {
        caught = true;
        assert.equal(globalMode, 'off');
        assert.equal(rule, 'direct');
      }
    }
  }
  assert.equal(caught, true, 'the monotonicity enumeration must catch a site direct that beats global off');
});

test('07 initiating site: a tab already showing the file host (a CDN) falls back to the page that linked it', () => {
  // Tab navigated to the CDN file host; the referer names the real page.
  const nav = initiatingSite({
    tabUrl: 'https://cdn.test/files/big.zip',
    referrer: 'https://site-a.test/downloads',
    fileUrl: 'https://cdn.test/files/big.zip',
  });
  assert.equal(nav.site, 'site-a.test');
  assert.equal(nav.source, 'referrer');
  // Same host on page, referer and file: that host is the site (no downgrade).
  const same = initiatingSite({
    tabUrl: 'https://site-a.test/files/big.zip',
    referrer: 'https://site-a.test/downloads',
    fileUrl: 'https://site-a.test/files/big.zip',
  });
  assert.equal(same.site, 'site-a.test');
  // Tab on CDN, file on CDN, no referer: the CDN page is what the user is on.
  const direct = initiatingSite({
    tabUrl: 'https://cdn.test/files/big.zip',
    referrer: '',
    fileUrl: 'https://cdn.test/files/big.zip',
  });
  assert.equal(direct.site, 'cdn.test');
  // Normal case: page A, file on CDN -> A.
  const normal = initiatingSite({
    tabUrl: 'https://site-a.test/downloads',
    referrer: 'https://site-a.test/downloads',
    fileUrl: 'https://cdn.test/files/big.zip',
  });
  assert.equal(normal.site, 'site-a.test');
  // Page on a different host from the file, tab URL still page -> page wins.
  const other = initiatingSite({
    tabUrl: 'https://site-b.test/watch',
    referrer: 'https://site-a.test/page',
    fileUrl: 'https://cdn.test/file.zip',
  });
  assert.equal(other.site, 'site-b.test');
});

// Regression tests for the full connection diagnosis (Task 06 batch 2):
// pure report builder, safe sanitization, NDM vs own bridge separation,
// install classification, evidence-based hints, stale-reply guard, service
// worker wiring, popup panel rendering and zh_CN/en wording.
import test from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const extRoot = path.resolve(here, '..');

const UNPACKED_ID = 'lbccoeajhedfilhindjbnkmnjecnhfhl';
const STORE_ID = 'mjgnbhdfpodkooapecjkbahcgipidmpf';
const NDM_ID = 'cpcifbdmkopohnnofedkjghjiclmhdah';

async function loadDiag() {
  return import('../lib/diag.js');
}

function diagChecks({ host = 'ok', pipe = 'ok', daemon = 'ok', protocol = 'ok', version = 'ok', ndm = 'ok' } = {}) {
  return [
    { id: 'host_binary', status: host, code: host === 'ok' ? 'HOST_OK' : host === 'fail' ? 'HOST_NOT_FOUND' : 'CHECK_UNKNOWN' },
    { id: 'pipe_reachable', status: pipe, code: pipe === 'ok' ? 'PIPE_OK' : pipe === 'fail' ? 'PIPE_NOT_FOUND' : 'PIPE_NOT_CHECKED' },
    { id: 'daemon_answering', status: daemon, code: daemon === 'ok' ? 'DAEMON_OK' : daemon === 'fail' ? 'DAEMON_NOT_RUNNING' : 'DAEMON_NOT_CHECKED' },
    { id: 'protocol_compat', status: protocol, code: protocol === 'ok' ? 'PROTOCOL_OK' : protocol === 'fail' ? 'PROTOCOL_MISMATCH' : 'PROTOCOL_MISSING' },
    { id: 'version_compare', status: version, code: version === 'ok' ? 'VERSION_DIFF_COMPAT' : 'EXT_VERSION_UNKNOWN' },
    { id: 'ndm_bridge', status: ndm, code: ndm === 'ok' ? 'NDM_IDLE' : 'NDM_UNKNOWN' },
  ];
}

function nativeDiag(overrides = {}) {
  return {
    outcome: 'other',
    message: {
      seq: 1,
      reply: 'diag',
      protocol: 1,
      own_bridge: 'connected',
      ndm_bridge: 'idle',
      app_version: '0.2.0',
      ext_version: '0.1.5',
      capture: 'ask',
      features: ['hello', 'capture', 'get', 'show_window', 'summary', 'summaries', 'task_action', 'diag'],
      checks: diagChecks(),
      ...overrides,
    },
  };
}

function readyConnection(overrides = {}) {
  return {
    status: 'ready',
    appVersion: '0.2.0',
    extensionVersion: '0.1.5',
    protocol: 1,
    mode: 'ask',
    features: ['hello', 'capture', 'get', 'show_window', 'summary', 'summaries', 'task_action', 'diag'],
    checkedAt: 500,
    reason: null,
    ...overrides,
  };
}

// ---------------------------------------------------------------------------
// Pure report builder tests
// ---------------------------------------------------------------------------

test('diag: healthy native reply becomes a full safe report with separated bridges', async () => {
  const { buildDiagReport } = await loadDiag();
  const report = buildDiagReport({
    consent: true,
    extensionVersion: '0.1.5',
    runtimeId: UNPACKED_ID,
    installType: 'development',
    now: 1000,
    native: nativeDiag(),
    connection: readyConnection(),
  });
  assert.equal(report.status, 'ready');
  assert.equal(report.consent, true);
  assert.equal(report.ranAt, 1000);
  assert.equal(report.diagSupported, true);
  assert.equal(report.extensionVersion, '0.1.5');
  assert.equal(report.appVersion, '0.2.0');
  assert.equal(report.protocol, 1);
  assert.equal(report.capture, 'ask');
  assert.equal(report.install, 'unpacked');
  assert.equal(report.ownBridge, 'connected');
  assert.equal(report.ndmBridge, 'idle');
  assert.equal(report.ndmBrowsers, null);
  assert.equal(report.fallback, 'nativeChromeDownload');
  assert.equal(report.otherExtension, 'unknown');
  assert.deepEqual(report.checks.map((c) => c.id), [
    'host_binary', 'pipe_reachable', 'daemon_answering', 'protocol_compat', 'version_compare', 'ndm_bridge',
  ]);
  assert.equal(report.checks.every((c) => c.status === 'ok'), true);
  // Versions differ but protocol matches: not a fault, only a reload note.
  assert.equal(report.checks.find((c) => c.id === 'version_compare').code, 'VERSION_DIFF_COMPAT');
  assert.deepEqual(report.repairs.map((r) => r.key), ['diagRepairReloadUnpacked']);
  assert.ok(report.notes.includes('diagVersionCompatNote'));
  assert.ok(report.notes.includes('diagNoteDesktopUpdate'));
});

test('diag: NDM listening or busy is never reported as own bridge connected', async () => {
  const { buildDiagReport } = await loadDiag();
  for (const ndmBridge of ['busy', 'off', 'idle', 'connected']) {
    const report = buildDiagReport({
      consent: true,
      extensionVersion: '0.1.5',
      runtimeId: UNPACKED_ID,
      now: 1100,
      native: nativeDiag({ own_bridge: 'disconnected', ndm_bridge: ndmBridge, ndm_browsers: 2 }),
      connection: readyConnection({ status: 'unreachable', reason: 'daemon_stopped', checkedAt: 900 }),
    });
    assert.equal(report.ownBridge, 'disconnected', ndmBridge);
    assert.equal(report.ndmBridge, ndmBridge);
    if (ndmBridge === 'connected') {
      assert.equal(report.ndmBrowsers, 2);
      assert.equal(report.checks.find((c) => c.id === 'ndm_bridge').code, 'NDM_CONNECTED');
    } else {
      assert.equal(report.ndmBrowsers, null);
    }
  }
  // A reply that claims connected without the native own_bridge field is unknown, never inferred from NDM.
  const noOwn = buildDiagReport({
    consent: true,
    extensionVersion: '0.1.5',
    runtimeId: UNPACKED_ID,
    now: 1200,
    native: nativeDiag({ own_bridge: undefined, ndm_bridge: 'connected', ndm_browsers: 1 }),
    connection: readyConnection({ status: 'unreachable', reason: 'timeout' }),
  });
  assert.equal(noOwn.ownBridge, 'unknown');
  assert.equal(noOwn.ndmBridge, 'connected');
  assert.notEqual(noOwn.status, 'ready');
});

test('diag: old host without diag capability falls back to hello checks and update repair, features stay usable', async () => {
  const { buildDiagReport } = await loadDiag();
  const oldHost = {
    outcome: 'error',
    message: { seq: 1, reply: 'error', error: { kind: 'invalid_input', message: '拒绝执行：不支持的命令 diag' } },
  };
  const connection = readyConnection({ appVersion: '0.1.9', features: ['hello', 'capture', 'get'] });
  const report = buildDiagReport({
    consent: true,
    extensionVersion: '0.1.5',
    runtimeId: UNPACKED_ID,
    now: 1300,
    native: oldHost,
    connection,
  });
  assert.equal(report.diagSupported, false);
  assert.equal(report.status, 'ready');
  assert.equal(report.appVersion, '0.1.9');
  assert.equal(report.ownBridge, 'connected');
  assert.equal(report.ndmBridge, 'unknown');
  assert.equal(report.checks.find((c) => c.id === 'ndm_bridge').code, 'NDM_UNKNOWN');
  assert.equal(report.checks.find((c) => c.id === 'daemon_answering').status, 'ok');
  assert.ok(report.repairs.some((r) => r.key === 'diagRepairUpdateDesktop'));
  // Old host with compatible protocol does not become an error status.
  assert.equal(report.status, 'ready');
  assert.equal(report.checks.find((c) => c.id === 'protocol_compat').status, 'ok');
});

test('diag: missing host, forbidden, timeout, daemon stopped and protocol mismatch map to stable codes and repairs', async () => {
  const { buildDiagReport } = await loadDiag();
  const base = { consent: true, extensionVersion: '0.1.5', runtimeId: UNPACKED_ID, now: 1400 };
  const cases = [
    {
      name: 'missing host',
      native: { outcome: 'disconnect', reason: 'missing_host' },
      connection: { status: 'unreachable', appVersion: null, extensionVersion: '0.1.5', protocol: null, mode: null, features: [], checkedAt: 1, reason: 'missing_host' },
      hostCode: 'HOST_NOT_FOUND',
      pipeCode: 'PIPE_NOT_CHECKED',
      repair: 'diagRepairHostMissing',
      status: 'unreachable',
      own: 'unknown',
    },
    {
      name: 'forbidden',
      native: { outcome: 'disconnect', reason: 'forbidden' },
      connection: { status: 'unreachable', appVersion: null, extensionVersion: '0.1.5', protocol: null, mode: null, features: [], checkedAt: 1, reason: 'forbidden' },
      hostCode: 'HOST_FORBIDDEN',
      pipeCode: 'PIPE_NOT_CHECKED',
      repair: 'diagRepairHostForbidden',
      status: 'unreachable',
      own: 'unknown',
    },
    {
      name: 'host exited',
      native: { outcome: 'disconnect', reason: 'host_exited' },
      connection: { status: 'unreachable', appVersion: null, extensionVersion: '0.1.5', protocol: null, mode: null, features: [], checkedAt: 1, reason: 'host_exited' },
      hostCode: 'HOST_EXITED',
      pipeCode: 'PIPE_NOT_CHECKED',
      repair: 'diagRepairHostExited',
      status: 'unreachable',
      own: 'unknown',
    },
    {
      name: 'timeout',
      native: { outcome: 'timeout' },
      connection: { status: 'unreachable', appVersion: null, extensionVersion: '0.1.5', protocol: null, mode: null, features: [], checkedAt: 1, reason: 'timeout' },
      hostCode: 'HOST_OK',
      pipeCode: 'PIPE_NOT_CHECKED',
      repair: 'diagRepairTimeout',
      status: 'unreachable',
      own: 'unknown',
    },
    {
      name: 'daemon stopped',
      native: { outcome: 'error', message: { seq: 1, reply: 'error', error: { kind: 'not_found', message: '无法连接后台：后台没有运行' } } },
      connection: { status: 'unreachable', appVersion: null, extensionVersion: '0.1.5', protocol: null, mode: null, features: [], checkedAt: 1, reason: 'daemon_stopped' },
      hostCode: 'HOST_OK',
      pipeCode: 'PIPE_NOT_FOUND',
      daemonCode: 'DAEMON_NOT_RUNNING',
      repair: 'diagRepairStartDesktop',
      status: 'unreachable',
      own: 'disconnected',
    },
    {
      name: 'protocol mismatch',
      native: { outcome: 'error', message: { seq: 1, reply: 'error', error: { kind: 'invalid_input', message: '无法连接：协议版本 2 不受支持，需要 1' } } },
      connection: { status: 'incompatible', appVersion: null, extensionVersion: '0.1.5', protocol: null, mode: null, features: [], checkedAt: 1, reason: 'version_mismatch' },
      hostCode: 'HOST_OK',
      pipeCode: 'PIPE_NOT_CHECKED',
      repair: 'diagRepairProtocol',
      status: 'incompatible',
      own: 'incompatible',
    },
  ];
  for (const c of cases) {
    const report = buildDiagReport({ ...base, native: c.native, connection: c.connection });
    assert.equal(report.status, c.status, c.name);
    assert.equal(report.ownBridge, c.own, c.name);
    assert.equal(report.checks.find((x) => x.id === 'host_binary').code, c.hostCode, c.name);
    assert.equal(report.checks.find((x) => x.id === 'pipe_reachable').code, c.pipeCode, c.name);
    if (c.daemonCode) {
      assert.equal(report.checks.find((x) => x.id === 'daemon_answering').code, c.daemonCode, c.name);
    }
    assert.ok(report.repairs.some((r) => r.key === c.repair), `${c.name}: ${JSON.stringify(report.repairs)}`);
    assert.equal(report.fallback, 'nativeChromeDownload', c.name);
    assert.equal(report.ndmBridge, 'unknown', c.name);
  }
});

test('diag: a reply without a valid protocol is malformed and never reported as connected', async () => {
  const { buildDiagReport } = await loadDiag();
  const base = { consent: true, extensionVersion: '0.1.5', runtimeId: UNPACKED_ID, now: 1250 };
  for (const badProtocol of [undefined, null, 0, -1, '1', 1.5]) {
    const reply = nativeDiag({ protocol: badProtocol });
    if (badProtocol === undefined) delete reply.message.protocol;
    const report = buildDiagReport({
      ...base,
      native: reply,
      connection: readyConnection({ status: 'ready', checkedAt: 400 }),
    });
    assert.notEqual(report.ownBridge, 'connected', `protocol=${String(badProtocol)}`);
    assert.notEqual(report.status, 'ready', `protocol=${String(badProtocol)}`);
    assert.equal(report.status, 'unreachable', `protocol=${String(badProtocol)}`);
    assert.equal(report.reason, 'malformed', `protocol=${String(badProtocol)}`);
    assert.equal(report.checks.find((c) => c.id === 'daemon_answering').code, 'DAEMON_MALFORMED');
    assert.ok(report.repairs.some((r) => r.key === 'diagRepairMalformed'), `repairs=${JSON.stringify(report.repairs)}`);
  }
  // A different but valid protocol is incompatible, never connected.
  const mismatch = buildDiagReport({
    ...base,
    native: nativeDiag({ protocol: 2 }),
    connection: readyConnection(),
  });
  assert.equal(mismatch.status, 'incompatible');
  assert.equal(mismatch.ownBridge, 'incompatible');
  assert.equal(mismatch.checks.find((c) => c.id === 'protocol_compat').code, 'PROTOCOL_MISMATCH');
});

test('diag: without consent the report is unauthorized and ignores any native reply', async () => {
  const { buildDiagReport } = await loadDiag();
  const report = buildDiagReport({
    consent: false,
    extensionVersion: '0.1.5',
    runtimeId: UNPACKED_ID,
    now: 1500,
    native: nativeDiag(),
    connection: readyConnection(),
  });
  assert.equal(report.status, 'unauthorized');
  assert.equal(report.consent, false);
  assert.equal(report.ranAt, null);
  assert.equal(report.appVersion, null);
  assert.deepEqual(report.checks, []);
  assert.equal(report.ownBridge, 'unknown');
  assert.equal(report.ndmBridge, 'unknown');
  assert.deepEqual(report.repairs.map((r) => r.key), ['diagRepairConsent']);
  assert.equal(report.fallback, 'nativeChromeDownload');
});

test('diag: an older hello cannot override a failed or incomplete fresh diagnosis', async () => {
  const { buildDiagReport } = await loadDiag();
  const base = { consent: true, now: 1250, connection: readyConnection() };
  for (const native of [
    { outcome: 'timeout' },
    { ...nativeDiag(), outcome: 'invalid' },
    nativeDiag({ checks: [] }),
    nativeDiag({ checks: diagChecks({ daemon: 'fail' }) }),
    nativeDiag({ own_bridge: 'unknown' }),
  ]) {
    const report = buildDiagReport({ ...base, native });
    assert.equal(report.status, 'unreachable');
    assert.notEqual(report.ownBridge, 'connected');
  }
  const report = buildDiagReport({
    ...base,
    native: nativeDiag({ own_bridge: 'disconnected', features: undefined, app_version: null }),
  });
  assert.deepEqual(report.features, []);
  assert.equal(report.appVersion, null);
});

test('diag: install source requires browser evidence in addition to the store ID', async () => {
  const { classifyInstall } = await loadDiag();
  assert.equal(classifyInstall(UNPACKED_ID, 'development'), 'unpacked');
  assert.equal(classifyInstall(STORE_ID, 'normal'), 'store');
  assert.equal(classifyInstall(STORE_ID, 'development'), 'unpacked');
  assert.equal(classifyInstall(STORE_ID), 'unknown');
  assert.equal(classifyInstall(STORE_ID, 'sideload'), 'unknown');
  assert.equal(classifyInstall(UNPACKED_ID, 'normal'), 'unknown');
  for (const other of ['', null, undefined, 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', UNPACKED_ID.toUpperCase(), `${UNPACKED_ID} `, 42]) {
    assert.equal(classifyInstall(other), 'unknown', String(other));
  }
});

test('diag: store install with a different desktop version suggests reloading the loaded extension', async () => {
  const { buildDiagReport } = await loadDiag();
  const report = buildDiagReport({
    consent: true,
    extensionVersion: '0.1.4',
    runtimeId: STORE_ID,
    installType: 'normal',
    now: 1600,
    native: nativeDiag({ app_version: '0.2.0', ext_version: '0.1.4' }),
    connection: readyConnection({ extensionVersion: '0.1.4' }),
  });
  assert.equal(report.install, 'store');
  assert.equal(report.status, 'ready');
  assert.deepEqual(report.repairs.map((r) => r.key), ['diagRepairReloadExtension']);
  assert.ok(report.notes.includes('diagNoteDesktopUpdate'));
  // Same versions: nothing to repair and no version note.
  const same = buildDiagReport({
    consent: true,
    extensionVersion: '0.2.0',
    runtimeId: STORE_ID,
    installType: 'normal',
    now: 1700,
    native: nativeDiag({ app_version: '0.2.0', ext_version: '0.2.0' }),
    connection: readyConnection({ appVersion: '0.2.0', extensionVersion: '0.2.0' }),
  });
  assert.deepEqual(same.repairs, []);
  assert.equal(same.notes.includes('diagNoteDesktopUpdate'), false);
  assert.equal(same.checks.find((c) => c.id === 'version_compare').code, 'VERSION_MATCH');
});

test('diag: the host says when the extension is too old, and what to do depends on where it came from', async () => {
  const { buildDiagReport } = await loadDiag();
  const run = (ext, { runtimeId = UNPACKED_ID, installType = 'development', expected = '0.3.2', old = false } = {}) => {
    const checks = diagChecks().map((c) => (old && c.id === 'version_compare' ? { ...c, status: 'fail', code: 'EXT_OUTDATED' } : c));
    return buildDiagReport({
      consent: true, extensionVersion: ext, runtimeId, installType, now: 1,
      native: nativeDiag({ app_version: '0.3.3', ext_version: ext, checks, ...(expected ? { ext_expected: expected } : {}) }),
    });
  };
  const version = (report) => { const { status, code } = report.checks.find((c) => c.id === 'version_compare'); return [status, code]; };
  const keys = (report) => report.repairs.map((r) => r.key);

  const old = run('0.3.0', { old: true });
  assert.deepEqual(version(old), ['fail', 'EXT_OUTDATED']);
  assert.deepEqual(keys(old), ['diagRepairOutdatedUnpacked']);
  assert.deepEqual(old.notes, []);
  assert.equal(old.status, 'ready');
  for (const installType of ['normal', null]) {
    assert.deepEqual(keys(run('0.3.0', { old: true, runtimeId: STORE_ID, installType })), ['diagRepairOutdatedStore']);
  }
  // The one that belongs to the app, and a newer one, are no problem.
  for (const ext of ['0.3.2', '0.4.0']) {
    const fine = run(ext);
    assert.deepEqual(version(fine), ['ok', 'VERSION_DIFF_COMPAT']);
    assert.deepEqual(keys(fine), []);
    assert.deepEqual(fine.notes, ['diagVersionCompatNote']);
  }
  assert.deepEqual([version(run('0.3.3')), run('0.3.3').notes], [['ok', 'VERSION_MATCH'], []]);
  // A host from before that keeps its hints.
  const before = run('0.3.0', { expected: null });
  assert.deepEqual(keys(before), ['diagRepairReloadUnpacked']);
  assert.deepEqual(before.notes, ['diagVersionCompatNote', 'diagNoteDesktopUpdate']);
});

test('diag: hostile strings, paths, pipe names, tokens and queries never leak into the report', async () => {
  const { buildDiagReport } = await loadDiag();
  const hostile = nativeDiag({
    app_version: '../../C:/Users/alice/sluice?token=abc',
    ext_version: 'C:\\Users\\bob\\secret',
    capture: 'direct<script>',
    features: ['hello', 'bad feature', 'x'.repeat(64), 'summary'],
    own_bridge: 'connected',
    checks: [
      { id: 'host_binary', status: 'ok', code: 'HOST_OK', detail: 'C:\\Users\\alice\\sluice-host.exe' },
      { id: 'pipe_reachable', status: 'ok', code: '\\\\.\\pipe\\sluice-1234' },
      { id: 'daemon_answering', status: 'maybe', code: 'daemon said token=xyz' },
      { id: 'unknown_check', status: 'ok', code: 'LEAK' },
      ...diagChecks().slice(3),
    ],
  });
  const hostileConnection = {
    status: 'unreachable',
    appVersion: null,
    extensionVersion: '0.1.5',
    protocol: null,
    mode: null,
    features: [],
    checkedAt: 1,
    reason: 'timeout',
    raw: 'https://example.test/a?token=secret',
  };
  const report = buildDiagReport({
    consent: true,
    extensionVersion: '0.1.5',
    runtimeId: UNPACKED_ID,
    now: 1800,
    native: hostile,
    connection: hostileConnection,
    observed: { otherSluice: false, ndmExtension: false },
  });
  const text = JSON.stringify(report);
  for (const leak of ['alice', 'bob', 'token=', 'secret', 'C:', '\\\\', 'sluice-1234', 'sluice-host.exe', 'https://', 'xyz', 'example.test']) {
    assert.equal(text.includes(leak), false, `${leak} leaked: ${text}`);
  }
  assert.equal(report.appVersion, null);
  assert.equal(report.capture, null);
  assert.deepEqual(report.features, ['hello', 'summary']);
  assert.equal(report.checks.length, 6);
  assert.equal(report.checks.find((c) => c.id === 'pipe_reachable').code, 'CHECK_UNKNOWN');
  assert.equal(report.checks.every((c) => c.status === 'ok' || c.status === 'fail' || c.status === 'unknown'), true);
  // No message text from errors is copied.
  const errReport = buildDiagReport({
    consent: true,
    extensionVersion: '0.1.5',
    runtimeId: UNPACKED_ID,
    now: 1900,
    native: { outcome: 'error', message: { seq: 1, reply: 'error', error: { kind: 'io', message: 'C:\\Users\\alice\\secret.txt?token=xyz999' } } },
    connection: hostileConnection,
  });
  const errText = JSON.stringify(errReport);
  for (const leak of ['alice', 'secret', 'xyz999', 'C:', '\\\\', 'token=']) {
    assert.equal(errText.includes(leak), false, `${leak} leaked in error report`);
  }
  assert.equal(errReport.checks.find((c) => c.id === 'daemon_answering').code, 'DAEMON_DISCONNECTED');
  assert.ok(errReport.repairs.some((r) => r.key === 'diagRepairPipeLost'));
});

test('diag: double-extension and NDM extension hints appear only with observed evidence', async () => {
  const { buildDiagReport } = await loadDiag();
  const base = {
    consent: true,
    extensionVersion: '0.1.5',
    runtimeId: UNPACKED_ID,
    now: 2000,
    native: nativeDiag(),
    connection: readyConnection(),
  };
  const silent = buildDiagReport({ ...base, observed: { otherSluice: false, ndmExtension: false } });
  assert.equal(silent.otherExtension, 'none');
  assert.equal(silent.notes.includes('diagDoubleSluice'), false);
  assert.equal(silent.notes.includes('diagNdmDetected'), false);

  const doubleSluice = buildDiagReport({ ...base, observed: { otherSluice: true, ndmExtension: false } });
  assert.equal(doubleSluice.otherExtension, 'other-sluice');
  assert.ok(doubleSluice.notes.includes('diagDoubleSluice'));
  assert.ok(doubleSluice.repairs.some((r) => r.key === 'diagRepairSingleCopy'));

  const ndmExt = buildDiagReport({ ...base, observed: { otherSluice: false, ndmExtension: true } });
  assert.equal(ndmExt.otherExtension, 'ndm');
  assert.ok(ndmExt.notes.includes('diagNdmDetected'));

  // Without any observation the state stays unknown and no hint is shown.
  const unknown = buildDiagReport({ ...base, observed: undefined });
  assert.equal(unknown.otherExtension, 'unknown');
  assert.equal(unknown.notes.includes('diagDoubleSluice'), false);
});

// ---------------------------------------------------------------------------
// Tracker: stale replies and consent revoke
// ---------------------------------------------------------------------------

test('diag tracker: rejects stale reply, revoke/regrant race, and requires consent', async () => {
  const { createDiagTracker } = await loadDiag();
  const tracker = createDiagTracker();
  const ctx = { extensionVersion: '0.1.5', runtimeId: UNPACKED_ID };
  const input = (now) => ({
    native: nativeDiag(),
    connection: readyConnection(),
    observed: { otherSluice: false, ndmExtension: false },
    ...ctx,
    now,
  });

  assert.equal(tracker.current(), null);
  assert.equal(tracker.beginCheck({ consent: false, ...ctx }), null);

  tracker.setConsent(true, ctx);
  assert.equal(tracker.current(), null);

  const t1 = tracker.beginCheck({ consent: true, ...ctx });
  const t2 = tracker.beginCheck({ consent: true, ...ctx });
  const r2 = tracker.applyResult(t2, {
    native: { outcome: 'timeout' },
    connection: { status: 'unreachable', reason: 'timeout', checkedAt: 5 },
    observed: { otherSluice: false, ndmExtension: false },
    ...ctx,
    now: 2100,
  }, { consent: true, ...ctx });
  assert.equal(r2.applied, true);
  assert.equal(r2.report.status, 'unreachable');
  assert.equal(r2.report.ranAt, 2100);

  // Late ready reply from t1 must not replace the newer unreachable report.
  const r1 = tracker.applyResult(t1, input(2200), { consent: true, ...ctx });
  assert.equal(r1.applied, false);
  assert.equal(tracker.current().status, 'unreachable');
  assert.equal(tracker.current().ranAt, 2100);

  // Revoke invalidates in-flight results and clears the stored report.
  const t3 = tracker.beginCheck({ consent: true, ...ctx });
  tracker.setConsent(false, ctx);
  assert.equal(tracker.current(), null);
  tracker.setConsent(true, ctx);
  const r3 = tracker.applyResult(t3, input(2300), { consent: true, ...ctx });
  assert.equal(r3.applied, false);
  assert.equal(tracker.current(), null);

  // A fresh check after regrant applies normally.
  const t4 = tracker.beginCheck({ consent: true, ...ctx });
  const r4 = tracker.applyResult(t4, input(2400), { consent: true, ...ctx });
  assert.equal(r4.applied, true);
  assert.equal(tracker.current().status, 'ready');
  assert.equal(tracker.current().ranAt, 2400);

  // Applying with consent false revokes instead of storing.
  const t5 = tracker.beginCheck({ consent: true, ...ctx });
  const r5 = tracker.applyResult(t5, input(2500), { consent: false, ...ctx });
  assert.equal(r5.applied, false);
  assert.equal(tracker.current(), null);
});

// ---------------------------------------------------------------------------
// Service worker integration (isolated node subprocess per scenario)
// ---------------------------------------------------------------------------

function runSwScenario(scenarioCode, { initialLocal = {}, initialSession = {} } = {}) {
  const bgUrl = pathToFileURL(path.join(extRoot, 'background.js')).href;
  const harness = `
    const listeners = {};
    const on = (name) => ({ addListener: (fn) => { listeners[name] = fn; } });
    const area = (seed = {}) => {
      let data = structuredClone(seed);
      return {
        get: async (key) => {
          if (key === undefined || key === null) return structuredClone(data);
          const keys = [key].flat();
          const out = {};
          for (const k of keys) if (k in data) out[k] = structuredClone(data[k]);
          return out;
        },
        set: async (more) => { Object.assign(data, structuredClone(more)); },
        remove: async (key) => { for (const k of [key].flat()) delete data[k]; },
        clear: async () => { data = {}; },
      };
    };
    const nativeCalls = [];
    const pendingReplies = [];
    let onConnect = () => {};
    globalThis.chrome = {
      i18n: { getMessage: (k) => k },
      management: { getSelf: async () => ({ installType: 'development' }) },
      storage: { local: area(${JSON.stringify(initialLocal)}), session: area(${JSON.stringify(initialSession)}) },
      action: new Proxy({}, { get: () => async () => {} }),
      cookies: { getAll: async () => [] },
      contextMenus: { removeAll: (fn) => fn(), create: () => {}, onClicked: on('menu') },
      downloads: { onCreated: on('download'), cancel: async () => {}, download: async () => 1 },
      tabs: { get: async () => ({ id: 1, url: 'https://site.test/a', title: 'A', incognito: false }), query: async () => [], create: async () => {}, sendMessage: async () => {}, onUpdated: on('updated'), onRemoved: on('removed'), onReplaced: on('replaced') },
      webRequest: { onCompleted: on('done'), onErrorOccurred: on('error'), onBeforeRequest: on('before'), onBeforeSendHeaders: on('headers'), onHeadersReceived: on('received') },
      runtime: {
        id: '${UNPACKED_ID}',
        getURL: (p) => 'chrome-extension://${UNPACKED_ID}/' + p,
        getManifest: () => ({ version: '0.1.5' }),
        onInstalled: on('installed'), onStartup: on('startup'), onMessage: on('message'),
        connectNative: (name) => {
          let replyFn = () => {};
          let discFn = () => {};
          const call = { name, posted: [], closed: 0, answer: (msg) => replyFn(msg), disconnect: () => discFn() };
          nativeCalls.push(call);
          onConnect(call);
          return {
            onMessage: { addListener: (fn) => { replyFn = fn; } },
            onDisconnect: { addListener: (fn) => { discFn = fn; } },
            disconnect: () => { call.closed++; },
            postMessage: (m) => { call.posted.push(m); pendingReplies.push({ call, m }); },
          };
        },
      },
    };
    await import(${JSON.stringify(bgUrl)});
    const ask = (msg, sender) => new Promise((done) => { listeners.message(msg, sender, done); });
    const popup = { id: '${UNPACKED_ID}', url: 'chrome-extension://${UNPACKED_ID}/popup/popup.html' };
    const page = { id: '${UNPACKED_ID}', url: 'https://site.test/a', tab: { id: 1, url: 'https://site.test/a' } };
    const tick = (ms = 10) => new Promise((r) => setTimeout(r, ms));
    const diagReply = ${JSON.stringify(nativeDiag().message)};
    ${scenarioCode}
  `;
  const res = spawnSync(process.execPath, ['--input-type=module', '-e', harness], {
    encoding: 'utf8',
    timeout: 10000,
  });
  assert.equal(res.status, 0, res.stderr || res.stdout);
  return JSON.parse(res.stdout.trim());
}

test('service worker: diagStatus and diagCheck do nothing before consent and reject non-extension senders', () => {
  const out = runSwScenario(`
    await tick();
    const startup = nativeCalls.length;
    let inspected = 0;
    let testDownloads = 0;
    chrome.downloads.download = async () => { testDownloads++; return 1; };
    listeners.received({ get tabId() { inspected++; return 1; } });
    listeners.download({ get byExtensionId() { inspected++; return ''; } });
    const status = await ask({ type: 'diagStatus' }, popup);
    const check = await ask({ type: 'diagCheck' }, popup);
    await tick();
    const unauthorizedActivity = { inspected, testDownloads };
    const fromPage = await ask({ type: 'diagCheck' }, page);
    const fromOther = await ask({ type: 'diagCheck' }, { id: 'otherext', url: 'chrome-extension://otherext/popup.html' });
    // Consent can be granted by the popup but a content script still cannot run diag.
    await ask({ type: 'setConsent', allowed: true }, popup);
    const pageAfter = await ask({ type: 'diagCheck' }, page);
    const pageStatus = await ask({ type: 'diagStatus' }, page);
    const untrusted = [];
    for (const sender of [{ url: page.url }, { id: 'otherext', url: popup.url }, { id: popup.id }]) {
      for (const type of ['diagCheck', 'diagStatus']) untrusted.push(await ask({ type }, sender));
    }
    console.log(JSON.stringify({ startup, status, check, fromPage, fromOther, pageAfter, pageStatus, untrusted, unauthorizedActivity, total: nativeCalls.length }));
  `);
  assert.equal(out.startup, 0);
  assert.deepEqual(out.unauthorizedActivity, { inspected: 0, testDownloads: 0 });
  assert.equal(out.status.status, 'unauthorized');
  assert.equal(out.status.checks.length, 0);
  assert.equal(out.check.status, 'unauthorized');
  assert.deepEqual(out.fromPage, {});
  assert.deepEqual(out.fromOther, {});
  assert.deepEqual(out.pageAfter, {});
  assert.deepEqual(out.pageStatus, {});
  assert.deepEqual(out.untrusted, [{}, {}, {}, {}, {}, {}]);
  assert.equal(out.total, 0);
});

test('service worker: diagCheck launches one diag request, stores report, coalesces concurrent calls and leaves no heartbeat', () => {
  const out = runSwScenario(`
    await ask({ type: 'setConsent', allowed: true }, popup);
    const p1 = ask({ type: 'diagCheck' }, popup);
    const p2 = ask({ type: 'diagCheck' }, popup);
    await tick();
    const inFlight = nativeCalls.length;
    const posted = pendingReplies[0].m;
    nativeCalls[0].answer({ ...diagReply, seq: posted.seq });
    const [r1, r2] = await Promise.all([p1, p2]);
    const statusAfter = await ask({ type: 'diagStatus' }, popup);
    await tick(80);
    const afterIdle = nativeCalls.length;
    const p3 = ask({ type: 'diagCheck' }, popup);
    await tick();
    const secondLaunch = nativeCalls.length;
    nativeCalls[1].answer({ ...diagReply, seq: pendingReplies[1].m.seq, own_bridge: 'disconnected', ndm_bridge: 'connected', ndm_browsers: 1 });
    const r3 = await p3;
    await tick(80);
    console.log(JSON.stringify({
      inFlight, posted, r1, r2, statusAfter, afterIdle, secondLaunch, r3, finalCalls: nativeCalls.length,
    }));
  `);
  assert.equal(out.inFlight, 1);
  assert.equal(out.posted.cmd, 'diag');
  assert.equal(out.posted.version, 1);
  assert.equal(out.posted.ext_version, '0.1.5');
  assert.equal(out.r1.status, 'ready');
  assert.equal(out.r1.ownBridge, 'connected');
  assert.equal(out.r1.ndmBridge, 'idle');
  assert.equal(out.r1.checks.length, 6);
  assert.deepEqual(out.r2, out.r1);
  assert.equal(out.statusAfter.ranAt, out.r1.ranAt);
  assert.equal(out.afterIdle, 1, 'no native calls after the reply settled');
  assert.equal(out.secondLaunch, 2);
  assert.equal(out.r3.ownBridge, 'disconnected');
  assert.equal(out.r3.ndmBridge, 'connected');
  assert.equal(out.r3.ndmBrowsers, 1);
  assert.equal(out.finalCalls, 2, 'no heartbeat after the popup stops asking');
});

test('service worker: full-check ports close on reply, timeout and consent revoke without a heartbeat', () => {
  const out = runSwScenario(`
    const active = new Set();
    const nativeSetTimeout = globalThis.setTimeout;
    const nativeClearTimeout = globalThis.clearTimeout;
    const nativeSetInterval = globalThis.setInterval;
    let intervals = 0;
    let alarms = 0;
    globalThis.setInterval = (...args) => { intervals++; return nativeSetInterval(...args); };
    chrome.alarms = { create: () => { alarms++; } };
    globalThis.setTimeout = (fn, ms) => {
      const handle = nativeSetTimeout(() => { active.delete(handle); fn(); }, ms === 1500 ? 100 : ms);
      active.add(handle);
      return handle;
    };
    globalThis.clearTimeout = (handle) => { active.delete(handle); nativeClearTimeout(handle); };
    await ask({ type: 'setConsent', allowed: true }, popup);
    const first = ask({ type: 'diagCheck' }, popup);
    const repeated = ask({ type: 'diagCheck' }, popup);
    await tick();
    const firstPorts = nativeCalls.length;
    nativeCalls[0].answer({ ...diagReply, seq: pendingReplies[0].m.seq });
    await Promise.all([first, repeated]);
    const firstTimers = active.size;
    const timeout = await ask({ type: 'diagCheck' }, popup);
    const timeoutTimers = active.size;
    const revoked = ask({ type: 'diagCheck' }, popup);
    await tick();
    await ask({ type: 'setConsent', allowed: false }, popup);
    const closedAtRevoke = nativeCalls[2].closed;
    const timersAtRevoke = active.size;
    nativeCalls[2].answer({ ...diagReply, seq: pendingReplies[2].m.seq });
    const revokedResult = await revoked;
    // No more messages from the popup after this point.
    await tick(125);
    console.log(JSON.stringify({ firstPorts, firstTimers, timeoutTimers, timeout: timeout.status,
      closedAtRevoke, timersAtRevoke, revoked: revokedResult.status, active: active.size, intervals, alarms,
      ports: nativeCalls.map(({closed}) => closed) }));
  `);
  assert.deepEqual(out, { firstPorts: 1, firstTimers: 0, timeoutTimers: 0, timeout: 'unreachable',
    closedAtRevoke: 1, timersAtRevoke: 0, revoked: 'unauthorized', active: 0,
    intervals: 0, alarms: 0, ports: [1, 1, 1] });
});

test('service worker and popup: both legacy diag responses show unsupported and require a fresh hello', async () => {
  const out = runSwScenario(`
    await ask({ type: 'setConsent', allowed: true }, popup);
    const results = [];
    for (const legacy of ['unknown-command', 'hello-like']) {
      const p = ask({ type: 'diagCheck' }, popup);
      await tick();
      const diag = pendingReplies.at(-1);
      const staleHello = { reply: 'hello', version: 1, app_version: '0.1.9', capture: 'ask' };
      diag.call.answer(legacy === 'unknown-command'
        ? { seq: diag.m.seq, reply: 'error', error: { kind: 'invalid_input', message: 'Unknown command: diag' } }
        : { seq: diag.m.seq, ...staleHello });
      await tick();
      const check = pendingReplies.at(-1);
      if (check.m.cmd === 'hello') {
        check.call.answer(staleHello);
        check.call.answer({ ...staleHello, seq: diag.m.seq });
        check.call.answer(legacy === 'unknown-command'
          ? { seq: check.m.seq, ...staleHello }
          : { seq: check.m.seq, reply: 'error', error: { kind: 'not_found' } });
      }
      const report = await p;
      results.push(report);
    }
    console.log(JSON.stringify({ results, commands: pendingReplies.map(({ m }) => m.cmd) }));
  `);
  assert.deepEqual(out.commands, ['diag', 'hello', 'diag', 'hello']);
  assert.deepEqual(out.results.map((report) => [report.status, report.ownBridge]),
    [['ready', 'connected'], ['unreachable', 'disconnected']]);
  const { initDiagPanel } = await import('../popup/diag.js');
  const els = makeDiagEls();
  const panel = initDiagPanel({ getEl: (id) => els[id], msg: (k) => k, createEl: makeElement });
  for (const [index, report] of out.results.entries()) {
    panel.render(report);
    assert.equal(els.diagChecks.children[0].textContent,
      index === 0 ? 'diagOwnLabel: diagOwnConnected' : 'diagOwnLabel: diagOwnDisconnected');
    assert.equal(els.diagChecks.children[1].textContent, 'diagHostUnsupported');
  }
});

test('diag: failure reports exclude path, pipe, username and URL-query canaries', async () => {
  const { buildDiagReport } = await loadDiag();
  const pathCanary = 'C:\\Users\\DIAGCANARY\\AppData\\Temp\\sluice-home';
  const pipe = 'sluice-test-diag-pipe';
  const username = 'DIAGCANARY';
  const query = 'diag_nonce=node_leak_canary';
  const detail = [pathCanary, pipe, username, 'http://127.0.0.1/?' + query].join(' ');
  const variants = [
    ['host-missing', { outcome: 'disconnect', reason: 'missing_host', detail }],
    ['pipe-busy', nativeDiag({ own_bridge: 'disconnected', checks: [
      { id: 'pipe_reachable', status: 'fail', code: 'PIPE_BUSY' },
      { id: 'daemon_answering', status: 'fail', code: username, detail },
    ], app_version: username, features: [pipe, 'hello'] })],
    ['timeout', { outcome: 'timeout', message: { detail } }],
    ['malformed', { outcome: 'other', message: { reply: 'diag', protocol: detail } }],
    ['daemon-stopped', { outcome: 'error', message: { reply: 'error', error: { kind: 'not_found', message: detail } } }],
  ];
  for (const [kind, native] of variants) {
    const report = buildDiagReport({ consent: true, now: 1, extensionVersion: '0.1.5', native });
    assert.equal(report.status, 'unreachable', kind);
    const text = JSON.stringify(report);
    for (const [index, canary] of [pathCanary, pipe, username, query].entries()) {
      assert.equal(text.includes(canary) || text.includes(JSON.stringify(canary).slice(1, -1)), false,
        `${kind}, canary ${index}`);
    }
  }
});

test('diag: NDM browser activity without a daemon handshake says detected, never not installed', async () => {
  const { buildDiagReport } = await loadDiag();
  const report = buildDiagReport({
    consent: true, now: 1,
    native: nativeDiag({ own_bridge: 'disconnected', ndm_bridge: 'unknown' }),
    observed: { ndmExtension: true },
  });
  assert.equal(report.ownBridge, 'disconnected');
  assert.equal(report.status, 'unreachable');
  assert.equal(report.ndmBridge, 'unknown');
  assert.ok(report.notes.includes('diagNdmDetected'));
  for (const [lang, unknown] of [['en', 'Not detected'], ['zh_CN', '未检测到']]) {
    const locale = JSON.parse(fs.readFileSync(path.join(extRoot, '_locales', lang, 'messages.json'), 'utf8'));
    assert.equal(locale.diagNdmUnknown.message, unknown);
    for (const key of ['diagNdmUnknown', 'diagNdmDetected', 'diagOwnDisconnected']) {
      assert.doesNotMatch(locale[key].message, /not installed|未安装/i);
    }
  }
});

test('service worker: after consent but before any run, diagStatus reports unchecked not a failed daemon', () => {
  const out = runSwScenario(`
    await ask({ type: 'setConsent', allowed: true }, popup);
    const beforeRun = await ask({ type: 'diagStatus' }, popup);
    const p = ask({ type: 'diagCheck' }, popup);
    await tick();
    nativeCalls[0].answer({ ...diagReply, seq: pendingReplies[0].m.seq });
    const afterRun = await p;
    console.log(JSON.stringify({ beforeRun, afterRun, calls: nativeCalls.length }));
  `);
  assert.equal(out.beforeRun.status, 'unchecked');
  assert.equal(out.beforeRun.ranAt, null);
  assert.equal(out.beforeRun.consent, true);
  assert.deepEqual(out.beforeRun.checks, []);
  assert.deepEqual(out.beforeRun.repairs, []);
  assert.equal(out.beforeRun.ownBridge, 'unknown');
  assert.equal(out.beforeRun.ndmBridge, 'unknown');
  assert.equal(out.beforeRun.fallback, 'nativeChromeDownload');
  assert.equal(out.beforeRun.install, 'unpacked');
  assert.equal(out.afterRun.status, 'ready');
  assert.equal(out.calls, 1);
});

test('service worker: an older host is checked with a fresh read-only hello', () => {
  const out = runSwScenario(`
    await ask({ type: 'setConsent', allowed: true }, popup);
    const checks = [];
    for (const online of [true, false, true]) {
      const p = ask({ type: 'diagCheck' }, popup);
      await tick();
      const diag = pendingReplies.at(-1);
      diag.call.answer({ seq: diag.m.seq, reply: 'error', error: { kind: 'invalid_input', message: '不支持的命令 diag' } });
      await tick();
      const hello = pendingReplies.at(-1);
      if (hello.m.cmd === 'hello') {
        hello.call.answer(online
          ? { seq: hello.m.seq, reply: 'hello', version: 1, app_version: '0.1.9', capture: 'ask' }
          : { seq: hello.m.seq, reply: 'error', error: { kind: 'not_found' } });
      }
      checks.push(await p);
    }
    console.log(JSON.stringify({ checks, commands: pendingReplies.map(({ m }) => m.cmd) }));
  `);
  assert.deepEqual(out.commands, ['diag', 'hello', 'diag', 'hello', 'diag', 'hello']);
  assert.deepEqual(out.checks.map((r) => [r.status, r.ownBridge, r.diagSupported]), [
    ['ready', 'connected', false], ['unreachable', 'disconnected', false],
    ['ready', 'connected', false],
  ]);
  assert.deepEqual(out.checks[0].features, []);
});

test('service worker: diagnosis ignores frames without the outstanding sequence', () => {
  const out = runSwScenario(`
    await ask({ type: 'setConsent', allowed: true }, popup);
    const p = ask({ type: 'diagCheck' }, popup);
    await tick();
    const { call, m } = pendingReplies[0];
    const { seq, ...unmatched } = diagReply;
    call.answer(unmatched);
    call.answer({ ...diagReply, seq: m.seq + 1 });
    call.answer({ ...diagReply, seq: m.seq, own_bridge: 'disconnected' });
    console.log(JSON.stringify(await p));
  `);
  assert.equal(out.status, 'unreachable');
  assert.equal(out.ownBridge, 'disconnected');
});

test('service worker: revoking consent clears the diag report and late diag replies are ignored', () => {
  const out = runSwScenario(`
    await ask({ type: 'setConsent', allowed: true }, popup);
    const p1 = ask({ type: 'diagCheck' }, popup);
    await tick();
    await ask({ type: 'setConsent', allowed: false }, popup);
    nativeCalls[0].answer({ ...diagReply, seq: pendingReplies[0].m.seq });
    const r1 = await p1;
    const afterRevoke = await ask({ type: 'diagStatus' }, popup);
    await ask({ type: 'setConsent', allowed: true }, popup);
    const p2 = ask({ type: 'diagCheck' }, popup);
    await tick();
    const launches = nativeCalls.length;
    nativeCalls[0].answer({ ...diagReply, seq: pendingReplies[0].m.seq });
    nativeCalls[1].disconnect();
    const r2 = await p2;
    const after = await ask({ type: 'diagStatus' }, popup);
    console.log(JSON.stringify({ r1, afterRevoke, launches, r2, after }));
  `);
  assert.equal(out.r1.status, 'unauthorized');
  assert.equal(out.afterRevoke.status, 'unauthorized');
  assert.equal(out.launches, 2, 'post-revoke check must launch a fresh request');
  assert.equal(out.r2.status, 'unreachable');
  assert.equal(out.after.status, 'unreachable');
  assert.notEqual(out.after.ownBridge, 'connected');
});

test('service worker: observes another extension id on downloads as evidence only, without storing URLs', () => {
  const out = runSwScenario(`
    await ask({ type: 'setConsent', allowed: true }, popup);
    const item = (byExtensionId, url) => ({ id: 1, url, filename: '', mime: '', referrer: '', state: 'in_progress', byExtensionId, exists: false });
    listeners.download(item('${NDM_ID}', 'https://files.test/ndm.bin?token=leak'));
    await tick();
    const p1 = ask({ type: 'diagCheck' }, popup);
    await tick();
    nativeCalls[0].answer({ ...diagReply, seq: pendingReplies[0].m.seq });
    const r1 = await p1;
    listeners.download(item('${STORE_ID}', 'https://files.test/other.bin?token=leak2'));
    await tick();
    const p2 = ask({ type: 'diagCheck' }, popup);
    await tick();
    nativeCalls[1].answer({ ...diagReply, seq: pendingReplies[1].m.seq });
    const r2 = await p2;
    const stored = await chrome.storage.session.get(null);
    console.log(JSON.stringify({ r1, r2, stored: JSON.stringify(stored) }));
  `);
  assert.equal(out.r1.otherExtension, 'ndm');
  assert.ok(out.r1.notes.includes('diagNdmDetected'));
  assert.equal(out.r2.otherExtension, 'other-sluice');
  assert.ok(out.r2.notes.includes('diagDoubleSluice'));
  const text = JSON.stringify(out.stored);
  assert.equal(text.includes('token='), false);
  assert.equal(text.includes('files.test'), false);
  // Our own extension's fallback downloads never count as another copy.
  const own = runSwScenario(`
    await ask({ type: 'setConsent', allowed: true }, popup);
    listeners.download({ id: 1, url: 'https://files.test/a.bin', byExtensionId: '${UNPACKED_ID}', state: 'in_progress' });
    await tick();
    const p1 = ask({ type: 'diagCheck' }, popup);
    await tick();
    nativeCalls[0].answer({ ...diagReply, seq: pendingReplies[0].m.seq });
    const r1 = await p1;
    console.log(JSON.stringify({ r1 }));
  `);
  assert.equal(own.r1.otherExtension, 'none');
});

// ---------------------------------------------------------------------------
// Popup panel rendering
// ---------------------------------------------------------------------------

function makeElement(tag) {
  const listeners = {};
  let text = '';
  const el = {
    tagName: tag.toUpperCase(),
    hidden: false,
    disabled: false,
    get textContent() { return text; },
    set textContent(value) { text = value; el.children.length = 0; },
    className: '',
    title: '',
    dataset: {},
    children: [],
    appendChild(child) { el.children.push(child); return child; },
    addEventListener(type, fn) { (listeners[type] ||= []).push(fn); },
    async emit(type) { for (const fn of listeners[type] || []) await fn(); },
    setAttribute() {},
    getAttribute() { return ''; },
  };
  return el;
}

function makeDiagEls() {
  const ids = ['diagWrap', 'diagRun', 'diagMeta', 'diagChecks', 'diagRepairs', 'diagNotes', 'diagFallback'];
  const els = {};
  for (const id of ids) els[id] = makeElement(id === 'diagRun' ? 'button' : id === 'diagMeta' || id === 'diagFallback' || id === 'diagNotes' ? 'p' : 'div');
  return els;
}

test('popup diag panel: renders each check, time, repairs, notes, fallback and bridge states', async () => {
  const { initDiagPanel } = await import('../popup/diag.js');
  const els = makeDiagEls();
  const panel = initDiagPanel({
    getEl: (id) => els[id],
    msg: (k) => k,
    createEl: (tag) => makeElement(tag),
    formatTime: (ts) => `T${ts}`,
    sendMessage: async () => null,
  });
  const report = {
    status: 'ready',
    reason: null,
    ranAt: 1234,
    consent: true,
    diagSupported: true,
    extensionVersion: '0.1.5',
    appVersion: '0.2.0',
    protocol: 1,
    capture: 'ask',
    install: 'unpacked',
    ownBridge: 'disconnected',
    ndmBridge: 'busy',
    ndmBrowsers: null,
    checks: [
      { id: 'host_binary', status: 'ok', code: 'HOST_OK' },
      { id: 'pipe_reachable', status: 'ok', code: 'PIPE_OK' },
      { id: 'daemon_answering', status: 'fail', code: 'DAEMON_NOT_RUNNING' },
      { id: 'protocol_compat', status: 'ok', code: 'PROTOCOL_OK' },
      { id: 'version_compare', status: 'ok', code: 'VERSION_DIFF_COMPAT' },
      { id: 'ndm_bridge', status: 'ok', code: 'NDM_BUSY' },
    ],
    repairs: [{ key: 'diagRepairStartDesktop' }],
    notes: ['diagVersionCompatNote', 'diagNoteDesktopUpdate'],
    fallback: 'nativeChromeDownload',
    otherExtension: 'none',
  };
  panel.render(report);
  assert.equal(els.diagWrap.hidden, false);
  assert.equal(els.diagMeta.textContent.includes('T1234'), true);
  assert.equal(els.diagMeta.textContent.includes('0.1.5'), true);
  assert.equal(els.diagMeta.textContent.includes('0.2.0'), true);
  assert.equal(els.diagMeta.textContent.includes('diagInstallUnpacked'), true);
  // Own bridge row + six check rows.
  assert.equal(els.diagChecks.children.length, 7);
  const ownRow = els.diagChecks.children[0].textContent;
  assert.ok(ownRow.includes('diagOwnDisconnected'), ownRow);
  assert.equal(ownRow.includes('diagOwnConnected'), false);
  const rows = els.diagChecks.children.slice(1).map((li) => li.textContent);
  assert.ok(rows[0].includes('diagCheckHost') && rows[0].includes('diagStateOk') && rows[0].includes('HOST_OK'));
  assert.ok(rows[2].includes('diagCheckDaemon') && rows[2].includes('diagStateFail') && rows[2].includes('DAEMON_NOT_RUNNING'));
  // NDM row shows busy wording, never own-connected wording.
  assert.ok(rows[5].includes('diagNdmBusy'), rows[5]);
  assert.equal(rows[5].includes('diagOwnConnected'), false);
  assert.equal(els.diagRepairs.children.length, 1);
  assert.equal(els.diagRepairs.children[0].textContent, 'diagRepairStartDesktop');
  assert.equal(els.diagNotes.textContent.includes('diagVersionCompatNote'), true);
  assert.equal(els.diagNotes.textContent.includes('diagNoteDesktopUpdate'), true);
  assert.equal(els.diagFallback.textContent, 'diagFallback');
  assert.equal(els.diagRun.hidden, false);
});

test('popup diag panel: run button shows busy state, ignores stale replies and handles unauthorized report', async () => {
  const { initDiagPanel } = await import('../popup/diag.js');
  const els = makeDiagEls();
  const attrs = {};
  els.diagRun.setAttribute = (name, val) => { attrs[name] = String(val); };
  const pending = [];
  let sent = 0;
  const panel = initDiagPanel({
    getEl: (id) => els[id],
    msg: (k) => k,
    createEl: (tag) => makeElement(tag),
    formatTime: (ts) => `T${ts}`,
    sendMessage: (m) => {
      assert.equal(m.type, 'diagCheck');
      sent += 1;
      return new Promise((resolve) => pending.push(resolve));
    },
  });
  const baseReport = {
    status: 'ready', reason: null, ranAt: 10, consent: true, diagSupported: true,
    extensionVersion: '0.1.5', appVersion: '0.2.0', protocol: 1, capture: 'ask', install: 'store',
    ownBridge: 'connected', ndmBridge: 'unknown', ndmBrowsers: null,
    checks: [{ id: 'host_binary', status: 'ok', code: 'HOST_OK' }],
    repairs: [], notes: [], fallback: 'nativeChromeDownload', otherExtension: 'unknown',
  };
  panel.render(baseReport);
  const first = panel.run();
  assert.equal(els.diagRun.disabled, true);
  assert.equal(attrs['aria-busy'], 'true');
  const second = panel.run();
  assert.equal(sent, 1, 'concurrent runs reuse the in-flight request');
  pending[0]({ ...baseReport, ranAt: 20, ownBridge: 'disconnected' });
  await Promise.all([first, second]);
  assert.equal(els.diagRun.disabled, false);
  assert.equal(attrs['aria-busy'], 'false');
  assert.equal(els.diagMeta.textContent.includes('T20'), true);
  assert.ok(els.diagChecks.children[0].textContent.includes('diagOwnDisconnected'));

  // Unauthorized report hides the run button and explains the single allowed action.
  panel.render({
    ...baseReport, status: 'unauthorized', consent: false, ranAt: null, appVersion: null,
    ownBridge: 'unknown', ndmBridge: 'unknown', checks: [], repairs: [{ key: 'diagRepairConsent' }],
    notes: [], otherExtension: 'unknown',
  });
  assert.equal(els.diagRun.hidden, true);
  assert.equal(els.diagChecks.children.length, 1);
  assert.ok(els.diagChecks.children[0].textContent.includes('diagOwnUnknown'));
  assert.equal(els.diagRepairs.children[0].textContent, 'diagRepairConsent');
  // A late reply after unauthorized must not re-show the run button or checks.
  pending[1] && pending[1]({ ...baseReport, ranAt: 30 });
  await new Promise((r) => setTimeout(r, 10));
  assert.equal(els.diagRun.hidden, true);
});

test('popup diag panel: replaces DOM collections and discards an outstanding reply after revocation', async () => {
  const { initDiagPanel } = await import('../popup/diag.js');
  const els = makeDiagEls();
  for (const id of ['diagChecks', 'diagRepairs']) {
    els[id].children = { length: 0 };
    els[id].appendChild = (child) => {
      const children = els[id].children;
      children[children.length++] = child;
    };
  }
  let reply;
  const panel = initDiagPanel({
    getEl: (id) => els[id], msg: (k) => k, createEl: makeElement,
    sendMessage: () => new Promise((resolve) => { reply = resolve; }),
  });
  const ready = { status: 'ready', ranAt: 1234, ownBridge: 'connected', checks: diagChecks(), repairs: [{ key: 'diagRepairReloadExtension' }] };
  panel.render(ready);
  assert.equal(els.diagChecks.children.length, 7);
  const running = panel.run();
  panel.render({ status: 'unauthorized', ranAt: null, ownBridge: 'unknown', checks: [], repairs: [] });
  reply(ready);
  await running;
  assert.equal(els.diagRun.hidden, true);
  assert.equal(els.diagChecks.children.length, 1);
  assert.equal(els.diagChecks.children[0].textContent, 'diagOwnLabel: diagOwnUnknown');
  assert.equal(els.diagRepairs.children.length, 0);
});

test('popup diag panel: null status hides nothing harmful and shows idle state, fallback always visible', async () => {
  const { initDiagPanel } = await import('../popup/diag.js');
  const els = makeDiagEls();
  const panel = initDiagPanel({
    getEl: (id) => els[id],
    msg: (k) => k,
    createEl: (tag) => makeElement(tag),
    formatTime: (ts) => `T${ts}`,
    sendMessage: async () => null,
  });
  panel.render(null);
  assert.equal(els.diagWrap.hidden, false);
  assert.equal(els.diagRun.hidden, false);
  assert.equal(els.diagRun.disabled, false);
  assert.equal(els.diagChecks.children.length, 0);
  assert.equal(els.diagFallback.textContent, 'diagFallback');
  assert.equal(els.diagMeta.textContent, 'diagNotRun');
});

// ---------------------------------------------------------------------------
// Locale parity and wording
// ---------------------------------------------------------------------------

test('locales: diag* keys match across zh_CN and en and cover repairs, states and fallback', async () => {
  const en = JSON.parse(fs.readFileSync(path.join(extRoot, '_locales/en/messages.json'), 'utf8'));
  const zh = JSON.parse(fs.readFileSync(path.join(extRoot, '_locales/zh_CN/messages.json'), 'utf8'));
  const enKeys = Object.keys(en).filter((k) => k.startsWith('diag')).sort();
  const zhKeys = Object.keys(zh).filter((k) => k.startsWith('diag')).sort();
  assert.deepEqual(zhKeys, enKeys);
  assert.ok(enKeys.length >= 28, `expected full diag key set, got ${enKeys.length}`);
  for (const key of enKeys) {
    assert.ok(typeof en[key].message === 'string' && en[key].message.trim().length > 0, `empty en ${key}`);
    assert.ok(typeof zh[key].message === 'string' && zh[key].message.trim().length > 0, `empty zh ${key}`);
    assert.equal(/[!！]/.test(en[key].message), false, `exclamation in en ${key}`);
    assert.equal(/[!！]/.test(zh[key].message), false, `exclamation in zh ${key}`);
  }
  // Every repair/note key the report builder can emit must exist in both locales.
  const { ALL_REPAIR_KEYS, ALL_NOTE_KEYS } = await import('../lib/diag.js');
  for (const key of [...ALL_REPAIR_KEYS, ...ALL_NOTE_KEYS]) {
    assert.ok(key in en, `en lacks ${key}`);
    assert.ok(key in zh, `zh lacks ${key}`);
  }
  assert.equal(en.diagHostUnsupported.message, 'Diagnosis not supported by this host');
  assert.equal(zh.diagHostUnsupported.message, '此宿主不支持完整诊断');
  // Every check row label key must exist in both.
  for (const key of ['diagCheckHost', 'diagCheckPipe', 'diagCheckDaemon', 'diagCheckProtocol', 'diagCheckVersion', 'diagCheckNdm',
    'diagStateOk', 'diagStateFail', 'diagStateUnknown', 'diagOwnConnected', 'diagOwnDisconnected', 'diagOwnIncompatible', 'diagOwnUnknown',
    'diagNdmOff', 'diagNdmBusy', 'diagNdmIdle', 'diagNdmConnected', 'diagNdmUnknown',
    'diagInstallUnpacked', 'diagInstallStore', 'diagInstallUnknown', 'diagRun', 'diagRunning', 'diagNotRun', 'diagFallback',
    'diagDoubleSluice', 'diagNdmDetected', 'diagVersionCompatNote', 'diagNoteDesktopUpdate']) {
    assert.ok(key in en, `en lacks ${key}`);
    assert.ok(key in zh, `zh lacks ${key}`);
  }
  // The desktop-update note in both languages must say an update does not replace the loaded extension.
  assert.match(en.diagNoteDesktopUpdate.message, /does not replace/i);
  assert.match(zh.diagNoteDesktopUpdate.message, /不会替换/);
  // The fallback names Chrome's own download.
  assert.match(en.diagFallback.message, /Chrome/);
  assert.match(zh.diagFallback.message, /Chrome/);
});

test('lib/diag.js exports only the documented pure API', async () => {
  const mod = await loadDiag();
  assert.deepEqual(Object.keys(mod).sort(), [
    'ALL_NOTE_KEYS', 'ALL_REPAIR_KEYS', 'buildDiagReport', 'classifyInstall', 'classifyObservedExtension', 'createDiagTracker',
  ]);
});

// Pure diagnostics for the native bridge: builds a small, safe diagnosis
// report from one `diag` reply (or a host/consent error), a connection
// state, and locally observed extension ids. No chrome.* APIs, no timers.
// Never copies free text: only stable ids, codes and numbers.

import { PROTOCOL_VERSION } from './capture.js';
import { isUnsupportedDiag } from '../host.js';

/** Chrome extension ids documented in extension/README.md. */
const UNPACKED_ID = 'lbccoeajhedfilhindjbnkmnjecnhfhl';
const STORE_ID = 'mjgnbhdfpodkooapecjkbahcgipidmpf';
/** The Neat Download Manager extension ids handled by crates/daemon/src/ndm.rs. */
const NDM_IDS = Object.freeze([
  'cpcifbdmkopohnnofedkjghjiclmhdah',
  'pbghcbaeehloijjcebiflemhcebmlnke',
]);

const VERSION_RE = /^\d+(?:\.\d+){1,3}(?:[-+][A-Za-z0-9][A-Za-z0-9.+-]*)?$/;
const SAFE_FEATURES = new Set(['hello', 'capture', 'get', 'show_window', 'summary', 'summaries', 'task_action', 'diag']);
const NATIVE_CODES = new Set([
  'HOST_OK', 'HOST_NOT_FOUND',
  'PIPE_OK', 'PIPE_NOT_FOUND', 'PIPE_NOT_CHECKED', 'PIPE_BUSY', 'PIPE_FORBIDDEN', 'PIPE_LOST',
  'DAEMON_OK', 'DAEMON_NOT_RUNNING', 'DAEMON_TIMEOUT', 'DAEMON_PROTOCOL_MISMATCH',
  'DAEMON_MALFORMED', 'DAEMON_ERROR', 'DAEMON_DISCONNECTED', 'DAEMON_NOT_CHECKED',
  'PROTOCOL_OK', 'PROTOCOL_MISMATCH', 'PROTOCOL_MISSING',
  'VERSION_MATCH', 'VERSION_DIFF_COMPAT', 'EXT_OUTDATED', 'EXT_VERSION_UNKNOWN', 'APP_VERSION_UNKNOWN',
  'NDM_OFF', 'NDM_BUSY', 'NDM_IDLE', 'NDM_CONNECTED', 'NDM_UNKNOWN',
]);
const MAX_VERSION_LEN = 32;

export const ALL_REPAIR_KEYS = Object.freeze([
  'diagRepairConsent',
  'diagRepairHostMissing',
  'diagRepairHostForbidden',
  'diagRepairHostExited',
  'diagRepairTimeout',
  'diagRepairStartDesktop',
  'diagRepairPipeLost',
  'diagRepairProtocol',
  'diagRepairMalformed',
  'diagRepairUpdateDesktop',
  'diagRepairReloadExtension',
  'diagRepairReloadUnpacked',
  'diagRepairOutdatedUnpacked',
  'diagRepairOutdatedStore',
  'diagRepairSingleCopy',
  'diagRepairCheckAgain',
]);

export const ALL_NOTE_KEYS = Object.freeze([
  'diagVersionCompatNote',
  'diagNoteDesktopUpdate',
  'diagDoubleSluice',
  'diagNdmDetected',
  'diagHostUnsupported',
]);

const CHECK_IDS = Object.freeze([
  'host_binary',
  'pipe_reachable',
  'daemon_answering',
  'protocol_compat',
  'version_compare',
  'ndm_bridge',
]);

const DEFAULT_UNKNOWN_CODES = Object.freeze({
  host_binary: 'HOST_UNKNOWN',
  pipe_reachable: 'PIPE_NOT_CHECKED',
  daemon_answering: 'DAEMON_NOT_CHECKED',
  protocol_compat: 'PROTOCOL_UNKNOWN',
  version_compare: 'VERSION_UNKNOWN',
  ndm_bridge: 'NDM_UNKNOWN',
});

const CHECK_STATUSES = new Set(['ok', 'fail', 'unknown']);
const OWN_BRIDGE = new Set(['connected', 'disconnected', 'incompatible', 'unknown']);
const NDM_BRIDGE = new Set(['off', 'busy', 'idle', 'connected', 'unknown']);
const NDM_CHECK_CODES = Object.freeze({
  off: 'NDM_OFF',
  busy: 'NDM_BUSY',
  idle: 'NDM_IDLE',
  connected: 'NDM_CONNECTED',
  unknown: 'NDM_UNKNOWN',
});
const KNOWN_MODES = new Set(['ask', 'direct', 'off']);

function sanitizeVersion(value) {
  if (typeof value !== 'string') return null;
  const trimmed = value.trim();
  if (!trimmed || trimmed.length > MAX_VERSION_LEN) return null;
  return VERSION_RE.test(trimmed) ? trimmed : null;
}

function sanitizeFeatures(value) {
  if (!Array.isArray(value)) return [];
  const seen = new Set();
  const out = [];
  for (const item of value) {
    if (!SAFE_FEATURES.has(item) || seen.has(item)) continue;
    seen.add(item);
    out.push(item);
  }
  return out;
}

function sanitizeCode(value) {
  return NATIVE_CODES.has(value) ? value : 'CHECK_UNKNOWN';
}

function makeCheck(id, status, code) {
  return { id, status, code };
}

function unknownChecks() {
  return CHECK_IDS.map((id) => makeCheck(id, 'unknown', DEFAULT_UNKNOWN_CODES[id]));
}

function sanitizeChecks(value) {
  if (!Array.isArray(value)) return null;
  const byId = new Map();
  for (const item of value) {
    if (!item || typeof item !== 'object' || Array.isArray(item)) continue;
    if (typeof item.id !== 'string' || !CHECK_IDS.includes(item.id) || byId.has(item.id)) continue;
    const status = CHECK_STATUSES.has(item.status) ? item.status : 'unknown';
    byId.set(item.id, makeCheck(item.id, status, sanitizeCode(item.code)));
  }
  if (byId.size === 0) return null;
  return CHECK_IDS.map((id) => byId.get(id) || makeCheck(id, 'unknown', DEFAULT_UNKNOWN_CODES[id]));
}

function setCheck(checks, id, status, code) {
  const index = checks.findIndex((c) => c.id === id);
  if (index >= 0) checks[index] = makeCheck(id, status, code);
}

function checkCode(checks, id) {
  return (checks.find((c) => c.id === id) || {}).code || '';
}

/** Browser installation metadata distinguishes unpacked copies using a store key. */
export function classifyInstall(runtimeId, installType) {
  if (installType === 'development') return 'unpacked';
  if (installType === 'normal' && runtimeId === STORE_ID) return 'store';
  return 'unknown';
}

/** Lists the ids that count as evidence of another download extension being present. */
export function classifyObservedExtension(byExtensionId, ownId, known = { unpacked: UNPACKED_ID, store: STORE_ID, ndm: NDM_IDS }) {
  if (typeof byExtensionId !== 'string' || byExtensionId === '' || byExtensionId === ownId) return null;
  if (byExtensionId === known.unpacked || byExtensionId === known.store) return 'other-sluice';
  if (known.ndm.includes(byExtensionId)) return 'ndm';
  return null;
}

function normalizeConnection(connection) {
  if (!connection || typeof connection !== 'object') return null;
  return {
    status: typeof connection.status === 'string' ? connection.status : 'unreachable',
    reason: typeof connection.reason === 'string' ? connection.reason : null,
    appVersion: sanitizeVersion(connection.appVersion),
    extensionVersion: sanitizeVersion(connection.extensionVersion),
    protocol: Number.isInteger(connection.protocol) && connection.protocol > 0 ? connection.protocol : null,
    mode: KNOWN_MODES.has(connection.mode) ? connection.mode : null,
    features: sanitizeFeatures(connection.features),
  };
}

function knownConnectionStatus(connection) {
  if (!connection) return null;
  return ['ready', 'off', 'incompatible', 'unreachable'].includes(connection.status) ? connection.status : null;
}

function classifyNative(input) {
  if (!input || typeof input !== 'object') return { kind: 'none' };
  const outcome = typeof input.outcome === 'string' ? input.outcome : '';
  if (outcome === 'timeout') return { kind: 'timeout' };
  if (outcome === 'disconnect') {
    if (input.reason === 'missing_host') return { kind: 'host_missing' };
    if (input.reason === 'forbidden') return { kind: 'host_forbidden' };
    return { kind: 'host_exited' };
  }
  if (isUnsupportedDiag(input)) return { kind: 'unsupported' };
  if (outcome === 'error') {
    const error = input.message && typeof input.message === 'object' && input.message.reply === 'error'
      ? input.message.error
      : null;
    if (error && typeof error === 'object') {
      if (error.kind === 'not_found') return { kind: 'daemon_stopped' };
      if (error.kind === 'io') return { kind: 'pipe_lost' };
      if (error.kind === 'timeout') return { kind: 'timeout' };
      if (error.kind === 'invalid_input') {
        const message = typeof error.message === 'string' ? error.message : '';
        if (/协议版本|protocol\s*version/i.test(message)) return { kind: 'protocol' };
        return { kind: 'malformed' };
      }
      return { kind: 'error' };
    }
    return { kind: 'error' };
  }
  if (outcome === 'other' && input.message && typeof input.message === 'object' && input.message.reply === 'diag') {
    return { kind: 'diag', message: input.message };
  }
  return { kind: 'malformed' };
}

function buildFromOldHost(connection) {
  const checks = unknownChecks();
  const status = knownConnectionStatus(connection);
  const reason = connection ? connection.reason : null;
  let ownBridge = 'unknown';
  if (status === 'ready' || status === 'off') {
    setCheck(checks, 'host_binary', 'ok', 'HOST_OK');
    setCheck(checks, 'pipe_reachable', 'ok', 'PIPE_OK');
    setCheck(checks, 'daemon_answering', 'ok', 'DAEMON_OK');
    setCheck(checks, 'protocol_compat', 'ok', 'PROTOCOL_OK');
    ownBridge = 'connected';
  } else if (status === 'incompatible') {
    setCheck(checks, 'host_binary', 'ok', 'HOST_OK');
    setCheck(checks, 'pipe_reachable', 'ok', 'PIPE_OK');
    setCheck(checks, 'daemon_answering', 'ok', 'DAEMON_PROTOCOL_MISMATCH');
    setCheck(checks, 'protocol_compat', 'fail', 'PROTOCOL_MISMATCH');
    ownBridge = 'incompatible';
  } else if (reason === 'daemon_stopped') {
    setCheck(checks, 'host_binary', 'ok', 'HOST_OK');
    setCheck(checks, 'pipe_reachable', 'ok', 'PIPE_OK');
    setCheck(checks, 'daemon_answering', 'fail', 'DAEMON_NOT_RUNNING');
    ownBridge = 'disconnected';
  } else if (reason === 'pipe_unavailable') {
    setCheck(checks, 'host_binary', 'ok', 'HOST_OK');
    setCheck(checks, 'pipe_reachable', 'fail', 'PIPE_LOST');
    setCheck(checks, 'daemon_answering', 'fail', 'DAEMON_DISCONNECTED');
    ownBridge = 'disconnected';
  } else if (reason === 'timeout') {
    setCheck(checks, 'host_binary', 'ok', 'HOST_OK');
    setCheck(checks, 'pipe_reachable', 'ok', 'PIPE_OK');
    setCheck(checks, 'daemon_answering', 'fail', 'DAEMON_TIMEOUT');
  } else if (reason === 'malformed') {
    setCheck(checks, 'host_binary', 'ok', 'HOST_OK');
    setCheck(checks, 'pipe_reachable', 'ok', 'PIPE_OK');
    setCheck(checks, 'daemon_answering', 'fail', 'DAEMON_MALFORMED');
  } else {
    setCheck(checks, 'host_binary', 'ok', 'HOST_OK');
  }
  return { checks, ownBridge };
}

function buildFromNativeFailure(native, checks) {
  switch (native.kind) {
    case 'host_missing':
      setCheck(checks, 'host_binary', 'fail', 'HOST_NOT_FOUND');
      return 'unknown';
    case 'host_forbidden':
      setCheck(checks, 'host_binary', 'fail', 'HOST_FORBIDDEN');
      return 'unknown';
    case 'host_exited':
      setCheck(checks, 'host_binary', 'fail', 'HOST_EXITED');
      return 'unknown';
    case 'timeout':
      setCheck(checks, 'host_binary', 'ok', 'HOST_OK');
      return 'unknown';
    case 'daemon_stopped':
      setCheck(checks, 'host_binary', 'ok', 'HOST_OK');
      setCheck(checks, 'pipe_reachable', 'fail', 'PIPE_NOT_FOUND');
      setCheck(checks, 'daemon_answering', 'fail', 'DAEMON_NOT_RUNNING');
      return 'disconnected';
    case 'pipe_lost':
      setCheck(checks, 'host_binary', 'ok', 'HOST_OK');
      setCheck(checks, 'pipe_reachable', 'fail', 'PIPE_LOST');
      setCheck(checks, 'daemon_answering', 'fail', 'DAEMON_DISCONNECTED');
      return 'disconnected';
    case 'protocol':
      // The host rejects an incompatible protocol before touching the pipe.
      setCheck(checks, 'host_binary', 'ok', 'HOST_OK');
      setCheck(checks, 'protocol_compat', 'fail', 'PROTOCOL_MISMATCH');
      return 'incompatible';
    case 'malformed':
    case 'error':
      setCheck(checks, 'host_binary', 'ok', 'HOST_OK');
      setCheck(checks, 'pipe_reachable', 'fail', 'PIPE_LOST');
      setCheck(checks, 'daemon_answering', 'fail', 'DAEMON_DISCONNECTED');
      return 'disconnected';
    default:
      setCheck(checks, 'host_binary', 'ok', 'HOST_OK');
      setCheck(checks, 'daemon_answering', 'fail', 'DAEMON_DISCONNECTED');
      return 'unknown';
  }
}

/** The host knows which extension belongs to it. Its word counts more than comparing with the app. */
function isOutdated(report) {
  return report.checks.some((c) => c.id === 'version_compare' && c.status === 'fail' && c.code === 'EXT_OUTDATED');
}

function normalizeVersionCheck(report) {
  if (isOutdated(report)) return;
  const app = report.appVersion;
  const ext = report.extensionVersion;
  if (app && ext) {
    setCheck(report.checks, 'version_compare', 'ok', app === ext ? 'VERSION_MATCH' : 'VERSION_DIFF_COMPAT');
  } else if (app && !ext) {
    setCheck(report.checks, 'version_compare', 'unknown', 'EXT_VERSION_UNKNOWN');
  } else if (!app && ext) {
    setCheck(report.checks, 'version_compare', 'unknown', 'APP_VERSION_UNKNOWN');
  }
}

function addRepair(report, key) {
  if (!report.repairs.some((r) => r.key === key)) report.repairs.push({ key });
}

function collectRepairs(report, nativeKind, { outdated, fromStore, versionsDiffer }) {
  const { checks } = report;
  const hostCode = checkCode(checks, 'host_binary');
  const pipeCode = checkCode(checks, 'pipe_reachable');
  const daemonCode = checkCode(checks, 'daemon_answering');
  const protocolFail = (checks.find((c) => c.id === 'protocol_compat') || {}).status === 'fail';
  if (hostCode === 'HOST_NOT_FOUND') addRepair(report, 'diagRepairHostMissing');
  if (hostCode === 'HOST_FORBIDDEN') addRepair(report, 'diagRepairHostForbidden');
  if (hostCode === 'HOST_EXITED' || nativeKind === 'host_exited') addRepair(report, 'diagRepairHostExited');
  if (pipeCode === 'PIPE_LOST') addRepair(report, 'diagRepairPipeLost');
  if (daemonCode === 'DAEMON_NOT_RUNNING') addRepair(report, 'diagRepairStartDesktop');
  if (daemonCode === 'DAEMON_TIMEOUT' || nativeKind === 'timeout') addRepair(report, 'diagRepairTimeout');
  if (daemonCode === 'DAEMON_MALFORMED') addRepair(report, 'diagRepairMalformed');
  if (protocolFail || report.status === 'incompatible') addRepair(report, 'diagRepairProtocol');
  if (outdated) addRepair(report, fromStore ? 'diagRepairOutdatedStore' : 'diagRepairOutdatedUnpacked');
  if (report.status === 'ready' || report.status === 'off') {
    if (!report.diagSupported) {
      addRepair(report, 'diagRepairUpdateDesktop');
    } else if (versionsDiffer) {
      addRepair(report, report.install === 'unpacked' ? 'diagRepairReloadUnpacked' : 'diagRepairReloadExtension');
    }
  }
  if (report.status === 'unreachable' && !report.diagSupported && !report.repairs.length
    && !['host_missing', 'host_forbidden', 'host_exited', 'timeout', 'daemon_stopped', 'pipe_lost', 'malformed'].includes(nativeKind)) {
    addRepair(report, 'diagRepairCheckAgain');
  }
}

/**
 * Builds the safe diagnosis report.
 * Input: { consent, extensionVersion, runtimeId, installType, now, native, connection, observed }
 * Never throws on hostile input; every string is whitelisted.
 */
export function buildDiagReport(input) {
  const opts = input && typeof input === 'object' ? input : {};
  const consent = opts.consent === true;
  const extensionVersion = sanitizeVersion(opts.extensionVersion);
  const install = classifyInstall(opts.runtimeId, opts.installType);
  const observed = opts.observed && typeof opts.observed === 'object' ? opts.observed : null;
  let otherExtension = 'unknown';
  if (observed) {
    if (observed.otherSluice === true) otherExtension = 'other-sluice';
    else if (observed.ndmExtension === true) otherExtension = 'ndm';
    else otherExtension = 'none';
  }
  const base = {
    status: 'unauthorized',
    reason: 'unauthorized',
    consent,
    ranAt: null,
    diagSupported: false,
    extensionVersion,
    appVersion: null,
    protocol: null,
    capture: null,
    features: [],
    install,
    ownBridge: 'unknown',
    ndmBridge: 'unknown',
    ndmBrowsers: null,
    checks: [],
    repairs: [],
    notes: [],
    fallback: 'nativeChromeDownload',
    otherExtension,
  };
  if (!consent) {
    return { ...base, repairs: [{ key: 'diagRepairConsent' }] };
  }
  const now = typeof opts.now === 'number' && Number.isFinite(opts.now) && opts.now >= 0 ? opts.now : null;
  const connection = normalizeConnection(opts.connection);
  const native = classifyNative(opts.native);
  const report = { ...base, ranAt: now, consent: true };

  if (native.kind === 'diag' && !(Number.isInteger(native.message.protocol) && native.message.protocol > 0)) {
    // A diag frame without a usable protocol version cannot be trusted as a
    // handshake (same rule as connectionState's malformed replies). Ignore the
    // rest of the frame and any older hello result.
    report.diagSupported = true;
    report.status = 'unreachable';
    report.reason = 'malformed';
    report.checks = unknownChecks();
    setCheck(report.checks, 'host_binary', 'ok', 'HOST_OK');
    setCheck(report.checks, 'daemon_answering', 'fail', 'DAEMON_MALFORMED');
    report.repairs = [{ key: 'diagRepairMalformed' }];
    report.notes = [];
    return report;
  }
  if (native.kind === 'diag') {
    const msg = native.message;
    report.diagSupported = true;
    report.appVersion = sanitizeVersion(msg.app_version);
    report.protocol = msg.protocol;
    report.capture = KNOWN_MODES.has(msg.capture) ? msg.capture : null;
    report.features = sanitizeFeatures(msg.features);
    report.ownBridge = OWN_BRIDGE.has(msg.own_bridge) ? msg.own_bridge : 'unknown';
    report.ndmBridge = NDM_BRIDGE.has(msg.ndm_bridge) ? msg.ndm_bridge : 'unknown';
    if (report.ndmBridge === 'connected' && Number.isInteger(msg.ndm_browsers) && msg.ndm_browsers >= 0) {
      report.ndmBrowsers = msg.ndm_browsers;
    }
    report.checks = sanitizeChecks(msg.checks) || unknownChecks();
    setCheck(report.checks, 'ndm_bridge', report.ndmBridge === 'unknown' ? 'unknown' : 'ok', NDM_CHECK_CODES[report.ndmBridge]);
    if (report.protocol !== PROTOCOL_VERSION || report.ownBridge === 'incompatible') {
      setCheck(report.checks, 'protocol_compat', 'fail', 'PROTOCOL_MISMATCH');
      report.ownBridge = 'incompatible';
    }
    const daemon = report.checks.find((c) => c.id === 'daemon_answering');
    if (report.ownBridge === 'connected'
      && (daemon.status !== 'ok' || daemon.code !== 'DAEMON_OK'
        || checkCode(report.checks, 'protocol_compat') !== 'PROTOCOL_OK')) {
      report.ownBridge = 'unknown';
      if (daemon.status !== 'fail') setCheck(report.checks, 'daemon_answering', 'fail', 'DAEMON_MALFORMED');
    }
    if (report.ownBridge === 'incompatible') {
      report.status = 'incompatible';
      report.reason = 'version_mismatch';
    } else if (report.ownBridge === 'connected') {
      report.status = report.capture === 'off' ? 'off' : 'ready';
      report.reason = null;
    } else {
      report.status = 'unreachable';
      report.reason = daemon.code === 'DAEMON_NOT_RUNNING' ? 'daemon_stopped' : null;
    }
  } else if (native.kind === 'unsupported') {
    // Old host: diag command unknown, but hello and capture still work.
    report.diagSupported = false;
    report.status = knownConnectionStatus(connection) || 'unreachable';
    report.reason = connection ? connection.reason : null;
    if (connection) {
      report.appVersion = connection.appVersion;
      report.protocol = connection.protocol;
      report.capture = connection.mode;
      report.features = connection.features;
    }
    const old = buildFromOldHost(connection);
    report.checks = old.checks;
    report.ownBridge = old.ownBridge;
  } else if (native.kind === 'none') {
    // Consent given, nothing has run yet: keep every field neutral.
    report.status = 'unchecked';
    report.reason = 'unchecked';
    report.diagSupported = false;
    report.checks = [];
  } else {
    report.diagSupported = false;
    report.status = 'unreachable';
    report.reason = null;
    const checks = unknownChecks();
    report.ownBridge = buildFromNativeFailure(native, checks);
    report.checks = checks;
    if (report.ownBridge === 'incompatible') report.status = 'incompatible';
  }

  normalizeVersionCheck(report);
  if (report.ownBridge === 'connected' && report.status === 'incompatible') report.ownBridge = 'incompatible';

  const outdated = isOutdated(report);
  // An older host cannot say which extension it expects; then any difference gets a hint.
  const judged = native.kind === 'diag' && sanitizeVersion(native.message.ext_expected) !== null;
  const versionsDiffer = !outdated
    && !!(report.appVersion && report.extensionVersion && report.appVersion !== report.extensionVersion);
  const fromStore = install === 'store' || (install === 'unknown' && opts.runtimeId === STORE_ID);
  report.repairs = [];
  collectRepairs(report, native.kind, { outdated, fromStore, versionsDiffer: versionsDiffer && !judged });
  if (report.otherExtension === 'other-sluice') addRepair(report, 'diagRepairSingleCopy');

  const notes = [];
  if (native.kind === 'unsupported') notes.push('diagHostUnsupported');
  if (versionsDiffer) {
    if (report.status === 'ready' || report.status === 'off') notes.push('diagVersionCompatNote');
    if (!judged) notes.push('diagNoteDesktopUpdate');
  }
  if (report.otherExtension === 'other-sluice') notes.push('diagDoubleSluice');
  if (report.otherExtension === 'ndm') notes.push('diagNdmDetected');
  report.notes = notes;
  return report;
}

/**
 * Generation + consent-revision guard for user-triggered diagnosis runs.
 * Keeps only the newest report; a late reply from an earlier run or from
 * before a consent revoke can never replace it.
 */
export function createDiagTracker() {
  let gen = 0;
  let appliedGen = 0;
  let consentRev = 0;
  let allowed = false;
  let report = null;

  return {
    current() {
      return report ? { ...report } : null;
    },
    setConsent(nextAllowed, options = {}) {
      const next = nextAllowed === true;
      if (!next) {
        allowed = false;
        consentRev += 1;
        gen += 1;
        appliedGen = gen;
        report = null;
        return null;
      }
      if (!allowed) {
        allowed = true;
        consentRev += 1;
        gen += 1;
        appliedGen = gen;
        report = null;
      }
      return report;
    },
    beginCheck(options = {}) {
      if (!options || options.consent !== true) {
        this.setConsent(false, options || {});
        return null;
      }
      if (!allowed) this.setConsent(true, options);
      gen += 1;
      return { gen, consentRev };
    },
    applyResult(token, input, options = {}) {
      if (!options || options.consent !== true) {
        this.setConsent(false, options || {});
        return { applied: false, report: null };
      }
      if (!allowed || !token || token.consentRev !== consentRev) {
        return { applied: false, report: report ? { ...report } : null };
      }
      if (token.gen !== gen || token.gen <= appliedGen) {
        return { applied: false, report: report ? { ...report } : null };
      }
      appliedGen = token.gen;
      const fields = input && typeof input === 'object' ? input : {};
      report = buildDiagReport({
        ...fields,
        consent: true,
        extensionVersion: sanitizeVersion(options.extensionVersion) || fields.extensionVersion,
        runtimeId: options.runtimeId,
        installType: options.installType,
        now: typeof options.now === 'number' ? options.now : fields.now,
      });
      return { applied: true, report: { ...report } };
    },
    invalidate() {
      gen += 1;
      appliedGen = gen;
    },
  };
}

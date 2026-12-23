// Pure connection state normalization and race guard for the native bridge.
// No chrome.* APIs so every branch runs under node --test.

import { PROTOCOL_VERSION } from './capture.js';

const KNOWN_MODES = ['ask', 'direct', 'off'];

const MAX_VERSION_LEN = 32;
const MAX_FEATURES = 32;
const VERSION_RE = /^[A-Za-z0-9][A-Za-z0-9._+-]*$/;
const FEATURE_RE = /^[a-z0-9_-]{1,32}$/;
const PROTOCOL_MISMATCH_RE = /协议版本|protocol\s*version/i;

function sanitizeVersion(value) {
  if (typeof value !== 'string') return null;
  const trimmed = value.trim();
  if (!trimmed || trimmed.length > MAX_VERSION_LEN) return null;
  if (!VERSION_RE.test(trimmed)) return null;
  return trimmed;
}

function sanitizeFeatures(value) {
  if (!Array.isArray(value)) return [];
  const seen = new Set();
  const out = [];
  for (const item of value) {
    if (typeof item !== 'string') continue;
    if (!FEATURE_RE.test(item)) continue;
    if (seen.has(item)) continue;
    seen.add(item);
    out.push(item);
    if (out.length >= MAX_FEATURES) break;
  }
  return out;
}

function sanitizeMode(value) {
  if (typeof value !== 'string') return null;
  return KNOWN_MODES.includes(value) ? value : null;
}

function sanitizeTimestamp(value) {
  if (typeof value === 'number' && Number.isFinite(value) && value >= 0) return value;
  return Date.now();
}

function makeState({
  status,
  appVersion = null,
  extensionVersion = null,
  protocol = null,
  mode = null,
  features = [],
  checkedAt = null,
  reason = null,
}) {
  return {
    status,
    appVersion,
    extensionVersion,
    protocol,
    mode,
    features,
    checkedAt,
    reason,
  };
}

function normalizeErrorReply(errorObj) {
  if (!errorObj || typeof errorObj !== 'object' || Array.isArray(errorObj)) {
    return { status: 'unreachable', reason: 'error' };
  }
  const kind = typeof errorObj.kind === 'string' ? errorObj.kind : '';
  const message = typeof errorObj.message === 'string' ? errorObj.message : '';
  const code = typeof errorObj.code === 'string' ? errorObj.code : '';
  if (code === 'incompatible' || (kind === 'invalid_input' && PROTOCOL_MISMATCH_RE.test(message))) {
    return { status: 'incompatible', reason: 'version_mismatch' };
  }
  if (kind === 'not_found') {
    return { status: 'unreachable', reason: 'daemon_stopped' };
  }
  if (kind === 'io') {
    return { status: 'unreachable', reason: 'pipe_unavailable' };
  }
  return { status: 'unreachable', reason: 'error' };
}

function isPlainObject(value) {
  return !!value && typeof value === 'object' && !Array.isArray(value);
}

/**
 * Converts a hello reply or host error descriptor into the normalized state:
 * { status, appVersion, extensionVersion, protocol, mode, features, checkedAt, reason }.
 * Never leaks raw error messages, URLs, paths, or cookies.
 */
export function connectionState(input, options = {}) {
  const consent = options && options.consent === true;
  const extensionVersion = sanitizeVersion(options ? options.extensionVersion : null);
  if (!consent) {
    return makeState({ status: 'unauthorized', extensionVersion, reason: 'unauthorized' });
  }
  if (input === null || input === undefined) {
    return makeState({ status: 'unchecked', extensionVersion, reason: 'unchecked' });
  }
  const checkedAt = sanitizeTimestamp(options ? options.now : undefined);

  if (input instanceof Error) {
    return makeState({ status: 'unreachable', extensionVersion, checkedAt, reason: 'error' });
  }
  if (!isPlainObject(input)) {
    return makeState({ status: 'unreachable', extensionVersion, checkedAt, reason: 'malformed' });
  }

  // Unwrap `{ outcome, message, reason }` returned by host.js checkHost().
  if (input.reply === undefined && typeof input.outcome === 'string') {
    if (input.outcome === 'timeout') {
      return makeState({ status: 'unreachable', extensionVersion, checkedAt, reason: 'timeout' });
    }
    if (input.outcome === 'disconnect') {
      const reason = input.reason === 'forbidden'
        ? 'forbidden'
        : input.reason === 'missing_host'
          ? 'missing_host'
          : 'host_exited';
      return makeState({ status: 'unreachable', extensionVersion, checkedAt, reason });
    }
    if (input.outcome === 'invalid') {
      return makeState({ status: 'unreachable', extensionVersion, checkedAt, reason: 'malformed' });
    }
    if (input.outcome === 'incompatible') {
      return makeState({ status: 'incompatible', extensionVersion, checkedAt, reason: 'version_mismatch' });
    }
    if (input.outcome === 'error') {
      if (isPlainObject(input.message) && input.message.reply === 'error') {
        const mapped = normalizeErrorReply(input.message.error);
        return makeState({
          status: mapped.status,
          extensionVersion,
          checkedAt,
          reason: mapped.reason,
        });
      }
      return makeState({ status: 'unreachable', extensionVersion, checkedAt, reason: 'error' });
    }
    if ((input.outcome === 'other' || input.outcome === 'hello')
      && isPlainObject(input.message)
      && input.message.reply === 'hello') {
      return connectionState(input.message, options);
    }
    return makeState({ status: 'unreachable', extensionVersion, checkedAt, reason: 'malformed' });
  }

  if (input.reply === 'error') {
    const mapped = normalizeErrorReply(input.error);
    return makeState({
      status: mapped.status,
      extensionVersion,
      checkedAt,
      reason: mapped.reason,
    });
  }

  if (input.reply !== 'hello') {
    return makeState({ status: 'unreachable', extensionVersion, checkedAt, reason: 'malformed' });
  }

  // A hello reply must carry a positive integer protocol version.
  const protocol = input.version;
  if (typeof protocol !== 'number' || !Number.isInteger(protocol) || protocol <= 0) {
    return makeState({ status: 'unreachable', extensionVersion, checkedAt, reason: 'malformed' });
  }

  if (input.app_version !== undefined && input.app_version !== null && typeof input.app_version !== 'string') {
    return makeState({ status: 'unreachable', extensionVersion, checkedAt, reason: 'malformed' });
  }
  if (input.capture !== undefined && input.capture !== null && typeof input.capture !== 'string') {
    return makeState({ status: 'unreachable', extensionVersion, checkedAt, reason: 'malformed' });
  }

  const appVersion = sanitizeVersion(input.app_version);
  const mode = sanitizeMode(input.capture);
  const features = sanitizeFeatures(input.features);

  if (protocol !== PROTOCOL_VERSION) {
    return makeState({
      status: 'incompatible',
      appVersion,
      extensionVersion,
      protocol,
      mode,
      features: [],
      checkedAt,
      reason: 'version_mismatch',
    });
  }

  if (mode === 'off') {
    return makeState({
      status: 'off',
      appVersion,
      extensionVersion,
      protocol,
      mode,
      features,
      checkedAt,
      reason: null,
    });
  }

  return makeState({
    status: 'ready',
    appVersion,
    extensionVersion,
    protocol,
    mode,
    features,
    checkedAt,
    reason: null,
  });
}

/** True only when connected on a compatible protocol and the feature is explicitly listed. */
export function hasFeature(state, name) {
  if (!state || typeof name !== 'string') return false;
  if (state.status !== 'ready' && state.status !== 'off') return false;
  return Array.isArray(state.features) && state.features.includes(name);
}

/**
 * Monotonic generation guard for read-only connection checks.
 * Ensures:
 * - ready is never recorded without a valid reply after consent
 * - a late reply from an earlier check never replaces a newer result
 * - revoking consent invalidates all in-flight checks even if re-enabled
 */
export function createCheckTracker() {
  let gen = 0;
  let appliedGen = 0;
  let consentRev = 0;
  let allowed = false;
  let currentState = makeState({ status: 'unauthorized', reason: 'unauthorized' });

  return {
    current() {
      return { ...currentState, features: [...currentState.features] };
    },
    setConsent(nextAllowed, options = {}) {
      const extensionVersion = sanitizeVersion(options.extensionVersion);
      const next = nextAllowed === true;
      if (!next) {
        allowed = false;
        consentRev += 1;
        gen += 1;
        appliedGen = gen;
        currentState = makeState({ status: 'unauthorized', extensionVersion, reason: 'unauthorized' });
        return this.current();
      }
      if (!allowed) {
        allowed = true;
        consentRev += 1;
        gen += 1;
        appliedGen = gen;
        currentState = makeState({ status: 'unchecked', extensionVersion, reason: 'unchecked' });
      }
      return this.current();
    },
    beginCheck(options = {}) {
      const extensionVersion = sanitizeVersion(options.extensionVersion);
      if (!options || options.consent !== true) {
        this.setConsent(false, { extensionVersion });
        return null;
      }
      if (!allowed) {
        this.setConsent(true, { extensionVersion });
      }
      gen += 1;
      return { gen, consentRev };
    },
    applyResult(token, input, options = {}) {
      const extensionVersion = sanitizeVersion(options.extensionVersion);
      if (!options || options.consent !== true) {
        const state = this.setConsent(false, { extensionVersion });
        return { applied: false, state };
      }
      if (!allowed || !token || token.consentRev !== consentRev) {
        return { applied: false, state: this.current() };
      }
      if (token.gen !== gen || token.gen <= appliedGen) {
        return { applied: false, state: this.current() };
      }
      appliedGen = token.gen;
      currentState = connectionState(input, {
        consent: true,
        extensionVersion,
        now: options.now,
      });
      return { applied: true, state: this.current() };
    },
    invalidate() {
      gen += 1;
      appliedGen = gen;
    },
  };
}

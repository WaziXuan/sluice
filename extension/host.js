// Native messaging client for sluice-host. One connection per request keeps the
// capture path free of stale ports after a service worker restart.

import { CAPTURE_TIMEOUT_MS, HOST_NAME, PROTOCOL_VERSION, START_TIMEOUT_MS, hostReplyOutcome } from './lib/capture.js';

let seqCounter = 0;
const MAX_ACTIVE_CAPTURES = 4;
const MAX_WAITING_CAPTURES = 64;
let activeCaptures = 0;
const waitingCaptures = [];

/** One of the few places at the app, in order of arrival; false when too many wait already. */
async function takePlace() {
  if (activeCaptures < MAX_ACTIVE_CAPTURES) {
    activeCaptures += 1;
    return true;
  }
  if (waitingCaptures.length >= MAX_WAITING_CAPTURES) return false;
  await new Promise((go) => { waitingCaptures.push(go); });
  return true;
}

function leavePlace() {
  const next = waitingCaptures.shift();
  // The place passes on without being free in between.
  if (next) next();
  else activeCaptures -= 1;
}

function nextSeq() {
  seqCounter += 1;
  return seqCounter;
}

function request(command, timeoutMs, signal, captureIntent) {
  return new Promise((resolve) => {
    let port = null;
    let settled = false;
    let timer = null;
    const abort = () => finish({ outcome: 'cancelled' });
    const finish = (result) => {
      if (settled) return;
      settled = true;
      if (timer !== null) clearTimeout(timer);
      signal?.removeEventListener('abort', abort);
      if (port) {
        try {
          port.disconnect();
        } catch {
          // port already disconnected
        }
      }
      resolve(result);
    };
    if (signal?.aborted) {
      abort();
      return;
    }
    try {
      port = chrome.runtime.connectNative(HOST_NAME);
    } catch {
      finish({ outcome: 'error' });
      return;
    }
    let seq = nextSeq();
    let negotiating = !!captureIntent;
    let correlation;
    signal?.addEventListener('abort', abort, { once: true });
    const startTimer = (limit) => {
      clearTimeout(timer);
      timer = setTimeout(() => finish({ outcome: 'timeout', correlation }), limit);
    };
    startTimer(negotiating ? timeoutMs + START_TIMEOUT_MS : timeoutMs);
    port.onMessage.addListener((message) => {
      if (!message || typeof message !== 'object' || Array.isArray(message)) return;
      if ((negotiating || correlation || signal || command.cmd === 'diag' || message.seq !== undefined)
        && message.seq !== seq) return;
      if (negotiating) {
        const outcome = hostReplyOutcome(message);
        if (outcome === 'ignore') return;
        if (message.reply !== 'hello' || outcome !== 'other'
          || (message.version !== undefined && message.version !== PROTOCOL_VERSION)) {
          finish({ outcome: outcome === 'error' ? 'error' : 'invalid' });
          return;
        }
        negotiating = false;
        const features = Array.isArray(message.features) ? message.features : [];
        if ((captureIntent.retry && !features.includes('corr'))
          || (captureIntent.selection && !features.includes('track'))
          || (captureIntent.sound && !features.includes('sound'))
          || (captureIntent.relink && !features.includes('relink'))
          || (captureIntent.saveAnyway && !features.includes('corr'))) {
          finish({ outcome: captureIntent.retry ? 'unknown' : 'unsupported' });
          return;
        }
        const capture = { ...command.capture };
        if (features.includes('corr') && !captureIntent.relink) {
          correlation = captureIntent.id;
          capture.correlation = correlation;
          if (captureIntent.saveAnyway) capture.save_anyway = true;
        }
        if (captureIntent.selection) {
          capture.variant = captureIntent.selection.variant;
          if (captureIntent.selection.track) capture.track = captureIntent.selection.track;
        }
        if (captureIntent.sound) capture.request = { ...capture.request, sound: captureIntent.sound };
        if (features.includes('site') && captureIntent.site) capture.site = captureIntent.site;
        if (features.includes('site_override') && capture.site && captureIntent.siteMode) {
          capture.site_mode = captureIntent.siteMode;
        }
        if (features.includes('quiet') && captureIntent.quiet) capture.quiet = true;
        if (captureIntent.relink) capture.relink = captureIntent.relink;
        seq = nextSeq();
        // The app looks at the file before it answers. Starting the host must not use up that time.
        startTimer(timeoutMs);
        try {
          port.postMessage({ seq, cmd: 'capture', capture });
        } catch {
          finish({ outcome: 'error', correlation });
        }
        return;
      }
      if (command.cmd === 'diag' && message.reply === 'diag'
        && (message.type === undefined || message.type === 'reply')) {
        finish({ outcome: 'other', message });
        return;
      }
      const outcome = captureIntent?.relink && message.reply === 'ok' ? 'invalid'
        : correlation && message.reply === 'error' && ['timeout', 'io'].includes(message.error?.kind)
        ? 'timeout' : hostReplyOutcome(message, correlation);
      if (outcome === 'ignore') return;
      finish({ outcome, message, correlation });
    });
    port.onDisconnect.addListener(() => {
      // Reading lastError stops Chrome from logging an unchecked error.
      // Only map it to a fixed safe reason; never expose the raw text.
      const err = chrome.runtime.lastError;
      const text = err && typeof err.message === 'string' ? err.message : '';
      const reason = /forbidden|not allowed/i.test(text)
        ? 'forbidden'
        : /not found/i.test(text)
          ? 'missing_host'
          : 'host_exited';
      finish({ outcome: 'disconnect', reason, correlation });
    });
    try {
      port.postMessage(negotiating
        // A download may start Sluice, unless the user has ended it.
        ? { seq, cmd: 'hello', version: PROTOCOL_VERSION, start: true }
        : { seq, ...command });
    } catch {
      finish({ outcome: 'error' });
    }
  });
}

/** Read-only handshake returning the raw `{ outcome, message, reason }` result. */
export async function checkHost(timeoutMs = 1200) {
  const result = await request({ cmd: 'hello', version: PROTOCOL_VERSION }, timeoutMs);
  return result || { outcome: 'error' };
}

/** Returns `Reply::Hello`'s fields, or null when the host is unreachable. */
export async function hello(timeoutMs = 1200) {
  const result = await checkHost(timeoutMs);
  const message = result.message;
  if (message && message.reply === 'hello') return message;
  return null;
}

/**
 * Returns `{ outcome, message }`; `outcome === 'accept'` means Sluice took the task.
 * The time limit starts when it is this capture's turn. `options.wanted` is asked then
 * whether there is still something to hand over.
 */
export async function sendCapture(capture, timeoutMs = CAPTURE_TIMEOUT_MS, options = {}) {
  const { wanted, ...intent } = options;
  if (!(await takePlace())) return { outcome: 'busy' };
  try {
    if (wanted && !(await wanted())) return { outcome: 'gone' };
    return await sendCaptureWithRetry(capture, timeoutMs, intent);
  } finally {
    leavePlace();
  }
}

async function sendCaptureWithRetry(capture, timeoutMs, options) {
  const command = { cmd: 'capture', capture };
  const intent = { ...options, id: crypto.randomUUID() };
  const first = await request(command, timeoutMs, undefined, intent);
  if (!first.correlation || !['timeout', 'disconnect', 'invalid', 'unknown'].includes(first.outcome)) {
    return first;
  }
  const retry = await request(command, timeoutMs, undefined, { ...intent, retry: true });
  if (['accept', 'decline', 'candidate'].includes(retry.outcome)) return retry;
  return { outcome: 'unknown', correlation: intent.id };
}

/** Returns `{ outcome, message }` for `Command::Get`. */
export function getTask(id, timeoutMs = 1500) {
  return request({ cmd: 'get', id }, timeoutMs);
}

/**
 * Side-effect-free diagnosis request (Task 06 batch 2). `extVersion` is only
 * used by newer hosts; an older host answers with an unsupported-command error.
 */
export function diagHost(extVersion, timeoutMs = 1500) {
  return requestDiagnosis(extVersion, undefined, timeoutMs);
}

export function requestDiagnosis(extVersion, signal, timeoutMs = 1500) {
  const command = { cmd: 'diag', version: PROTOCOL_VERSION };
  if (typeof extVersion === 'string' && extVersion !== '') command.ext_version = extVersion;
  return request(command, timeoutMs, signal);
}

export function checkDiagnosticHello(signal) {
  return request({ cmd: 'hello', version: PROTOCOL_VERSION }, 1200, signal);
}

export function isUnsupportedDiag(result) {
  const frame = result?.message;
  if (result?.outcome === 'other' && frame?.reply === 'hello') return true;
  return result?.outcome === 'error' && frame?.reply === 'error'
    && frame.error?.kind === 'invalid_input' && typeof frame.error.message === 'string'
    && /^(?:拒绝执行：)?(?:不支持的命令|(?:unsupported|unknown) command)(?::?\s+diag)?$/i.test(frame.error.message);
}

export { CAPTURE_TIMEOUT_MS };

// Native messaging client for sluice-host. Only `hello`, `capture`, `get` are
// used; the host rejects anything else. One connection per request keeps the
// capture path free of stale ports after a service worker restart.

import { CAPTURE_TIMEOUT_MS, HOST_NAME, PROTOCOL_VERSION, hostReplyOutcome } from './lib/capture.js';

let seqCounter = 0;

function nextSeq() {
  seqCounter += 1;
  return seqCounter;
}

function request(command, timeoutMs) {
  return new Promise((resolve) => {
    let port = null;
    let settled = false;
    let timer = null;
    const finish = (result) => {
      if (settled) return;
      settled = true;
      if (timer !== null) clearTimeout(timer);
      if (port) {
        try {
          port.disconnect();
        } catch {
          // port already disconnected
        }
      }
      resolve(result);
    };
    try {
      port = chrome.runtime.connectNative(HOST_NAME);
    } catch {
      finish({ outcome: 'error' });
      return;
    }
    const seq = nextSeq();
    timer = setTimeout(() => finish({ outcome: 'timeout' }), timeoutMs);
    port.onMessage.addListener((message) => {
      if (!message || typeof message !== 'object' || Array.isArray(message)) return;
      if (message.seq !== undefined && message.seq !== seq) return;
      const outcome = hostReplyOutcome(message);
      if (outcome === 'ignore') return;
      finish({ outcome, message });
    });
    port.onDisconnect.addListener(() => {
      // Reading lastError stops Chrome from logging an unchecked error.
      void chrome.runtime.lastError;
      finish({ outcome: 'disconnect' });
    });
    try {
      port.postMessage({ seq, ...command });
    } catch {
      finish({ outcome: 'error' });
    }
  });
}

/** Returns `Reply::Hello`'s fields, or null when the host is unreachable. */
export async function hello(timeoutMs = 1200) {
  const result = await request({ cmd: 'hello', version: PROTOCOL_VERSION }, timeoutMs);
  const message = result.message;
  if (message && message.reply === 'hello') return message;
  return null;
}

/** Returns `{ outcome, message }`; `outcome === 'accept'` means Sluice took the task. */
export function sendCapture(capture, timeoutMs = CAPTURE_TIMEOUT_MS) {
  return request({ cmd: 'capture', capture }, timeoutMs);
}

/** Returns `{ outcome, message }` for `Command::Get`. */
export function getTask(id, timeoutMs = 1500) {
  return request({ cmd: 'get', id }, timeoutMs);
}

export { CAPTURE_TIMEOUT_MS };

// The user's agreement, given on the welcome page. Until then nothing is observed,
// read or handed over. `rev` goes up when the extension starts to use more data.

export const CONSENT_KEY = 'consent';
export const CONSENT_REV = 1;

let allowed = null; // null: not read yet
let reading = null;

export function isAllowed() {
  if (allowed !== null) return Promise.resolve(allowed);
  if (!reading) {
    reading = chrome.storage.local.get(CONSENT_KEY)
      .then((stored) => {
        // An answer given while this was being read wins.
        if (allowed === null) allowed = !!stored && stored[CONSENT_KEY] === CONSENT_REV;
        return allowed;
      })
      .catch(() => {
        reading = null;
        return false;
      });
  }
  return reading;
}

/**
 * Runs `fn` if the user agreed: at once when that is known, else after reading it, so
 * that the event which woke the worker is not lost.
 */
export function whenAllowed(fn) {
  return (...args) => {
    if (allowed === true) {
      fn(...args);
    } else if (allowed === null) {
      isAllowed().then((yes) => {
        if (yes) fn(...args);
      });
    }
  };
}

export async function setAllowed(yes) {
  allowed = yes;
  if (yes) {
    await chrome.storage.local.set({ [CONSENT_KEY]: CONSENT_REV });
  } else {
    await chrome.storage.local.remove(CONSENT_KEY);
  }
}

export function openWelcome() {
  return chrome.tabs.create({ url: chrome.runtime.getURL('welcome/welcome.html') });
}

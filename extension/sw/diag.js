// Service-worker side of the full connection diagnosis (Task 06 batch 2).
// User-triggered only: no timers, no startup run. Consent is checked before
// any native call; the report is cleared when consent is revoked.

import { buildDiagReport, classifyObservedExtension, createDiagTracker } from '../lib/diag.js';
import { checkDiagnosticHello, isUnsupportedDiag, requestDiagnosis } from '../host.js';
import { connectionState } from '../lib/connection.js';

export const DIAG_OBSERVED_KEY = 'diagObservedExtensions';

function emptyObserved() {
  return { otherSluice: false, ndmExtension: false };
}

/**
 * `deps`: { storage (chrome.storage.session), isAllowed, getExtensionVersion,
 * getRuntimeId, now }
 */
export function createDiagService(deps) {
  const tracker = createDiagTracker();
  let inFlight = null;
  let observed = emptyObserved();
  let observedLoaded = false;
  let consentRev = 0;

  function ctx(installType) {
    return {
      extensionVersion: deps.getExtensionVersion(),
      runtimeId: deps.getRuntimeId(),
      installType,
    };
  }

  async function readInstallType() {
    try {
      // Reading this extension's own info does not require the management permission.
      return (await chrome.management?.getSelf())?.installType;
    } catch {
      return undefined;
    }
  }

  function unauthorized() {
    return buildDiagReport({ consent: false, ...ctx() });
  }

  async function loadObserved() {
    if (observedLoaded) return observed;
    observedLoaded = true;
    try {
      const stored = await deps.storage.get(DIAG_OBSERVED_KEY);
      const value = stored && stored[DIAG_OBSERVED_KEY];
      if (value && typeof value === 'object') {
        observed = {
          otherSluice: value.otherSluice === true,
          ndmExtension: value.ndmExtension === true,
        };
      }
    } catch {
      // storage unavailable: stay with an empty observation set
    }
    return observed;
  }

  /** Records that a browser download was created by another known extension id. */
  function noteDownload(item) {
    const kind = classifyObservedExtension(
      item && item.byExtensionId,
      deps.getRuntimeId(),
    );
    if (!kind) return;
    if (kind === 'other-sluice') observed.otherSluice = true;
    if (kind === 'ndm') observed.ndmExtension = true;
    observedLoaded = true;
    try {
      deps.storage.set({ [DIAG_OBSERVED_KEY]: { ...observed } }).catch(() => {});
    } catch {
      // ignore storage failure
    }
  }

  function setConsent(allowed) {
    tracker.setConsent(allowed === true, ctx());
    if (allowed !== true) {
      consentRev += 1;
      inFlight?.controller.abort();
      inFlight = null;
      observed = emptyObserved();
      observedLoaded = true;
      try {
        deps.storage.remove(DIAG_OBSERVED_KEY).catch(() => {});
      } catch {
        // ignore
      }
    }
  }

  async function status() {
    const rev = consentRev;
    const allowed = await deps.isAllowed();
    if (rev !== consentRev) return tracker.current() || unauthorized();
    if (!allowed) {
      tracker.setConsent(false, ctx());
      return unauthorized();
    }
    const current = tracker.current();
    if (current) return current;
    const installType = await readInstallType();
    if (rev !== consentRev) return tracker.current() || unauthorized();
    return tracker.current() || buildDiagReport({ consent: true, ...ctx(installType), now: null });
  }

  async function check() {
    const rev = consentRev;
    const allowed = await deps.isAllowed();
    if (rev !== consentRev) return tracker.current() || unauthorized();
    if (!allowed) {
      tracker.setConsent(false, ctx());
      return unauthorized();
    }
    if (inFlight) return inFlight.promise;
    const token = tracker.beginCheck({ consent: true, ...ctx() });
    if (!token) return unauthorized();
    const controller = new AbortController();
    const promise = (async () => {
      const { extensionVersion } = ctx();
      const raw = await requestDiagnosis(extensionVersion, controller.signal);
      const still = await deps.isAllowed();
      if (rev !== consentRev) return tracker.current() || unauthorized();
      if (!still) {
        tracker.setConsent(false, ctx());
        return unauthorized();
      }
      const connection = isUnsupportedDiag(raw)
        ? connectionState(await checkDiagnosticHello(controller.signal), { consent: true, extensionVersion, now: deps.now() })
        : null;
      const seen = await loadObserved();
      const installType = await readInstallType();
      if (rev !== consentRev) return tracker.current() || unauthorized();
      const result = tracker.applyResult(token, {
        native: raw,
        connection,
        observed: { ...seen },
      }, { consent: true, ...ctx(installType), now: deps.now() });
      if (!result.applied) return tracker.current() || unauthorized();
      return result.report;
    })().finally(() => {
      if (inFlight?.controller === controller) inFlight = null;
    });
    inFlight = { controller, promise };
    return promise;
  }

  return { status, check, setConsent, noteDownload };
}

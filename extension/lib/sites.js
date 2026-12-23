// Pure site-rule logic for task 07 (no chrome.* so every branch runs under
// node --test). Rules are exact normalized host names mapped to one of four
// modes; the temporary pause is a single global absolute expiry validated on
// every read. Nothing here stores URLs, paths, sizes or headers.

export const PAUSE_MS = 15 * 60 * 1000;
// A pause whose setAt lies further ahead than this is distrusted: the clock
// was rolled back since it was written, so it could otherwise last forever.
export const PAUSE_CLOCK_SKEW_MS = 5000;

export const RULE_MODES = Object.freeze(['follow', 'direct', 'ask', 'browser']);
export const EFFECTIVE_MODES = Object.freeze(['ask', 'direct', 'browser', 'off']);
export const RULE_SOURCES = Object.freeze(['global', 'site', 'temporary-pause']);

export const DEFAULT_POLICY = Object.freeze({ version: 1, rules: Object.freeze({}), pause: null });
export const POLICY_KEY = 'sitePolicy';

const MAX_HOST_LEN = 253;
const LABEL_RE = /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/;
const RULE_SET = new Set(RULE_MODES);

/**
 * Normalizes a host name to the exact rule key (lowercase ASCII / punycode,
 * no trailing dot, no port). Returns '' for anything that is not a plain host,
 * so malformed input never becomes a rule target.
 */
export function normalizeHost(value) {
  if (typeof value !== 'string') return '';
  let host = value.trim();
  if (host === '' || host.length > 512) return '';
  // Accept both URL-style literals and the unbracketed keys we store.
  const ipv6 = /^(?:\[([0-9a-f:.]+)\]|([0-9a-f:.]+))$/i.exec(host);
  if (ipv6 && host.includes(':')) {
    try {
      const literal = '[' + (ipv6[1] || ipv6[2]) + ']';
      return new URL(`http://${literal}/`).hostname.slice(1, -1);
    } catch {
      return '';
    }
  }
  if (host.endsWith('.')) host = host.slice(0, -1);
  if (host === '' || /[\s/:@*?#%\\[\]]/.test(host)) return '';
  let ascii;
  try {
    ascii = new URL(`http://${host}/`).hostname;
  } catch {
    return '';
  }
  ascii = ascii.toLowerCase();
  if (ascii === '' || ascii.length > MAX_HOST_LEN || ascii.startsWith('.') || ascii.endsWith('.')) return '';
  if (ascii.startsWith('[')) return ascii.slice(1, -1);
  const labels = ascii.split('.');
  if (!labels.every((label) => LABEL_RE.test(label))) return '';
  return ascii;
}

/** The host of an http/https/ftp URL, normalized; '' for anything else. */
export function hostOfUrl(url) {
  if (typeof url !== 'string') return '';
  let parsed;
  try {
    parsed = new URL(url.trim());
  } catch {
    return '';
  }
  if (!['http:', 'https:', 'ftp:'].includes(parsed.protocol)) return '';
  return normalizeHost(parsed.hostname);
}

/**
 * The site that initiated a download: the top-level page first, then the
 * observed Referer, then the page that sent the navigation. The file's own
 * host (often a shared CDN) is never used as the site when a page is known:
 * when the tab is already showing the file host (a navigation straight to the
 * file, or Chrome's download page), the Referer names the real page instead.
 */
export function initiatingSite({ tabUrl = '', referrer = '', sendPage = '', fileUrl = '' } = {}) {
  const page = hostOfUrl(tabUrl);
  const ref = hostOfUrl(referrer);
  const file = hostOfUrl(fileUrl);
  if (page && !(file && page === file && ref && ref !== file)) {
    return { site: page, source: 'page', known: true };
  }
  if (ref) return { site: ref, source: 'referrer', known: true };
  if (page) return { site: page, source: 'page', known: true };
  const sender = hostOfUrl(sendPage);
  if (sender) return { site: sender, source: 'send-page', known: true };
  return { site: '', source: 'unknown', known: false };
}

/** Only exact-host keys mapped to known rule modes survive. */
export function normalizeRules(value) {
  const out = {};
  if (!value || typeof value !== 'object' || Array.isArray(value)) return out;
  for (const [rawHost, rawMode] of Object.entries(value)) {
    // Normalize what a previous version (or a hand-edited file) may have written.
    const host = normalizeHost(rawHost);
    if (!host) continue;
    if (typeof rawMode !== 'string' || !RULE_SET.has(rawMode) || rawMode === 'follow') continue;
    out[host] = rawMode;
  }
  return out;
}

/**
 * A pause is valid only as { until, setAt } with 0 < setAt < until and a span
 * of at most 15 minutes. Everything else is dropped rather than repaired.
 */
export function sanitizePause(value) {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return null;
  const { until, setAt } = value;
  if (typeof until !== 'number' || typeof setAt !== 'number') return null;
  if (!Number.isFinite(until) || !Number.isFinite(setAt)) return null;
  if (!Number.isSafeInteger(until) || !Number.isSafeInteger(setAt)) return null;
  if (setAt <= 0 || until <= setAt) return null;
  if (until - setAt > PAUSE_MS) return null;
  return { until, setAt };
}

export function normalizePolicy(value) {
  if (!value || typeof value !== 'object' || Array.isArray(value)) {
    return { version: 1, rules: {}, pause: null };
  }
  return { version: 1, rules: normalizeRules(value.rules), pause: sanitizePause(value.pause) };
}

/** Remaining pause time in ms, or 0 when expired, corrupt or rolled back. */
export function pauseRemaining(pause, nowMs) {
  const clean = sanitizePause(pause);
  if (!clean) return 0;
  if (typeof nowMs !== 'number' || !Number.isFinite(nowMs)) return 0;
  if (nowMs + PAUSE_CLOCK_SKEW_MS < clean.setAt) return 0;
  if (nowMs >= clean.until) return 0;
  const left = clean.until - nowMs;
  return left > PAUSE_MS ? PAUSE_MS : left;
}

export function evaluatePause(pause, nowMs) {
  const remainingMs = pauseRemaining(pause, nowMs);
  return { active: remainingMs > 0, remainingMs };
}

/** True when any stored rule denies a site; unknown origins then go to Chrome. */
export function unknownOriginRestricted(policy) {
  const rules = policy && policy.rules ? policy.rules : {};
  return Object.values(rules).some((mode) => mode === 'browser');
}

function decision(originSite, ruleSource, effectiveMode, bypassReason) {
  return { originSite, ruleSource, effectiveMode, bypassReason };
}

/**
 * The single site decision (contracts.md SiteDecision). Order:
 * consent -> global off -> temporary pause -> site deny -> unknown origin ->
 * site ask/direct (only with backend override support) -> global mode.
 * A site rule never turns a "leave it to Chrome" outcome of the global/safety
 * layer into a takeover.
 *
 * `policy` is a stored policy ({ rules, pause }, optionally carrying the
 * global snapshot's globalMode/consent); `options` overrides them:
 * { consent, globalMode, overrideSupported, restrictUnknown, now }.
 */
export function buildSiteDecision(policy, originSite, options = {}) {
  const snapshot = policy && typeof policy === 'object' ? policy : {};
  const consent = (options.consent !== undefined ? options.consent !== false : snapshot.consent !== false);
  const overrideSupported = options.overrideSupported === true;
  const now = typeof options.now === 'number' ? options.now : Date.now();
  const askedMode = options.globalMode !== undefined ? options.globalMode : snapshot.globalMode;
  const globalMode = EFFECTIVE_MODES.includes(askedMode) ? askedMode : 'ask';
  const normalized = normalizePolicy(policy);
  const host = normalizeHost(originSite || '');
  const restrictUnknown = options.restrictUnknown === undefined
    ? unknownOriginRestricted(normalized)
    : options.restrictUnknown === true;

  if (!consent) return decision(host, 'global', 'off', 'no-consent');
  if (globalMode === 'off') return decision(host, 'global', 'off', 'global-off');
  if (pauseRemaining(normalized.pause, now) > 0) return decision(host, 'temporary-pause', 'browser', 'pause');
  if (!host) {
    if (restrictUnknown) return decision('', 'global', 'browser', 'origin-unknown-restricted');
    return decision('', 'global', globalMode, null);
  }
  const rule = Object.hasOwn(normalized.rules, host) ? normalized.rules[host] : 'follow';
  if (rule === 'browser') return decision(host, 'site', 'browser', 'site-browser');
  // Site ask/direct only take effect when the backend can honor an override.
  // Without that support the rule is stored and shown but not applied, and the
  // global mode stays in charge.
  if (rule === 'ask' || rule === 'direct') {
    if (!overrideSupported) return decision(host, 'global', globalMode, 'override-unsupported');
    return decision(host, 'site', rule, null);
  }
  return decision(host, 'global', globalMode, null);
}

export function updateRule(policy, host, mode) {
  const base = normalizePolicy(policy);
  const key = normalizeHost(host);
  if (!key || !RULE_SET.has(mode)) return base;
  const rules = { ...base.rules };
  if (mode === 'follow') delete rules[key];
  else rules[key] = mode;
  return { ...base, rules };
}

export function deleteRule(policy, host) {
  const base = normalizePolicy(policy);
  const key = normalizeHost(host);
  if (!key) return base;
  const rules = { ...base.rules };
  delete rules[key];
  return { ...base, rules };
}

/**
 * Storage-backed site policy over chrome.storage.local (persistent across
 * service-worker sleep). Reads re-validate everything on every call, so a
 * stored pause can never become permanent. Preferences (this policy, floating
 * button, hidden sites) are separate from access records (tasks, session).
 */
export function createSiteStore({ local, now = () => Date.now() } = {}) {
  let chain = Promise.resolve();
  function serialize(fn) {
    const next = chain.then(fn, fn);
    chain = next.then(() => undefined, () => undefined);
    return next;
  }
  async function read() {
    try {
      const stored = await local.get(POLICY_KEY);
      const policy = normalizePolicy(stored && stored[POLICY_KEY]);
      if (pauseRemaining(policy.pause, now()) === 0) policy.pause = null;
      return policy;
    } catch {
      return normalizePolicy(null);
    }
  }
  async function write(policy) {
    const clean = normalizePolicy(policy);
    try {
      await local.set({ [POLICY_KEY]: clean });
    } catch {
      // best effort; the in-flight caller still gets the normalized value
    }
    return clean;
  }
  function pauseRemainingOf(policy, at = now()) {
    return pauseRemaining(policy ? policy.pause : null, at);
  }
  return {
    read,
    async write(policy) {
      return serialize(() => write(policy));
    },
    async setRule(host, mode) {
      return serialize(async () => write(updateRule(await read(), host, mode)));
    },
    async deleteRule(host) {
      return serialize(async () => write(deleteRule(await read(), host)));
    },
    async pause() {
      return serialize(async () => {
        const at = now();
        const pause = { until: at + PAUSE_MS, setAt: at };
        await write({ ...(await read()), pause });
        return pause;
      });
    },
    async resume() {
      return serialize(async () => write({ ...(await read()), pause: null }));
    },
    /** Removes only this feature's preference; tasks and other prefs stay. */
    async clearPreferences() {
      return serialize(async () => {
        try {
          await local.remove(POLICY_KEY);
        } catch {
          // nothing stored
        }
        return normalizePolicy(null);
      });
    },
    /** Accepts a stored policy (`{ pause }`) or a raw pause value itself. */
    pauseRemaining(policyOrPause, at = now()) {
      const direct = policyOrPause && typeof policyOrPause === 'object'
        && !('pause' in policyOrPause) && ('until' in policyOrPause || 'setAt' in policyOrPause);
      return pauseRemainingOf(direct ? { pause: policyOrPause } : policyOrPause, at);
    },
    async decisionFor(originSite, options = {}) {
      const policy = await read();
      return buildSiteDecision(policy, originSite, { ...options, now: options.now === undefined ? now() : options.now });
    },
  };
}

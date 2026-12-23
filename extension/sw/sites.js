// Chrome-facing site-rule service for the background worker. Thin glue over
// lib/sites.js: reads chrome.storage.local, the connection tracker's global
// mode and consent, and builds the context both takeover paths share.

import {
  RULE_MODES,
  buildSiteDecision,
  createSiteStore,
  hostOfUrl,
  initiatingSite,
  normalizeHost,
  pauseRemaining,
} from '../lib/sites.js';
import { hasFeature } from '../lib/connection.js';

// A host advertises this only when it can honor per-site ask/direct overrides
// (a capture would have to carry its initiating site). Old hosts lack it.
export const SITE_OVERRIDE_FEATURE = 'site_override';

export function createSiteService({ local, getConnState, isAllowed, getTab, now = () => Date.now() }) {
  const store = createSiteStore({ local, now });

  function globalInfo() {
    let conn = null;
    try {
      conn = getConnState ? getConnState() : null;
    } catch {
      conn = null;
    }
    const mode = conn && ['ask', 'direct', 'off'].includes(conn.mode) ? conn.mode : 'ask';
    return { globalMode: mode, overrideSupported: hasFeature(conn, SITE_OVERRIDE_FEATURE) };
  }

  /** Initiating site from the tab page first, then the observed Referer. */
  function originFor({ tab, tabUrl = '', referrer = '', sendPage = '', fileUrl = '' } = {}) {
    return initiatingSite({
      tabUrl: typeof tabUrl === 'string' && tabUrl ? tabUrl : (tab && typeof tab.url === 'string' ? tab.url : ''),
      referrer: typeof referrer === 'string' ? referrer : '',
      sendPage: typeof sendPage === 'string' ? sendPage : '',
      fileUrl: typeof fileUrl === 'string' ? fileUrl : '',
    });
  }

  /**
   * Snapshot for one automatic capture: the policy read once, the global mode,
   * consent and the computed decision. Pass the result as ctx fields to
   * `autoDecision` in lib/capture.js.
   */
  async function captureContext(originSite, { consent = true, altHeld = false } = {}) {
    const policy = consent && (await isAllowed()) ? await store.read() : null;
    const allowed = !!policy && (await isAllowed());
    const info = globalInfo();
    const host = normalizeHost(originSite);
    const rule = allowed && host && Object.hasOwn(policy.rules, host) ? policy.rules[host] : '';
    return {
      // What the app is told about this site; it decides, so its own settings still win.
      siteMode: rule === 'ask' || rule === 'direct' ? rule : '',
      consent: allowed,
      altHeld,
      sitePolicy: allowed ? policy : null,
      originSite: normalizeHost(originSite),
      globalMode: info.globalMode,
      overrideSupported: info.overrideSupported,
      now: now(),
    };
  }

  /** What the popup shows for one host: current rule, effective mode, reason. */
  async function viewFor(host) {
    const stored = await isAllowed() ? await store.read() : null;
    const allowed = !!stored && (await isAllowed());
    const policy = allowed ? stored : null;
    const cleanHost = allowed ? normalizeHost(host) : '';
    const info = globalInfo();
    const at = now();
    const decision = buildSiteDecision(policy, cleanHost, {
      consent: allowed,
      globalMode: info.globalMode,
      overrideSupported: info.overrideSupported,
      now: at,
    });
    const rule = policy && Object.hasOwn(policy.rules, cleanHost) ? policy.rules[cleanHost] : 'follow';
    const remaining = allowed ? pauseRemaining(policy.pause, at) : 0;
    return {
      host: cleanHost,
      rule,
      effectiveMode: decision.effectiveMode,
      ruleSource: decision.ruleSource,
      bypassReason: decision.bypassReason,
      paused: remaining > 0,
      pauseRemainingMs: remaining,
      canDelete: rule !== 'follow',
      overrideSupported: info.overrideSupported,
      globalMode: info.globalMode,
    };
  }

  async function tabHost(tabId) {
    const tab = typeof tabId === 'number' && tabId >= 0 ? await getTab(tabId) : null;
    return { tab, host: hostOfUrl(tab && typeof tab.url === 'string' ? tab.url : '') };
  }

  async function setRuleForTab(tabId, mode) {
    if (typeof mode !== 'string' || !RULE_MODES.includes(mode)) return { ok: false };
    const { host } = await tabHost(tabId);
    if (!host) return { ok: false };
    await store.setRule(host, mode);
    return { ok: true, site: await viewFor(host) };
  }

  async function deleteRuleForTab(tabId) {
    const { host } = await tabHost(tabId);
    if (!host) return { ok: false };
    await store.deleteRule(host);
    return { ok: true, site: await viewFor(host) };
  }

  async function pause(tabId) {
    const { host } = await tabHost(tabId);
    const saved = await store.pause();
    return { ok: true, pause: saved, site: await viewFor(host) };
  }

  async function resume(tabId) {
    const { host } = await tabHost(tabId);
    await store.resume();
    return { ok: true, site: await viewFor(host) };
  }

  async function clearPreferences() {
    await store.clearPreferences();
    return { ok: true, site: await viewFor('') };
  }

  return {
    store,
    originFor,
    captureContext,
    viewFor,
    setRuleForTab,
    deleteRuleForTab,
    pause,
    resume,
    clearPreferences,
  };
}

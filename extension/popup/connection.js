// Popup connection status bar and expandable details (Task 06).
// All dynamic text goes through textContent only. No polling or timers.

const STATUS_KEYS = Object.freeze({
  unauthorized: 'connStatusUnauthorized',
  unchecked: 'connStatusUnchecked',
  unreachable: 'connStatusUnreachable',
  incompatible: 'connStatusIncompatible',
  off: 'connStatusOff',
  ready: 'connStatusReady',
});

const MODE_KEYS = Object.freeze({
  ask: 'connModeAsk',
  direct: 'connModeDirect',
  off: 'connModeOff',
});

const REASON_HINT_KEYS = Object.freeze({
  unauthorized: 'connHintUnauthorized',
  unchecked: 'connHintUnchecked',
  timeout: 'connHintTimeout',
  missing_host: 'connHintMissingHost',
  host_exited: 'connHintHostExited',
  forbidden: 'connHintForbidden',
  daemon_stopped: 'connHintDaemonStopped',
  pipe_unavailable: 'connHintPipeUnavailable',
  malformed: 'connHintMalformed',
  version_mismatch: 'connHintIncompatible',
  error: 'connHintError',
});

function defaultFormatTime(ts) {
  if (typeof ts !== 'number' || !Number.isFinite(ts)) return '';
  try {
    return new Date(ts).toLocaleTimeString([], {
      hour: '2-digit',
      minute: '2-digit',
      second: '2-digit',
    });
  } catch {
    return '';
  }
}

export function initConnectionBar({
  getEl,
  msg,
  getExtensionVersion,
  sendMessage,
  onOpenFailed = () => {},
  formatTime = defaultFormatTime,
}) {
  const wrap = getEl('connWrap');
  const badge = getEl('connBadge');
  const versions = getEl('connVersions');
  const detail = getEl('connDetail');
  const hint = getEl('connHint');
  const checkBtn = getEl('connCheck');
  const offline = getEl('connOffline');
  const line = getEl('connLine');
  const openBtn = getEl('connOpen');

  let seq = 0;
  let checking = false;
  let opening = false;
  let current = null;

  function setText(el, text) {
    if (el) el.textContent = text;
  }

  function versionText(state) {
    const extVer = state.extensionVersion || getExtensionVersion() || '';
    const extPart = extVer ? `${msg('connExtLabel')} v${extVer}` : '';
    const appPart = state.appVersion ? `${msg('connAppLabel')} v${state.appVersion}` : '';
    if (extPart && appPart) return `${extPart} · ${appPart}`;
    return extPart || appPart;
  }

  function renderDetail(state) {
    const extVer = state.extensionVersion || getExtensionVersion() || '—';
    const appVer = state.appVersion || '—';
    const proto = typeof state.protocol === 'number' ? `v${state.protocol}` : '—';
    const mode = state.mode && MODE_KEYS[state.mode] ? msg(MODE_KEYS[state.mode]) : '—';
    const features = Array.isArray(state.features) && state.features.length > 0
      ? state.features.join(', ')
      : msg('connFeaturesNone');
    const time = state.checkedAt ? formatTime(state.checkedAt) : '—';
    return [
      `${msg('connExtLabel')}: ${extVer}`,
      `${msg('connAppLabel')}: ${appVer}`,
      `${msg('connProtocolLabel')}: ${proto}`,
      `${msg('connModeLabel')}: ${mode}`,
      `${msg('connFeaturesLabel')}: ${features}`,
      `${msg('connCheckedAtLabel')}: ${time || '—'}`,
    ].join('\n');
  }

  function hintFor(state) {
    if (state.status === 'ready') return msg('connHintReady');
    if (state.status === 'off') return msg('connHintOff');
    if (state.status === 'unauthorized') return msg('connHintUnauthorized');
    if (state.status === 'unchecked') return msg('connHintUnchecked');
    if (state.status === 'incompatible') return msg('connHintIncompatible');
    const key = state.reason && REASON_HINT_KEYS[state.reason];
    return msg(key || 'connHintError');
  }

  function render(state) {
    if (!state || typeof state !== 'object') return;
    const rawStatus = STATUS_KEYS[state.status] ? state.status : 'unreachable';
    const hasCheckedAt = typeof state.checkedAt === 'number'
      && Number.isFinite(state.checkedAt)
      && state.checkedAt >= 0;
    const effective = (rawStatus === 'ready' || rawStatus === 'off') && !hasCheckedAt
      ? { ...state, status: 'unchecked', features: [], reason: 'unchecked' }
      : state;
    current = effective;
    const status = STATUS_KEYS[effective.status] ? effective.status : 'unreachable';
    if (wrap) {
      wrap.dataset.status = status;
      wrap.hidden = false;
    }
    if (offline) {
      const stopped = ['daemon_stopped', 'pipe_unavailable'].includes(effective.reason);
      offline.textContent = msg(stopped ? 'connOfflineStopped' : 'connOffline');
      offline.hidden = status !== 'unreachable';
    }
    if (openBtn) {
      openBtn.hidden = !(status === 'unreachable' && effective.reason === 'daemon_stopped');
      openBtn.textContent = msg(opening ? 'connStarting' : 'taskOpenDesktop');
      openBtn.disabled = opening;
      // The button says it already.
      if (hint) hint.hidden = !openBtn.hidden;
    }
    if (line) {
      // The one line at the bottom while there is nothing to report.
      const mode = status === 'ready' && MODE_KEYS[effective.mode] ? ` · ${msg(MODE_KEYS[effective.mode])}` : '';
      line.textContent = msg(STATUS_KEYS[status]) + mode;
      line.dataset.status = status;
    }
    setText(badge, msg(STATUS_KEYS[status]));
    if (badge) badge.className = `conn-badge conn-${status}`;
    setText(versions, versionText(effective));
    setText(detail, renderDetail(effective));
    setText(hint, hintFor(effective));
    if (checkBtn) {
      checkBtn.textContent = msg(checking ? 'connChecking' : 'connCheckAgain');
      checkBtn.hidden = status === 'unauthorized';
      checkBtn.disabled = checking || status === 'unauthorized';
      if (typeof checkBtn.setAttribute === 'function') {
        checkBtn.setAttribute('aria-busy', checking ? 'true' : 'false');
      }
    }
  }

  async function sync() {
    const mySeq = ++seq;
    checking = false;
    let state = null;
    try {
      state = await sendMessage({ type: 'connectionStatus' });
    } catch {
      state = {
        status: 'unreachable',
        appVersion: null,
        extensionVersion: getExtensionVersion() || null,
        protocol: null,
        mode: null,
        features: [],
        checkedAt: null,
        reason: 'error',
      };
    }
    if (mySeq !== seq) return null;
    render(state);
    return state;
  }

  async function check() {
    const mySeq = ++seq;
    checking = true;
    if (current) render(current);
    let state = null;
    try {
      state = await sendMessage({ type: 'connectionCheck' });
    } catch {
      state = {
        status: 'unreachable',
        appVersion: null,
        extensionVersion: getExtensionVersion() || null,
        protocol: null,
        mode: null,
        features: [],
        checkedAt: Date.now(),
        reason: 'error',
      };
    }
    if (mySeq !== seq) return null;
    checking = false;
    render(state);
    return state;
  }

  async function open() {
    if (opening) return;
    opening = true;
    if (current) render(current);
    const result = await sendMessage({ type: 'taskOpenDesktop' }).catch(() => null);
    opening = false;
    if (current) render(current);
    if (result?.ok) await check();
    else onOpenFailed();
  }

  openBtn?.addEventListener('click', open);

  if (checkBtn) {
    checkBtn.addEventListener('click', () => {
      check();
    });
  }

  return { render, sync, check, open };
}

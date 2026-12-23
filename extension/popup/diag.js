// Popup full-diagnosis panel (Task 06 batch 2). Renders the safe report:
// own bridge row, one row per check, detection time, repair steps, notes,
// the native Chrome download fallback and a user-triggered "run" button.
// All dynamic text goes through textContent only. No timers.

const CHECK_LABEL_KEYS = Object.freeze({
  host_binary: 'diagCheckHost',
  pipe_reachable: 'diagCheckPipe',
  daemon_answering: 'diagCheckDaemon',
  protocol_compat: 'diagCheckProtocol',
  version_compare: 'diagCheckVersion',
  ndm_bridge: 'diagCheckNdm',
});

const OWN_LABEL_KEYS = Object.freeze({
  connected: 'diagOwnConnected',
  disconnected: 'diagOwnDisconnected',
  incompatible: 'diagOwnIncompatible',
  unknown: 'diagOwnUnknown',
});

const STATE_KEYS = Object.freeze({
  ok: 'diagStateOk',
  fail: 'diagStateFail',
  unknown: 'diagStateUnknown',
});

const NDM_LABEL_KEYS = Object.freeze({
  off: 'diagNdmOff',
  busy: 'diagNdmBusy',
  idle: 'diagNdmIdle',
  connected: 'diagNdmConnected',
  unknown: 'diagNdmUnknown',
});

const INSTALL_KEYS = Object.freeze({
  unpacked: 'diagInstallUnpacked',
  store: 'diagInstallStore',
  unknown: 'diagInstallUnknown',
});

function defaultFormatTime(ts) {
  if (typeof ts !== 'number' || !Number.isFinite(ts)) return '';
  try {
    return new Date(ts).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' });
  } catch {
    return '';
  }
}

export function initDiagPanel({
  getEl,
  msg,
  createEl,
  sendMessage,
  formatTime = defaultFormatTime,
}) {
  const wrap = getEl('diagWrap');
  const runBtn = getEl('diagRun');
  const meta = getEl('diagMeta');
  const checksEl = getEl('diagChecks');
  const repairsEl = getEl('diagRepairs');
  const notesEl = getEl('diagNotes');
  const fallbackEl = getEl('diagFallback');

  let seq = 0;
  let running = false;
  let current = null;
  let inFlight = null;

  function setText(el, text) {
    if (el) el.textContent = text;
  }

  function renderMeta(report) {
    if (!report || report.ranAt === null) {
      setText(meta, msg('diagNotRun'));
      return;
    }
    const parts = [];
    const time = formatTime(report.ranAt);
    if (time) parts.push(time);
    if (report.extensionVersion) parts.push(`${msg('connExtLabel')} v${report.extensionVersion}`);
    if (report.appVersion) parts.push(`${msg('connAppLabel')} v${report.appVersion}`);
    const installKey = INSTALL_KEYS[report.install] || 'diagInstallUnknown';
    parts.push(msg(installKey));
    setText(meta, parts.join(' · '));
  }

  function row(text) {
    const el = createEl('div');
    el.textContent = text;
    return el;
  }

  function renderChecks(report) {
    if (!checksEl) return;
    checksEl.textContent = '';
    if (!report) return;
    const ownKey = OWN_LABEL_KEYS[report.ownBridge] || 'diagOwnUnknown';
    checksEl.appendChild(row(`${msg('diagOwnLabel')}: ${msg(ownKey)}`));
    if (report.notes?.includes('diagHostUnsupported')) {
      checksEl.appendChild(row(msg('diagHostUnsupported')));
    }
    const checks = Array.isArray(report.checks) ? report.checks : [];
    for (const check of checks) {
      const label = msg(CHECK_LABEL_KEYS[check.id] || 'diagStateUnknown');
      const stateKey = STATE_KEYS[check.status] || 'diagStateUnknown';
      let detail = '';
      if (check.id === 'ndm_bridge') {
        const ndmKey = NDM_LABEL_KEYS[report.ndmBridge] || 'diagNdmUnknown';
        detail = msg(ndmKey);
        if (report.ndmBridge === 'connected' && Number.isInteger(report.ndmBrowsers)) {
          detail = `${detail} (${report.ndmBrowsers})`;
        }
        checksEl.appendChild(row(`${label}: ${detail} · ${check.code}`));
      } else {
        checksEl.appendChild(row(`${label}: ${msg(stateKey)} · ${check.code}`));
      }
    }
  }

  function renderList(el, items, keys) {
    if (!el) return;
    el.textContent = '';
    for (const item of items || []) {
      const key = item && typeof item === 'object' ? item.key : item;
      if (typeof key !== 'string' || !key) continue;
      el.appendChild(row(keys ? msg(key) : key));
    }
  }

  function updateButton(status) {
    if (!runBtn) return;
    const unauthorized = status === 'unauthorized';
    runBtn.hidden = unauthorized;
    runBtn.disabled = unauthorized || running;
    runBtn.textContent = msg(running ? 'diagRunning' : 'diagRun');
    if (typeof runBtn.setAttribute === 'function') {
      runBtn.setAttribute('aria-busy', running ? 'true' : 'false');
    }
  }

  function render(report) {
    if (report !== null && (typeof report !== 'object' || Array.isArray(report))) return;
    current = report;
    if (wrap) wrap.hidden = false;
    const status = report ? report.status : 'unchecked';
    renderMeta(report);
    renderChecks(report);
    renderList(repairsEl, report ? report.repairs : [], true);
    const notes = Array.isArray(report?.notes) ? report.notes : [];
    setText(notesEl, notes.filter((key) => key !== 'diagHostUnsupported').map((key) => msg(key)).join('\n'));
    if (notesEl && notesEl.style) notesEl.style.whiteSpace = 'pre-line';
    setText(fallbackEl, msg('diagFallback'));
    updateButton(status);
  }

  async function run() {
    if (inFlight) return inFlight;
    const mySeq = ++seq;
    running = true;
    updateButton(current ? current.status : 'unchecked');
    const promise = (async () => {
      let report = null;
      try {
        report = await sendMessage({ type: 'diagCheck' });
      } catch {
        report = null;
      }
      if (mySeq !== seq) return null;
      running = false;
      if (report && typeof report === 'object' && !Array.isArray(report)) render(report);
      else updateButton(current ? current.status : 'unchecked');
      return report;
    })().finally(() => {
      if (inFlight === promise) inFlight = null;
    });
    inFlight = promise;
    return promise;
  }

  if (runBtn) {
    runBtn.addEventListener('click', () => {
      run();
    });
  }

  return {
    render(report) {
      seq += 1;
      inFlight = null;
      running = false;
      render(report);
    },
    run,
  };
}

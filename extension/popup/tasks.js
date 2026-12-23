// Incremental renderer for the popup Tasks tab (03A-03E).
// Updates DOM rows in place by opaque `ref` so keyboard focus, scroll position,
// and the Page tab's quality selector survive concurrent 1s polling updates.

import { formatBytes } from '../lib/format.js';
import { canCancelTask } from '../sw/tasks.js';

const STATE_KEYS = {
  awaiting: 'taskStateAwaiting',
  queued: 'taskStateQueued',
  probing: 'taskStateProbing',
  running: 'taskStateRunning',
  merging: 'taskStateMerging',
  paused: 'taskStatePaused',
  failed: 'taskStateFailed',
  done: 'taskStateDone',
  unknown: 'taskStateUnknown',
};

const ACTION_KEYS = {
  confirm: 'taskActionConfirm',
  pause: 'taskActionPause',
  resume: 'taskActionResume',
  cancel: 'taskActionCancel',
};

export function formatEta(seconds) {
  if (typeof seconds !== 'number' || !Number.isFinite(seconds) || seconds < 0) return '';
  const s = Math.floor(seconds);
  if (s < 60) return s + 's';
  const m = Math.floor(s / 60);
  const remS = s % 60;
  if (m < 60) return remS > 0 ? m + 'm ' + remS + 's' : m + 'm';
  const h = Math.floor(m / 60);
  const remM = m % 60;
  return remM > 0 ? h + 'h ' + remM + 'm' : h + 'h';
}

export function formatMetaText(task) {
  const parts = [];
  const received = formatBytes(task.received || 0) || '0 B';
  if (typeof task.total === 'number' && task.total > 0) {
    const pct = Math.min(100, Math.floor((Math.min(task.received || 0, task.total) * 100) / task.total));
    parts.push(received + ' / ' + formatBytes(task.total) + ' (' + pct + '%)');
  } else {
    parts.push(received);
  }
  if (typeof task.speed === 'number' && task.speed > 0) {
    parts.push(formatBytes(task.speed) + '/s');
  }
  if (typeof task.eta === 'number' && task.eta >= 0 && typeof task.total === 'number' && task.total > 0) {
    const eta = formatEta(task.eta);
    if (eta) parts.push(eta);
  }
  return parts.join(' · ');
}

export function percentOf(task) {
  if (typeof task.total !== 'number' || !Number.isFinite(task.total) || task.total <= 0) return null;
  const done = Math.max(0, Math.min(task.received || 0, task.total));
  return Math.floor((done * 100) / task.total);
}

export function createTasksView({
  container,
  emptyEl,
  bannerEl,
  desktopButton,
  msg,
  onAction,
  onRefresh,
  onOpenDesktop,
}) {
  const rows = new Map();
  const inFlight = new Set();

  function createRow(ref) {
    const el = document.createElement('div');
    el.className = 'task-item';
    el.dataset.ref = ref;

    // A real button: reachable with Tab and toggled by Enter/Space to show or hide details.
    const top = document.createElement('button');
    top.type = 'button';
    top.className = 'task-top task-row-btn';
    top.setAttribute('aria-expanded', 'true');

    const name = document.createElement('span');
    name.className = 'name';
    top.appendChild(name);

    const state = document.createElement('span');
    state.className = 'badge task-state';
    top.appendChild(state);

    const meta = document.createElement('div');
    meta.className = 'task-meta';

    const barWrap = document.createElement('div');
    barWrap.className = 'task-progress';
    barWrap.hidden = true;
    barWrap.setAttribute('role', 'progressbar');
    barWrap.setAttribute('aria-valuemin', '0');
    barWrap.setAttribute('aria-valuemax', '100');
    const barFill = document.createElement('div');
    barFill.className = 'task-progress-fill';
    barWrap.appendChild(barFill);

    const actions = document.createElement('div');
    actions.className = 'task-actions';

    el.appendChild(top);
    el.appendChild(meta);
    el.appendChild(barWrap);
    el.appendChild(actions);

    const row = {
      el, top, name, state, meta, barWrap, barFill, actions,
      buttons: new Map(), collapsed: false, hasPct: false,
    };
    top.addEventListener('click', () => {
      row.collapsed = !row.collapsed;
      applyCollapsed(row);
    });
    return row;
  }

  function applyCollapsed(row) {
    row.meta.hidden = row.collapsed;
    row.barWrap.hidden = row.collapsed || !row.hasPct;
    row.top.setAttribute('aria-expanded', row.collapsed ? 'false' : 'true');
  }

  function needsOpenDesktop(task) {
    if (task.state === 'probing' || task.state === 'running' || task.state === 'paused' || task.state === 'failed') {
      return true;
    }
    return (task.state === 'awaiting' || task.state === 'queued') && task.received > 0;
  }

  function syncButtons(row, task, actionsSupported, relinkSupported) {
    const wanted = [];
    if (actionsSupported === false) {
      // Old host does not support summaries/task_action: hide all action and check buttons.
    } else if (task.state === 'unknown') {
      const label = msg('taskActionCheck', 'Check');
      wanted.push({ key: 'check', label, ariaLabel: label + ' · ' + task.name, primary: false });
    } else {
      for (const action of Array.isArray(task.actions) ? task.actions : []) {
        if (!(action in ACTION_KEYS)) continue;
        if (action === 'cancel' && !canCancelTask(task.state, task.received)) continue;
        const labelKey = action === 'resume' && task.state === 'failed' ? 'taskActionRetry' : ACTION_KEYS[action];
        const label = msg(labelKey, action);
        wanted.push({
          key: action,
          label,
          ariaLabel: label + ' · ' + task.name,
          title: action === 'cancel' ? msg('taskActionCancelHint', '') : '',
          primary: action === 'confirm' || action === 'resume',
        });
      }
      if (needsOpenDesktop(task)) {
        const label = msg('taskActionOpenDesktop', 'Open Sluice to remove');
        wanted.push({ key: 'open_desktop', label, ariaLabel: label + ' · ' + task.name, primary: false });
      }
      if (relinkSupported && (task.state === 'paused' || task.state === 'failed')) {
        const label = msg('recoverGetLink', 'Get a new link');
        wanted.push({ key: 'await_link', label, ariaLabel: label + ' · ' + task.name, primary: false });
      }
    }

    const wantedKeys = new Set(wanted.map((w) => w.key));
    for (const [k, btn] of row.buttons.entries()) {
      if (!wantedKeys.has(k)) {
        btn.remove();
        row.buttons.delete(k);
      }
    }

    for (const spec of wanted) {
      let btn = row.buttons.get(spec.key);
      if (!btn) {
        btn = document.createElement('button');
        btn.type = 'button';
        btn.dataset.action = spec.key;
        btn.addEventListener('click', async () => {
          if (spec.key === 'check') {
            btn.disabled = true;
            try { await onRefresh?.(); } finally { btn.disabled = false; }
            return;
          }
          if (spec.key === 'open_desktop') {
            onOpenDesktop?.();
            return;
          }
          if (inFlight.has(task.ref + ':' + spec.key)) return;
          inFlight.add(task.ref + ':' + spec.key);
          btn.disabled = true;
          try {
            await onAction?.(task.ref, spec.key);
          } finally {
            inFlight.delete(task.ref + ':' + spec.key);
            if (btn.isConnected && row.buttons.get(spec.key) === btn) {
              btn.disabled = false;
            }
          }
        });
        row.buttons.set(spec.key, btn);
        row.actions.appendChild(btn);
      }
      btn.className = spec.primary ? 'task-btn task-btn-primary' : 'task-btn';
      btn.setAttribute('aria-label', spec.ariaLabel);
      if (btn.textContent !== spec.label) btn.textContent = spec.label;
      if (spec.title) btn.title = spec.title;
      else if (btn.title) btn.title = '';
      btn.disabled = inFlight.has(task.ref + ':' + spec.key);
    }
    row.actions.hidden = wanted.length === 0;
  }

  function updateRow(row, task, actionsSupported, relinkSupported) {
    const stateClass = 'task-item task-state-' + task.state;
    if (row.el.className !== stateClass) row.el.className = stateClass;
    if (row.name.textContent !== task.name) {
      row.name.textContent = task.name;
      row.name.title = task.name;
    }
    const label = msg(STATE_KEYS[task.state] || 'taskStateUnknown', task.state);
    if (row.state.textContent !== label) row.state.textContent = label;
    const stateBadgeClass = 'badge task-state task-badge-' + task.state;
    if (row.state.className !== stateBadgeClass) row.state.className = stateBadgeClass;
    row.top.setAttribute('aria-label', task.name + ' · ' + label);

    const metaText = formatMetaText(task);
    if (row.meta.textContent !== metaText) row.meta.textContent = metaText;

    const pct = percentOf(task);
    row.hasPct = pct !== null;
    if (pct !== null) {
      row.barWrap.setAttribute('aria-valuenow', String(pct));
      row.barFill.style.width = pct + '%';
    }
    row.meta.hidden = row.collapsed;
    row.barWrap.hidden = row.collapsed || pct === null;
    syncButtons(row, task, actionsSupported, relinkSupported);
  }

  function render({ tasks = [], connected = true, actionsSupported = true, relinkSupported = false } = {}) {
    const list = Array.isArray(tasks) ? tasks : [];
    const bannerMessages = [];
    if (!connected && list.length > 0) bannerMessages.push(msg('taskConnInterrupted'));
    else if (actionsSupported === false && list.length > 0) bannerMessages.push(msg('taskOldHost'));
    if (bannerEl) {
      const text = bannerMessages.join(' ');
      bannerEl.textContent = text;
      bannerEl.hidden = !text;
    }

    const activeKeys = new Set(list.map((t) => t.ref));
    for (const [ref, row] of rows.entries()) {
      if (!activeKeys.has(ref)) {
        row.el.remove();
        rows.delete(ref);
      }
    }

    let cursor = container.firstChild;
    for (const task of list) {
      let row = rows.get(task.ref);
      if (!row) {
        row = createRow(task.ref);
        rows.set(task.ref, row);
      }
      updateRow(row, task, actionsSupported, connected && relinkSupported);
      if (row.el !== cursor) {
        container.insertBefore(row.el, cursor);
      } else {
        cursor = cursor.nextSibling;
      }
    }

    if (emptyEl) {
      emptyEl.textContent = msg('taskEmpty');
      emptyEl.hidden = list.length > 0;
    }
    if (desktopButton) {
      desktopButton.textContent = msg('taskOpenDesktop');
      desktopButton.hidden = false;
    }
  }

  if (desktopButton) {
    desktopButton.addEventListener('click', () => { onOpenDesktop?.(); });
  }

  return { render };
}

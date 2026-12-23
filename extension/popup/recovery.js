// Popup banner for active and finished safe relink sessions (Task 05).
// Every dynamic string goes in through textContent only.

import { formatBytes } from '../lib/format.js';

function clearChildren(el) {
  if (Array.isArray(el.children)) {
    el.children.length = 0;
  } else {
    el.textContent = '';
  }
}

function formatSaved(msg, bytes) {
  const label = formatBytes(typeof bytes === 'number' && bytes >= 0 ? bytes : 0);
  const tpl = msg('recoverSavedBytes', 'Saved $1');
  return tpl.replace('$1', label);
}

export function createRecoveryBanner({ container, msg, onStop } = {}) {
  function render(state) {
    if (!container) return;
    clearChildren(container);
    if (!state || typeof state !== 'object' || !state.status) {
      container.hidden = true;
      return;
    }

    const title = document.createElement('div');
    title.className = 'recovery-title';

    if (state.status === 'waiting') {
      title.textContent = msg('recoverWaitingTitle', 'Getting a new link for this task');
      container.appendChild(title);

      const meta = document.createElement('div');
      meta.className = 'recovery-meta';
      const name = typeof state.fileName === 'string' ? state.fileName : '';
      const saved = formatSaved(msg, state.savedBytes);
      meta.textContent = name ? `${name} · ${saved}` : saved;
      container.appendChild(meta);

      const stopBtn = document.createElement('button');
      stopBtn.type = 'button';
      stopBtn.className = 'task-btn recovery-stop';
      stopBtn.textContent = msg('recoverStopWaiting', 'Stop waiting');
      stopBtn.addEventListener('click', () => {
        if (typeof onStop === 'function') onStop(state.sessionRef || '');
      });
      container.appendChild(stopBtn);
      container.hidden = false;
      return;
    }

    if (state.status === 'completed') {
      if (state.outcome === 'continued') {
        title.textContent = msg('recoverContinued', 'Continued from saved position');
      } else if (state.outcome === 'must_redownload') {
        title.textContent = msg('recoverMustRedownload', 'Must re-download');
      } else {
        title.textContent = msg('recoverKeptProgress', 'Not replaced, original progress kept');
      }
    } else if (state.status === 'restart_lost') {
      title.textContent = msg('recoverRestartLost', 'Background restarted, waiting stopped');
    } else if (state.status === 'expired') {
      title.textContent = msg('recoverExpired', 'Waiting timed out');
    } else if (state.status === 'canceled') {
      title.textContent = msg('recoverCanceled', 'Stopped waiting');
    } else {
      container.hidden = true;
      return;
    }

    container.appendChild(title);
    container.hidden = false;
  }

  return { render };
}

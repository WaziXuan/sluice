// Shared by the popup and the isolated page panel. Only opaque IDs leave the UI.
globalThis.sluiceMedia = (() => {
  const selections = new Map();
  let currentDocGen = '';

  function setDocGen(docGen) {
    const next = typeof docGen === 'string' ? docGen : '';
    if (next !== currentDocGen) {
      selections.clear();
      currentDocGen = next;
    }
  }

  function chooseAnchor(candidates, opts = {}) {
    const list = Array.isArray(candidates) ? candidates : [];
    const { panelOpen = false, lockedPlayerId = null, lastInteractedPlayerId = null } = opts;
    if (panelOpen && lockedPlayerId) return list.find((c) => c.playerId === lockedPlayerId) || null;
    if (!list.length) return null;
    if (lastInteractedPlayerId) {
      const preferred = list.find((c) => c.playerId === lastInteractedPlayerId);
      if (preferred) return preferred;
    }
    return list.reduce((best, c) => ((c.pos?.area || 0) > (best.pos?.area || 0) ? c : best));
  }

  function node(tag, cls, text) {
    const el = document.createElement(tag);
    if (cls) el.className = cls;
    if (text !== undefined && text !== null) el.textContent = text;
    return el;
  }

  function picker(entry, msg) {
    const choices = entry.nativeChoices?.length ? entry.nativeChoices : (entry.autoOnlyReason ? [] : entry.choices);
    if (entry.protected || !choices?.length) return null;
    const id = entry.groupId || entry.id;
    const select = node('select', 'quality');
    select.setAttribute('aria-label', msg('qualityLabel') + ' · ' + (entry.name || ''));
    for (const choice of [{ id: '', label: msg('qualityAuto') }, ...choices]) {
      const option = node('option', '', choice.label);
      option.value = choice.id;
      option.selected = selections.get(id) === choice.id;
      select.appendChild(option);
    }
    select.addEventListener('change', () => {
      if (selections.size >= 50) selections.delete(selections.keys().next().value);
      selections.set(id, select.value);
    });
    return select;
  }

  function soundPicker(group, msg) {
    if (!group.sounds?.length) return null;
    const id = 'sound:' + (group.groupId || group.id);
    const select = node('select', 'quality');
    select.setAttribute('aria-label', msg('soundLabel') + ' · ' + (group.name || ''));
    for (const sound of [{ id: '', label: msg('soundNone') }, ...group.sounds]) {
      const option = node('option', '', sound.id ? msg('soundAdd', '+ $1').replace('$1', () => sound.label) : sound.label);
      option.value = sound.id;
      option.selected = selections.get(id) === sound.id;
      select.appendChild(option);
    }
    select.addEventListener('change', () => {
      if (selections.size >= 50) selections.delete(selections.keys().next().value);
      selections.set(id, select.value);
    });
    return select;
  }

  function selected(id) { return selections.get(id) || ''; }

  function visible(enabled, hidden, playing, open, entries) {
    return enabled && !hidden && (playing || open)
      && entries.some((e) => !e.protected && (e.kind === 'video' || e.kind === 'hls'));
  }

  // Input is the player clipped to any scrolling ancestors (viewport CSS pixels).
  function placement(rect, width, height) {
    const left = Math.max(0, rect.left);
    const top = Math.max(0, rect.top);
    const w = Math.min(width, rect.right) - left;
    const h = Math.min(height, rect.bottom) - top;
    if (w < 132 || h < 74) return null;
    const x = Math.round(left + 10);
    const y = Math.round(top + 10);
    const menuX = Math.max(8, Math.min(x, width - 328));
    const below = height - y - 46;
    const above = below < 200 && y - 14 > below;
    return { x, y, area: w * h, menuX, above, height: Math.min(380, above ? y - 14 : below) };
  }

  function renderRows(target, items, { msg, onDownload, isCurrent }) {
    for (const group of items) {
      const id = group.groupId || group.id;
      const row = node('div', group.protected ? 'item item-protected' : (isCurrent ? 'item item-current' : 'item'));
      row.setAttribute('data-group-id', id);
      row.setAttribute('role', 'group');
      const displayName = group.name || group.host || '';
      row.setAttribute('aria-label', displayName);

      const meta = node('div', 'meta');
      const name = node('div', 'name', displayName);
      name.title = displayName;
      meta.appendChild(name);

      const tags = node('div', 'tags');
      const typeText = group.kind === 'audio'
        ? msg('groupAudioOnly', msg('typeAudio', 'audio'))
        : (group.typeKey ? msg(group.typeKey, group.kind || '') : (group.kind || ''));
      tags.appendChild(node('span', 'badge', typeText));
      if (group.sizeLabel) tags.appendChild(node('span', '', group.sizeLabel));
      if (group.mergedCount > 1) {
        tags.appendChild(node('span', 'badge', msg('groupMerged', '$1').replace('$1', String(group.mergedCount))));
      }
      if (isCurrent && group.confidence && group.confidence !== 'low') {
        tags.appendChild(node('span', 'badge', msg(group.confidence === 'high' ? 'groupConfidenceHigh' : 'groupConfidenceMedium', group.confidence)));
      }
      const quality = picker(group, msg);
      if (quality) tags.appendChild(quality);
      else if (group.autoOnlyReason === 'externalAudio' && !group.protected) {
        tags.appendChild(node('span', 'badge', msg('qualityAuto', 'Auto')));
      }
      const sound = group.protected ? null : soundPicker(group, msg);
      if (sound) tags.appendChild(sound);
      if (group.protected) {
        const prot = node('span', 'badge badge-protected', msg('protected', 'Protected'));
        prot.title = msg('protectedHint', '');
        tags.appendChild(prot);
      }
      meta.appendChild(tags);

      if (group.autoOnlyReason === 'externalAudio' && !group.protected && !group.nativeChoices?.length) {
        meta.appendChild(node('div', 'group-note', msg('trackAutoOnly', msg('groupAutoOnlyExternalAudio', ''))));
      }
      row.appendChild(meta);

      const action = node('button', 'action', msg('download', 'Download'));
      action.type = 'button';
      if (group.protected) {
        action.disabled = true;
        action.title = msg('protectedHint', '');
      } else {
        action.addEventListener('click', () => {
          const choice = quality ? quality.value : '';
          if (onDownload) onDownload(group, choice, action, sound ? sound.value : '');
        });
      }
      if (group.soundOnly && !group.protected) {
        const only = node('button', 'action action-quiet', msg('groupAudioOnly', 'Audio only'));
        only.type = 'button';
        only.addEventListener('click', () => {
          if (onDownload) onDownload(group, quality ? quality.value : '', only, 'only');
        });
        const actions = node('div', 'actions');
        actions.appendChild(action);
        actions.appendChild(only);
        row.appendChild(actions);
      } else row.appendChild(action);
      target.appendChild(row);
    }
  }

  function renderGroupedList(container, state, opts = {}) {
    const { msg = (k, fb = '') => fb || k, onDownload } = opts;
    if (state && typeof state.docGen === 'string') setDocGen(state.docGen);
    container.textContent = '';
    const current = Array.isArray(state?.current) ? state.current : [];
    const others = Array.isArray(state?.others) ? state.others : [];
    if (!current.length && !others.length) {
      container.appendChild(node('div', 'empty', msg('empty', '')));
      return;
    }
    container.setAttribute?.('role', 'group');
    if (current.length) {
      const curLabel = msg('groupCurrent', 'Current player');
      container.setAttribute?.('aria-label', curLabel);
      container.appendChild(node('div', 'group-heading group-heading-current', curLabel));
      renderRows(container, current, { msg, onDownload, isCurrent: true });
      if (others.length) {
        const otherLabel = msg('groupOthers', 'Other videos ($1)').replace('$1', String(others.length));
        const details = node('details', 'group-others');
        details.setAttribute('aria-label', otherLabel);
        details.appendChild(node('summary', 'group-heading', otherLabel));
        renderRows(details, others, { msg, onDownload, isCurrent: false });
        container.appendChild(details);
      }
    } else {
      const unconfirmedLabel = msg('groupUnconfirmed', 'May not be the video you are watching ($1)').replace('$1', String(others.length));
      container.setAttribute?.('aria-label', unconfirmedLabel);
      container.appendChild(node('div', 'group-heading', unconfirmedLabel));
      renderRows(container, others, { msg, onDownload, isCurrent: false });
    }
  }

  return { picker, selected, visible, placement, setDocGen, chooseAnchor, renderGroupedList };
})();

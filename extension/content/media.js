// Shared by the popup and the isolated page panel. Only opaque IDs leave the UI.
globalThis.sluiceMedia = (() => {
  const selections = new Map();
  let currentDocGen = '';

  function setDocGen(docGen) {
    const next = typeof docGen === 'string' ? docGen : '';
    if (next !== currentDocGen) {
      selections.clear();
      sends.clear();
      currentDocGen = next;
    }
  }

  // What was asked for in this list and what came of it. A row is drawn from this
  // alone, so it says the same however often, and in whatever order, it is redrawn.
  const sends = new Map();
  let sendCount = 0;
  let changes = 0;

  function sendKey(group, sound) { return (group.groupId || group.id) + (sound === 'only' ? ':only' : ''); }

  /** Starts a download once; null while the same one is still on its way. */
  function begin(group, sound = '') {
    const key = sendKey(group, sound);
    if (sends.get(key)?.state === 'busy') return null;
    const run = ++sendCount;
    sends.set(key, { state: 'busy', run });
    changes += 1;
    return (ok) => {
      // The list may belong to another page by now, or the row to a newer attempt.
      if (sends.get(key)?.run !== run) return;
      changes += 1;
      if (ok) sends.set(key, { state: 'sent', run });
      else sends.delete(key);
    };
  }

  /** Another number whenever a row may have to look different. */
  function sendsChanged() { return changes; }

  function sendState(group, sound = '') { return sends.get(sendKey(group, sound))?.state || ''; }

  function wasSent(group) { return sendState(group) === 'sent' || sendState(group, 'only') === 'sent'; }

  /** Another quality is another download: the row offers it as if new. */
  function choose(group, id, value) {
    if (selections.size >= 50) selections.delete(selections.keys().next().value);
    selections.set(id, value);
    for (const sound of ['', 'only']) {
      if (sendState(group, sound) !== 'sent') continue;
      sends.delete(sendKey(group, sound));
      changes += 1;
    }
  }

  /** Redraws a list and leaves the keyboard focus, an open group and an open menu as they were. */
  function redraw(container, root, draw) {
    const had = root?.activeElement;
    const inside = !!had?.dataset?.part && !!container.contains?.(had);
    let menuOpen = false;
    try { menuOpen = inside && had.matches('select:open'); } catch { /* an older Chrome */ }
    if (menuOpen) {
      const events = ['change', 'blur', 'keyup', 'click'];
      const again = () => {
        for (const event of events) had.removeEventListener(event, again);
        redraw(container, root, draw);
      };
      for (const event of events) had.addEventListener(event, again);
      return;
    }
    const row = inside ? had.closest('[data-group-id]')?.dataset.groupId : undefined;
    const opened = container.querySelector?.('details')?.open === true;
    draw();
    if (opened) {
      const details = container.querySelector('details');
      if (details) details.open = true;
    }
    if (!inside) return;
    const place = row === undefined ? container
      : [...container.querySelectorAll('[data-group-id]')].find((el) => el.dataset.groupId === row);
    place?.querySelector(`[data-part="${had.dataset.part}"]`)?.focus({ preventScroll: true });
  }

  function chooseAnchor(candidates, opts = {}) {
    const list = Array.isArray(candidates) ? candidates : [];
    const {
      panelOpen = false,
      lockedPlayerId = null,
      hoveredPlayerId = null,
      lastInteractedPlayerId = null,
      lastPlayedPlayerId = null,
    } = opts;
    if (panelOpen && lockedPlayerId) return list.find((c) => c.playerId === lockedPlayerId) || null;
    if (!list.length) return null;
    const byArea = (items) => items.reduce((best, c) => ((c.pos?.area || 0) > (best.pos?.area || 0) ? c : best));
    if (hoveredPlayerId) {
      const hovered = list.find((c) => c.playerId === hoveredPlayerId);
      if (hovered) return hovered;
    }
    const playing = list.filter((c) => c.playing === true);
    if (playing.length) {
      if (lastInteractedPlayerId) {
        const interacted = playing.find((c) => c.playerId === lastInteractedPlayerId);
        if (interacted) return interacted;
      }
      return byArea(playing);
    }
    if (lastInteractedPlayerId) {
      const interacted = list.find((c) => c.playerId === lastInteractedPlayerId);
      if (interacted) return interacted;
    }
    if (lastPlayedPlayerId) {
      const played = list.find((c) => c.playerId === lastPlayedPlayerId);
      if (played) return played;
    }
    const nonDecorative = list.filter((c) => c.decorative !== true);
    return byArea(nonDecorative.length ? nonDecorative : list);
  }

  const SAFE_THUMB_RE = /^data:image\/(?:webp|jpeg|png);base64,[A-Za-z0-9+/=]{16,16384}$/;

  function node(tag, cls, text) {
    const el = document.createElement(tag);
    if (cls) el.className = cls;
    if (text !== undefined && text !== null) el.textContent = text;
    return el;
  }

  function picker(entry, msg, onChange) {
    const choices = entry.nativeChoices?.length ? entry.nativeChoices : (entry.autoOnlyReason ? [] : entry.choices);
    if (entry.protected || !choices?.length) return null;
    const id = entry.groupId || entry.id;
    const select = node('select', 'quality');
    select.setAttribute('data-part', 'quality');
    select.setAttribute('aria-label', msg('qualityLabel') + ' · ' + (entry.name || ''));
    for (const choice of [{ id: '', label: msg('qualityAuto') }, ...choices]) {
      const text = choice.sizeLabel && !String(choice.label || '').includes(choice.sizeLabel)
        ? `${choice.label} · ${choice.sizeLabel}`
        : choice.label;
      const option = node('option', '', text);
      option.value = choice.id;
      option.selected = selections.get(id) === choice.id;
      select.appendChild(option);
    }
    select.addEventListener('change', () => { choose(entry, id, select.value); onChange?.(); });
    return select;
  }

  function soundPicker(group, msg, onChange) {
    if (!group.sounds?.length) return null;
    const id = 'sound:' + (group.groupId || group.id);
    const select = node('select', 'quality');
    select.setAttribute('data-part', 'sound');
    select.setAttribute('aria-label', msg('soundLabel') + ' · ' + (group.name || ''));
    for (const sound of [{ id: '', label: msg('soundNone') }, ...group.sounds]) {
      const option = node('option', '', sound.id ? msg('soundAdd', '+ $1').replace('$1', () => sound.label) : sound.label);
      option.value = sound.id;
      option.selected = selections.get(id) === sound.id;
      select.appendChild(option);
    }
    select.addEventListener('change', () => { choose(group, id, select.value); onChange?.(); });
    return select;
  }

  function selected(id) { return selections.get(id) || ''; }

  function visible(enabled, hidden, hasCandidate, open, entries) {
    return enabled && !hidden && (hasCandidate || open)
      && Array.isArray(entries)
      && entries.some((e) => !e.protected && (e.kind === 'video' || e.kind === 'hls'));
  }

  const EDGE = 10;
  const GAP = 6;
  // Chrome's own bar with its timeline, and the bars of most sites.
  const BOTTOM_BAR = 72;
  const BUTTON = { width: 104, height: 28 };

  /**
   * Where the button goes: `rect` is the player clipped to any scrolling ancestors
   * (viewport CSS pixels), `controls` are the boxes of the player's own controls and
   * of page parts that lie over it. Top left if it is free, else top right, else the next
   * free place from the top down, else nowhere: the toolbar can still download. `keep` is where it
   * was (from the corner of the player) and wins while it is free, so that the button
   * does not jump back and forth as the controls come and go.
   */
  function placement(rect, width, height, controls = [], button = BUTTON, keep = null) {
    const left = Math.max(0, rect.left);
    const top = Math.max(0, rect.top);
    const right = Math.min(width, rect.right);
    const bottom = Math.min(height, rect.bottom);
    const minX = Math.ceil(left + EDGE);
    const minY = Math.ceil(top + EDGE);
    const maxX = Math.floor(right - EDGE - button.width);
    const maxY = Math.floor(bottom - BOTTOM_BAR - button.height);
    if (right - left < 132 || maxX < minX || maxY < minY) return null;
    const near = controls.filter((c) => c.right > left && c.left < right && c.bottom > top && c.top < bottom);
    const free = (x, y) => x >= minX && x <= maxX && y >= minY && y <= maxY
      && !near.some((c) => x < c.right + GAP && x + button.width > c.left - GAP
        && y < c.bottom + GAP && y + button.height > c.top - GAP);
    const place = (x, y) => {
      const menu = menuPlace(x, y, width, height);
      // A frame too low for the panel would open one that shows nothing.
      return menu.height < 120 ? null : { x, y, area: (right - left) * (bottom - top), ...menu };
    };
    if (keep && free(minX + keep.x, minY + keep.y)) return place(minX + keep.x, minY + keep.y);
    const rows = [minY, ...near.map((c) => Math.ceil(c.bottom + GAP))].sort((a, b) => a - b);
    // The corners first: a title often stands next to the control in the left one.
    const columns = [minX, maxX, ...near.map((c) => Math.ceil(c.right + GAP)).sort((a, b) => a - b)];
    for (const y of rows) {
      const x = columns.find((at) => free(at, y));
      if (x !== undefined) return place(x, y);
    }
    return null;
  }

  function menuPlace(x, y, width, height) {
    const menuX = Math.max(8, Math.min(x, width - 328));
    const below = height - y - 46;
    const above = below < 200 && y - 14 > below;
    return { menuX, above, height: Math.min(380, above ? y - 14 : below) };
  }

  /** Draws a button from the state of its download. */
  function paintAction(button, group, sound, primary, msg) {
    const state = sendState(group, sound);
    const plain = sound === 'only' ? msg('groupAudioOnly', 'Audio only') : msg('download', 'Download');
    button.textContent = state === 'busy' ? msg('sending', 'Sending…') : state === 'sent' ? msg('downloadAgain', 'Download again') : plain;
    button.className = primary && state !== 'sent' ? 'action' : 'action action-quiet';
    // Not `disabled`: that would throw the keyboard focus out of the list.
    button.setAttribute('aria-disabled', String(state === 'busy'));
    button.setAttribute('aria-busy', String(state === 'busy'));
  }

  function renderRows(target, items, { msg, onDownload, onHover, isCurrent, primary = false }) {
    for (const [index, group] of items.entries()) {
      const id = group.groupId || group.id;
      const row = node('div', group.protected ? 'item item-protected' : (isCurrent ? 'item item-current' : 'item'));
      row.setAttribute('data-group-id', id);
      row.setAttribute('role', 'group');
      const displayName = group.name || group.host || '';
      row.setAttribute('aria-label', displayName);
      if (onHover && group.playerId) {
        row.addEventListener('pointerenter', () => onHover(group));
        row.addEventListener('pointerleave', () => onHover(null));
        row.addEventListener('focusin', () => onHover(group));
        row.addEventListener('focusout', () => onHover(null));
      }

      if (typeof group.thumb === 'string' && SAFE_THUMB_RE.test(group.thumb)) {
        const thumb = node('img', 'thumb');
        thumb.src = group.thumb;
        thumb.alt = '';
        thumb.setAttribute('aria-hidden', 'true');
        row.appendChild(thumb);
      }

      const meta = node('div', 'meta');
      const name = node('div', 'name', displayName);
      name.title = displayName;
      meta.appendChild(name);

      const tags = node('div', 'tags');
      const typeText = group.kind === 'audio'
        ? msg('groupAudioOnly', msg('typeAudio', 'audio'))
        : (group.typeKey ? msg(group.typeKey, group.kind || '') : (group.kind || ''));
      tags.appendChild(node('span', 'badge', typeText));
      if (group.live) {
        tags.appendChild(node('span', 'badge', msg('groupLive', 'Live')));
      } else if (group.durationLabel) {
        tags.appendChild(node('span', 'tag-duration', group.durationLabel));
      }
      const activeChoices = group.nativeChoices?.length
        ? group.nativeChoices
        : (Array.isArray(group.choices) ? group.choices : []);
      const hasAnyRes = Boolean(group.resolutionLabel || activeChoices.some((c) => c && c.resolutionLabel));
      const hasAnySize = Boolean(group.sizeLabel || activeChoices.some((c) => c && c.sizeLabel));
      const resSpan = hasAnyRes ? node('span', 'tag-res', group.resolutionLabel || '') : null;
      if (resSpan) tags.appendChild(resSpan);
      const sizeSpan = hasAnySize ? node('span', 'tag-size', group.sizeLabel || '') : null;
      if (sizeSpan) tags.appendChild(sizeSpan);
      if (isCurrent && group.confidence === 'medium') {
        tags.appendChild(node('span', 'badge', msg('groupConfidenceMedium', group.confidence)));
      }
      let sent = null;
      if (wasSent(group)) {
        sent = node('span', 'sent', msg('sendOk', 'Sent to Sluice'));
        tags.appendChild(sent);
      }
      const buttons = [];
      let quality = null;
      const syncSelectedTraits = () => {
        const val = quality ? quality.value : '';
        const picked = val ? activeChoices.find((c) => c.id === val) : null;
        if (resSpan) {
          const nextRes = picked ? (picked.resolutionLabel || '') : (group.resolutionLabel || '');
          resSpan.textContent = nextRes;
          resSpan.hidden = !nextRes;
        }
        if (sizeSpan) {
          const nextSize = picked ? (picked.sizeLabel || '') : (group.sizeLabel || '');
          sizeSpan.textContent = nextSize;
          sizeSpan.hidden = !nextSize;
        }
      };
      const chosen = () => {
        if (sent) sent.hidden = !wasSent(group);
        syncSelectedTraits();
        for (const paint of buttons) paint();
      };
      quality = picker(group, msg, chosen);
      syncSelectedTraits();
      if (quality) tags.appendChild(quality);
      else if (group.autoOnlyReason === 'externalAudio' && !group.protected) {
        tags.appendChild(node('span', 'badge', msg('qualityAuto', 'Auto')));
      }
      const sound = group.protected ? null : soundPicker(group, msg, chosen);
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

      const actionFor = (part, first, soundOf) => {
        const button = node('button', '', '');
        button.type = 'button';
        button.setAttribute('data-part', part);
        const paint = () => paintAction(button, group, part, first, msg);
        buttons.push(paint);
        paint();
        if (group.protected) {
          button.disabled = true;
          button.title = msg('protectedHint', '');
          return button;
        }
        button.addEventListener('click', () => {
          const finish = begin(group, part);
          if (!finish) return;
          chosen();
          if (onDownload) onDownload(group, quality ? quality.value : '', button, soundOf(), finish);
        });
        return button;
      };
      const action = actionFor('get', primary && index === 0, () => (sound ? sound.value : ''));
      if (group.soundOnly && !group.protected) {
        const only = actionFor('only', false, () => 'only');
        const actions = node('div', 'actions');
        actions.appendChild(action);
        actions.appendChild(only);
        row.appendChild(actions);
      } else row.appendChild(action);
      target.appendChild(row);
    }
  }

  function renderGroupedList(container, state, opts = {}) {
    const { msg = (k, fb = '') => fb || k, onDownload, onHover } = opts;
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
      renderRows(container, current, { msg, onDownload, onHover, isCurrent: true, primary: true });
      if (others.length) {
        const otherLabel = msg('groupOthers', 'Other videos ($1)').replace('$1', String(others.length));
        const details = node('details', 'group-others');
        details.setAttribute('aria-label', otherLabel);
        const summary = node('summary', 'group-heading', otherLabel);
        summary.setAttribute('data-part', 'others');
        details.appendChild(summary);
        renderRows(details, others, { msg, onDownload, onHover, isCurrent: false });
        container.appendChild(details);
      }
    } else {
      const unconfirmedLabel = msg('groupUnconfirmed', 'May not be the video you are watching ($1)').replace('$1', String(others.length));
      container.setAttribute?.('aria-label', unconfirmedLabel);
      container.appendChild(node('div', 'group-heading', unconfirmedLabel));
      renderRows(container, others, { msg, onDownload, onHover, isCurrent: false, primary: others.length === 1 });
    }
  }

  function patchThumbs(container, state) {
    if (!container || typeof container.querySelectorAll !== 'function') return;
    const all = [...(state?.current || []), ...(state?.others || [])];
    const byId = new Map(all.map((g) => [String(g.groupId || g.id), g]));
    for (const row of container.querySelectorAll('[data-group-id]')) {
      const g = byId.get(row.getAttribute('data-group-id'));
      const valid = g && typeof g.thumb === 'string' && SAFE_THUMB_RE.test(g.thumb) ? g.thumb : '';
      const existing = typeof row.querySelector === 'function' ? row.querySelector('img.thumb') : null;
      if (valid) {
        if (existing) {
          if (existing.src !== valid) existing.src = valid;
        } else {
          const thumb = node('img', 'thumb');
          thumb.src = valid;
          thumb.alt = '';
          thumb.setAttribute('aria-hidden', 'true');
          row.insertBefore(thumb, row.firstChild);
        }
      } else if (existing) {
        existing.remove();
      }
    }
  }

  function stripThumbs(state) {
    const clean = (list) => (Array.isArray(list) ? list.map(({ thumb: _t, ...rest }) => rest) : []);
    return { docGen: state?.docGen, current: clean(state?.current), others: clean(state?.others) };
  }

  return { picker, selected, visible, placement, setDocGen, chooseAnchor, begin, sendState, sendsChanged, redraw, patchThumbs, stripThumbs, renderGroupedList };
})();

// Regression tests for task summaries, ordering, badge priority, profile binding,
// service-worker restart recovery, restricted actions, and popup polling (03A-03E).
import test from 'node:test';
import assert from 'node:assert/strict';

import {
  MAX_RECENT_DONE,
  POLL_INTERVAL_MS,
  computeBadge,
  createTaskStore,
  isOwnPopupSender,
  orderSummaries,
  sanitizeDisplayName,
  toTaskSummary,
  validateActionRequest,
} from '../sw/tasks.js';
import {
  createTasksView,
  formatEta,
  formatMetaText,
  percentOf,
} from '../popup/tasks.js';

function memoryStorage() {
  let data = {};
  return {
    get: async (keys) => {
      if (keys === null || keys === undefined) return structuredClone(data);
      const list = Array.isArray(keys) ? keys : [keys];
      const out = {};
      for (const k of list) {
        if (k in data) out[k] = structuredClone(data[k]);
      }
      return out;
    },
    set: async (obj) => {
      Object.assign(data, structuredClone(obj));
    },
    remove: async (keys) => {
      for (const k of Array.isArray(keys) ? keys : [keys]) delete data[k];
    },
    all: () => structuredClone(data),
  };
}

function fakeHost(handler) {
  let connects = 0;
  let disconnects = 0;
  let messages = 0;
  const connectNative = () => {
    connects += 1;
    let onMsg = null;
    let onDisc = null;
    let closed = false;
    return {
      onMessage: { addListener: (fn) => { onMsg = fn; } },
      onDisconnect: { addListener: (fn) => { onDisc = fn; } },
      disconnect: () => {
        if (!closed) {
          closed = true;
          disconnects += 1;
        }
      },
      postMessage: (m) => {
        messages += 1;
        Promise.resolve().then(() => handler(m, {
          reply: (msg) => { if (!closed && onMsg) onMsg(msg); },
          disconnect: () => { if (!closed) { closed = true; disconnects += 1; onDisc?.(); } },
        }));
      },
    };
  };
  return {
    connectNative,
    stats: () => ({ connects, disconnects, messages }),
  };
}

const POPUP_URL = 'chrome-extension://self/popup/popup.html';
const EXT_BASE = 'chrome-extension://self/';

test('03C: toTaskSummary strips url, path, headers and sanitizes untrusted names', () => {
  const s = toTaskSummary(
    {
      id: 42,
      url: 'https://secret.test/f.zip?token=hunter2',
      dir: 'C:\\Users\\Alice\\Downloads',
      headers: [['Cookie', 'sid=hunter2']],
      file_name: 'C:\\Users\\Alice\\private\\doc\u202e\n.pdf',
      state: 'running',
      done: 50,
      total: 0,
      bytes_per_sec: 10,
      eta_secs: 99,
    },
    't_0000000000000000000000000000002a',
    3,
  );
  const json = JSON.stringify(s);
  assert.equal(json.includes('hunter2'), false);
  assert.equal(json.includes('secret.test'), false);
  assert.equal(json.includes('Alice'), false);
  assert.equal(json.includes('"url"'), false);
  assert.equal(json.includes('"dir"'), false);
  assert.equal(json.includes('"headers"'), false);
  assert.equal(json.includes('"id"'), false);
  assert.equal(s.total, null, 'total=0 must become null so no percentage is drawn');
  assert.equal(s.eta, null, 'no eta when total is unknown');
  assert.equal(s.name, 'doc.pdf');
  assert.deepEqual(s.actions, ['pause']);
  assert.equal(s.rev, 3);
  assert.equal(sanitizeDisplayName('https://evil.test/x?token=abc'), 'download');
});

test('03A: records survive service-worker restart and reject wrong-profile refs', async () => {
  const storage = memoryStorage();
  const host1 = fakeHost((m, ch) => {
    if (m.cmd === 'summaries') {
      ch.reply({
        seq: m.seq,
        reply: 'summaries',
        summaries: m.items.map((it) => ({
          ref: it.ref,
          name: 'archive.zip',
          state: 'running',
          received: 120,
          total: 1000,
          speed: 30,
          eta: 29,
          actions: ['pause', 'cancel'],
          rev: 0,
        })),
        missing: [],
      });
    }
  });
  const store1 = createTaskStore({ storage, connectNative: host1.connectNative });
  const rec = await store1.recordCaptured({
    correlation: 'c1',
    id: 7,
    task: {
      id: 7,
      file_name: 'archive.zip',
      state: 'awaiting_confirm',
      done: 0,
      total: 1000,
      bytes_per_sec: 0,
      eta_secs: null,
    },
  });
  assert.equal(rec.outcome, 'awaiting');
  assert.match(rec.ref, /^t_[a-f0-9]{32}$/);

  const store2 = createTaskStore({ storage, connectNative: host1.connectNative });
  const list = await store2.list();
  assert.equal(list.length, 1);
  assert.equal(list[0].ref, rec.ref);
  assert.equal(list[0].state, 'awaiting');

  const foreignRef = 't_' + 'f'.repeat(32);
  const res = await store2.runAction({ ref: foreignRef, action: 'cancel' });
  assert.equal(res.ok, false);
  assert.equal(res.outcome, 'invalid_ref');

  const raw = storage.all();
  raw.sluiceTasks.items[0].profileId = 'other-profile';
  await storage.set(raw);
  const store3 = createTaskStore({ storage, connectNative: host1.connectNative });
  assert.equal((await store3.list()).length, 0);
  const tampered = await store3.runAction({ ref: rec.ref, action: 'confirm' });
  assert.equal(tampered.ok, false);
  assert.equal(tampered.outcome, 'invalid_ref');
});

test('03E: ordering places awaiting, attention, active, paused, then at most 5 done', () => {
  const mk = (ref, state, updatedAt) => ({ ref, state, updatedAt, name: ref, received: 0, total: null, speed: null, eta: null, actions: [], rev: 1 });
  const items = [
    mk('d1', 'done', 1),
    mk('d2', 'done', 2),
    mk('d3', 'done', 3),
    mk('d4', 'done', 4),
    mk('d5', 'done', 5),
    mk('d6', 'done', 6),
    mk('a1', 'awaiting', 1),
    mk('f1', 'failed', 2),
    mk('u1', 'unknown', 3),
    mk('r1', 'running', 4),
    mk('p1', 'paused', 5),
  ];
  const ordered = orderSummaries(items);
  assert.equal(MAX_RECENT_DONE, 5);
  assert.deepEqual(
    ordered.map((x) => x.ref),
    ['a1', 'u1', 'f1', 'r1', 'p1', 'd6', 'd5', 'd4', 'd3', 'd2'],
  );
});

test('03E: unified badge priority is awaiting > attention > active > page > empty', () => {
  assert.equal(computeBadge({ awaiting: 2, attention: 3, active: 4, pageEntries: 5 }).kind, 'awaiting');
  assert.equal(computeBadge({ awaiting: 2, attention: 3, active: 4, pageEntries: 5 }).text, '2');
  assert.equal(computeBadge({ awaiting: 0, attention: 3, active: 4, pageEntries: 5 }).kind, 'attention');
  assert.equal(computeBadge({ awaiting: 0, attention: 0, active: 4, pageEntries: 5 }).kind, 'active');
  assert.equal(computeBadge({ awaiting: 0, attention: 0, active: 0, pageEntries: 5 }).kind, 'page');
  assert.equal(computeBadge({ awaiting: 0, attention: 0, active: 0, pageEntries: 0 }).kind, 'empty');
  assert.equal(computeBadge({ awaiting: 0, attention: 0, active: 0, pageEntries: 0 }).text, '');
});

test('03B: confirm executes at most once across double clicks and lost reply stays unknown', async () => {
  const storage = memoryStorage();
  let confirmCalls = 0;
  let dropConfirmReply = false;
  const host = fakeHost((m, ch) => {
    if (m.cmd === 'task_action' && m.action === 'confirm') {
      confirmCalls += 1;
      if (dropConfirmReply) {
        ch.disconnect();
        return;
      }
      ch.reply({
        seq: m.seq,
        reply: 'summary',
        outcome: 'ok',
        summary: {
          ref: m.ref, name: 'a.bin', state: 'queued',
          received: 0, total: 100, speed: null, eta: null, actions: ['pause', 'cancel'], rev: 1,
        },
      });
    }
  });
  const store = createTaskStore({ storage, connectNative: host.connectNative });
  const r1 = await store.recordCaptured({
    correlation: 'c1',
    id: 1,
    task: { id: 1, file_name: 'a.bin', state: 'awaiting_confirm', done: 0, total: 100 },
  });
  const [a, b] = await Promise.all([
    store.runAction({ ref: r1.ref, action: 'confirm' }),
    store.runAction({ ref: r1.ref, action: 'confirm' }),
  ]);
  assert.equal(confirmCalls, 1);
  assert.equal(a.ok, true);
  assert.equal(b.ok, false);
  assert.equal(b.outcome, 'duplicate');

  dropConfirmReply = true;
  const r2 = await store.recordCaptured({
    correlation: 'c2',
    id: 2,
    task: { id: 2, file_name: 'b.bin', state: 'awaiting_confirm', done: 0, total: 100 },
  });
  const lost = await store.runAction({ ref: r2.ref, action: 'confirm' });
  assert.equal(lost.ok, false);
  assert.equal(lost.outcome, 'unknown');
  assert.equal(lost.summary.state, 'unknown');
  const retry = await store.runAction({ ref: r2.ref, action: 'confirm' });
  assert.equal(retry.ok, false);
  assert.equal(confirmCalls, 2);
});

test('03B: pause racing with done reports done and never overwrites done with paused', async () => {
  const storage = memoryStorage();
  const host = fakeHost((m, ch) => {
    if (m.cmd === 'task_action' && m.action === 'pause') {
      ch.reply({
        seq: m.seq,
        reply: 'summary',
        outcome: 'already_done',
        summary: {
          ref: m.ref, name: 'done.bin', state: 'done',
          received: 500, total: 500, speed: null, eta: null, actions: [], rev: 2,
        },
      });
    }
  });
  const store = createTaskStore({ storage, connectNative: host.connectNative });
  const rec = await store.recordCaptured({
    correlation: 'p1',
    id: 9,
    task: { id: 9, file_name: 'done.bin', state: 'running', done: 499, total: 500 },
  });
  const res = await store.runAction({ ref: rec.ref, action: 'pause' });
  assert.equal(res.outcome, 'already_done');
  assert.equal(res.summary.state, 'done');
  const after = await store.list();
  assert.equal(after[0].state, 'done');
});

test('03C: sender check and action validation block content scripts, locate, raw ids and paths', () => {
  assert.equal(isOwnPopupSender({ id: 'self', url: POPUP_URL }, 'self', EXT_BASE), true);
  assert.equal(isOwnPopupSender({ id: 'self', url: POPUP_URL + '?a=1' }, 'self', EXT_BASE), true);
  assert.equal(isOwnPopupSender({ id: 'self', url: POPUP_URL + '.evil' }, 'self', EXT_BASE), false);
  assert.equal(isOwnPopupSender({ id: 'self', url: 'chrome-extension://self/welcome/welcome.html' }, 'self', EXT_BASE), false);
  assert.equal(isOwnPopupSender({ id: 'self', url: 'https://example.test/', tab: { id: 1 } }, 'self', EXT_BASE), false);
  assert.equal(isOwnPopupSender({ id: 'other', url: POPUP_URL }, 'self', EXT_BASE), false);

  const validRef = 't_' + 'a'.repeat(32);
  assert.equal(validateActionRequest({ ref: validRef, action: 'confirm' }).ok, true);
  assert.equal(validateActionRequest({ ref: validRef, action: 'locate' }).ok, false);
  assert.equal(validateActionRequest({ ref: validRef, action: 'remove' }).ok, false);
  assert.equal(validateActionRequest({ ref: validRef, action: 'cancel', id: 1 }).ok, false);
  assert.equal(validateActionRequest({ ref: validRef, action: 'cancel', path: 'C:\\x' }).ok, false);
  assert.equal(validateActionRequest({ ref: validRef, action: 'cancel', url: 'https://a.test' }).ok, false);
  assert.equal(validateActionRequest({ ref: '123', action: 'cancel' }).ok, false);
});

test('03D/03E: refreshAll batches 10 tasks into 1 summaries request on 1 host port', async () => {
  const storage = memoryStorage();
  const host = fakeHost((m, ch) => {
    if (m.cmd === 'summaries') {
      ch.reply({
        seq: m.seq,
        reply: 'summaries',
        summaries: m.items.map((it) => ({
          ref: it.ref,
          name: 'f.bin',
          state: 'running',
          received: 10,
          total: 100,
          speed: 5,
          eta: 18,
          actions: ['pause', 'cancel'],
          rev: 0,
        })),
        missing: [],
      });
    }
  });
  const store = createTaskStore({ storage, connectNative: host.connectNative });
  for (let i = 1; i <= 10; i += 1) {
    await store.recordCaptured({
      correlation: 'c' + i,
      id: i,
      task: { id: i, file_name: 'f' + i + '.bin', state: 'running', done: 0, total: 100 },
    });
  }
  assert.equal(POLL_INTERVAL_MS, 1000);
  await store.refreshAll();
  await store.refreshAll();
  const stats = host.stats();
  assert.equal(stats.connects, 1);
  assert.equal(stats.messages, 2);
  store.closePort();
  assert.equal(host.stats().disconnects, 1);
});

test('03E: old host without summaries falls back cleanly and keeps cached state on disconnect', async () => {
  const storage = memoryStorage();
  let mode = 'old';
  const host = fakeHost((m, ch) => {
    if (mode === 'offline') {
      ch.disconnect();
      return;
    }
    if (m.cmd === 'summaries') {
      ch.reply({ seq: m.seq, reply: 'error', error: { kind: 'invalid_input', message: 'unsupported summaries' } });
      return;
    }
    if (m.cmd === 'get') {
      ch.reply({
        seq: m.seq,
        reply: 'task',
        task: { id: m.id, file_name: 'legacy.bin', state: 'running', done: 40, total: 100, bytes_per_sec: 10, eta_secs: 6 },
      });
    }
  });
  const store = createTaskStore({ storage, connectNative: host.connectNative });
  await store.recordCaptured({
    correlation: 'old1',
    id: 5,
    task: { id: 5, file_name: 'legacy.bin', state: 'queued', done: 0, total: 100 },
  });
  const r1 = await store.refreshAll();
  assert.equal(r1.connected, true);
  assert.equal(r1.summariesSupported, false);
  assert.equal(r1.tasks[0].state, 'running');
  assert.equal(r1.tasks[0].received, 40);

  mode = 'offline';
  const r2 = await store.refreshAll();
  assert.equal(r2.connected, false);
  assert.equal(r2.tasks[0].state, 'running');
  assert.equal(r2.tasks[0].received, 40);
  store.closePort();
});

test('03C: sanitizeDisplayName strips ftp, blob, data and javascript schemes', () => {
  for (const raw of [
    'ftp://user:pass@example.test/secret.bin',
    'blob:https://example.test/uuid-123',
    'data:text/plain;base64,c2VjcmV0',
    'javascript:alert(1)',
  ]) {
    assert.equal(sanitizeDisplayName(raw), 'download', raw);
  }
});

test('03B: pruning keeps awaiting and unknown guards ahead of stale items', async () => {
  const storage = memoryStorage();
  const host = fakeHost(() => {});
  const store = createTaskStore({ storage, connectNative: host.connectNative });
  // Put an awaiting item FIRST, then push 42 newer paused/running items so
  // insertion-order slicing would drop the awaiting item.
  const awaiting = await store.recordCaptured({
    correlation: 'keep-me',
    id: 99,
    task: { id: 99, file_name: 'important.bin', state: 'awaiting_confirm', done: 0, total: 10 },
  });
  for (let i = 1; i <= 42; i += 1) {
    await store.recordCaptured({
      correlation: 'p' + i,
      id: i,
      task: { id: i, file_name: 'f' + i + '.bin', state: i <= 35 ? 'paused' : 'running', done: 1, total: 10 },
    });
  }
  const list = await store.list();
  assert.ok(list.some((t) => t.ref === awaiting.ref && t.state === 'awaiting'), 'older awaiting item must survive pruning');
  store.closePort();
});

test('03B: cancel_unknown stays unknown on refresh while task exists, and clears on done', async () => {
  const storage = memoryStorage();
  let replyMode = 'drop';
  const host = fakeHost((m, ch) => {
    if (m.cmd === 'task_action' && replyMode === 'drop') {
      ch.disconnect();
      return;
    }
    if (m.cmd === 'summaries') {
      const state = replyMode === 'done' ? 'done' : 'running';
      ch.reply({
        seq: m.seq,
        reply: 'summaries',
        summaries: [{ ref: m.items[0].ref, name: 'c.bin', state, received: 10, total: 10, speed: 0, eta: null, actions: state === 'done' ? [] : ['pause', 'cancel'], rev: 0 }],
        missing: [],
      });
    }
  });
  const store = createTaskStore({ storage, connectNative: host.connectNative });
  const rec = await store.recordCaptured({
    correlation: 'cu1',
    id: 77,
    task: { id: 77, file_name: 'c.bin', state: 'queued', done: 0, total: 10 },
  });
  const act = await store.runAction({ type: 'taskAction', ref: rec.ref, action: 'cancel' });
  assert.equal(act.outcome, 'unknown');

  replyMode = 'running';
  const r1 = await store.refreshAll();
  assert.equal(r1.tasks[0].state, 'unknown', 'lost cancel reply must stay unknown while task still exists');
  assert.deepEqual(r1.tasks[0].actions, [], 'no cancel button while cancel outcome is unknown');

  replyMode = 'done';
  const r2 = await store.refreshAll();
  assert.equal(r2.tasks[0].state, 'done', 'completed task must show done without deleting');
  store.closePort();
});

test('03A/03B: interrupted in_flight decision after SW restart becomes unknown on refresh', async () => {
  const storage = memoryStorage();
  const host = fakeHost((m, ch) => {
    if (m.cmd === 'summaries') {
      ch.reply({
        seq: m.seq,
        reply: 'summaries',
        summaries: [{ ref: m.items[0].ref, name: 'w.bin', state: 'awaiting', received: 0, total: 100, speed: 0, eta: null, actions: ['confirm', 'cancel'], rev: 0 }],
        missing: [],
      });
    }
  });
  const store1 = createTaskStore({ storage, connectNative: host.connectNative });
  const rec = await store1.recordCaptured({
    correlation: 'sw1',
    id: 88,
    task: { id: 88, file_name: 'w.bin', state: 'awaiting_confirm', done: 0, total: 100 },
  });
  // Simulate crash right after persisting confirm_in_flight.
  const raw = await storage.get('sluiceTasks');
  raw.sluiceTasks.items[0].actionDecision = 'confirm_in_flight';
  await storage.set(raw);

  // New worker instance.
  const store2 = createTaskStore({ storage, connectNative: host.connectNative });
  const r = await store2.refreshAll();
  assert.equal(r.tasks[0].state, 'unknown', 'crashed confirm_in_flight must reconcile to unknown');
  assert.deepEqual(r.tasks[0].actions, []);
  const dup = await store2.runAction({ type: 'taskAction', ref: rec.ref, action: 'confirm' });
  assert.equal(dup.outcome, 'duplicate');
  store2.closePort();
});

test('03B: concurrent confirm calls execute host task_action at most once', async () => {
  const storage = memoryStorage();
  let actionCalls = 0;
  const host = fakeHost((m, ch) => {
    if (m.cmd === 'task_action') {
      actionCalls += 1;
      setTimeout(() => {
        ch.reply({
          seq: m.seq,
          reply: 'summary',
          outcome: 'ok',
          summary: { ref: m.ref, name: 'd.bin', state: 'queued', received: 0, total: 100, speed: 0, eta: null, actions: ['pause', 'cancel'], rev: 0 },
        });
      }, 15);
    }
  });
  const store = createTaskStore({ storage, connectNative: host.connectNative });
  const rec = await store.recordCaptured({
    correlation: 'cc1',
    id: 91,
    task: { id: 91, file_name: 'd.bin', state: 'awaiting_confirm', done: 0, total: 100 },
  });
  const [a, b] = await Promise.all([
    store.runAction({ type: 'taskAction', ref: rec.ref, action: 'confirm' }),
    store.runAction({ type: 'taskAction', ref: rec.ref, action: 'confirm' }),
  ]);
  assert.equal(actionCalls, 1);
  assert.deepEqual([a.outcome, b.outcome].sort(), ['duplicate', 'ok']);
  store.closePort();
});

test('03D: popup tasks view preserves DOM row identity across 10-task updates and handles missing total/merging/unknown', () => {
  function makeEl(tag) {
    const el = {
      tag,
      className: '',
      textContent: '',
      title: '',
      hidden: false,
      disabled: false,
      dataset: {},
      attrs: {},
      style: {},
      children: [],
      parent: null,
      listeners: {},
      get firstChild() { return el.children[0] || null; },
      get nextSibling() {
        if (!el.parent) return null;
        const idx = el.parent.children.indexOf(el);
        return idx >= 0 ? (el.parent.children[idx + 1] || null) : null;
      },
      get isConnected() { return !!el.parent; },
      setAttribute(k, v) { el.attrs[k] = v; },
      addEventListener(ev, fn) { (el.listeners[ev] ||= []).push(fn); },
      appendChild(child) {
        if (child.parent) child.remove();
        child.parent = el;
        el.children.push(child);
        return child;
      },
      insertBefore(child, ref) {
        if (child.parent) child.remove();
        child.parent = el;
        const idx = ref ? el.children.indexOf(ref) : -1;
        if (idx < 0) el.children.push(child);
        else el.children.splice(idx, 0, child);
        return child;
      },
      remove() {
        if (!el.parent) return;
        const idx = el.parent.children.indexOf(el);
        if (idx >= 0) el.parent.children.splice(idx, 1);
        el.parent = null;
      },
    };
    return el;
  }
  const prevDoc = globalThis.document;
  globalThis.document = { createElement: makeEl };
  try {
    const container = makeEl('div');
    const emptyEl = makeEl('p');
    const bannerEl = makeEl('p');
    const desktopButton = makeEl('button');
    const view = createTasksView({
      container,
      emptyEl,
      bannerEl,
      desktopButton,
      msg: (k, fb) => fb || k,
      onAction: async () => {},
      onRefresh: async () => {},
      onOpenDesktop: () => {},
    });
    const tasks1 = Array.from({ length: 10 }, (_, i) => ({
      ref: 't_' + String(i + 1).padStart(32, '0'),
      name: 'file-' + i + '.bin',
      state: i === 0 ? 'running' : (i === 1 ? 'merging' : (i === 2 ? 'unknown' : 'queued')),
      received: 500,
      total: i === 0 ? null : 1000,
      speed: i === 0 ? 100 : 0,
      eta: i === 0 ? 5 : null,
      actions: i === 1 ? [] : (i === 2 ? [] : ['pause', 'cancel']),
      rev: 1,
    }));
    view.render({ tasks: tasks1, connected: true, actionsSupported: true });
    assert.equal(container.children.length, 10);
    const firstRow = container.children[0];
    const firstPauseBtn = firstRow.children[3].children[0];
    // Unknown total must hide progressbar and omit percentage/eta.
    assert.equal(firstRow.children[2].hidden, true);
    assert.equal(percentOf(tasks1[0]), null);
    assert.equal(formatMetaText(tasks1[0]).includes('%'), false);
    assert.equal(formatEta(3665), '1 h 1 min');
    // Merging row hides actions; unknown row exposes only check.
    assert.equal(container.children[1].children[3].hidden, true);
    assert.equal(container.children[2].children[3].children[0].dataset.action, 'check');

    // Second poll tick updates progress in place without replacing DOM nodes.
    const tasks2 = tasks1.map((t, i) => ({ ...t, received: i === 0 ? 700 : 800, rev: 2 }));
    view.render({ tasks: tasks2, connected: false, actionsSupported: true });
    assert.equal(container.children[0], firstRow);
    assert.equal(container.children[0].children[3].children[0], firstPauseBtn);
    assert.equal(bannerEl.hidden, false);
    assert.equal(bannerEl.textContent, 'taskConnInterrupted');
  } finally {
    globalThis.document = prevDoc;
  }
});

test('03C: deriveTaskRef binds to id+created_unix and recordCaptured rejects id reuse collision', async () => {
  const { deriveTaskRef } = await import('../sw/tasks.js');
  const storage = memoryStorage();
  const host = fakeHost(() => {});
  const store = createTaskStore({ storage, connectNative: host.connectNative });

  const t1 = { id: 42, file_name: 'a.bin', state: 'awaiting_confirm', done: 0, total: 100, created_unix: 1700000001 };
  const t2 = { id: 42, file_name: 'b.bin', state: 'awaiting_confirm', done: 0, total: 200, created_unix: 1700000999 };
  const r1 = await store.recordCaptured({ correlation: 'c1', id: 42, task: t1 });
  const r2 = await store.recordCaptured({ correlation: 'c2', id: 42, task: t2 });
  assert.equal(r1.ref, deriveTaskRef(42, 1700000001));
  assert.equal(r2.ref, deriveTaskRef(42, 1700000999));
  assert.notEqual(r1.ref, r2.ref);
  assert.equal(r1.ref.includes('42'), false);
  assert.equal(r1.ref.includes('a.bin'), false);
  const list = await store.list();
  assert.equal(list.length, 2, 'reused task id with different created_unix must not overwrite prior task ref');
  store.closePort();
});

test('03B: two popups & SW retry after timeout send at most one confirm to host', async () => {
  const storage = memoryStorage();
  let confirmCalls = 0;
  const host = fakeHost((m, ch) => {
    if (m.cmd === 'task_action' && m.action === 'confirm') {
      confirmCalls += 1;
      setTimeout(() => {
        ch.reply({
          seq: m.seq,
          reply: 'summary',
          outcome: 'ok',
          summary: { ref: m.ref, name: 'slow.bin', state: 'queued', received: 0, total: 100, speed: 0, eta: null, actions: ['pause', 'cancel'], rev: 1 },
        });
      }, 80);
    }
  });
  const store1 = createTaskStore({ storage, connectNative: host.connectNative, timeoutMs: 25 });
  const rec = await store1.recordCaptured({
    correlation: 'slow1',
    id: 55,
    task: { id: 55, file_name: 'slow.bin', state: 'awaiting_confirm', done: 0, total: 100, created_unix: 1700000055 },
  });

  const [a, b] = await Promise.all([
    store1.runAction({ type: 'taskAction', ref: rec.ref, action: 'confirm' }),
    store1.runAction({ type: 'taskAction', ref: rec.ref, action: 'confirm' }),
  ]);
  assert.equal(confirmCalls, 1);
  assert.deepEqual([a.outcome, b.outcome].sort(), ['duplicate', 'unknown']);

  const store2 = createTaskStore({ storage, connectNative: host.connectNative, timeoutMs: 25 });
  const retry = await store2.runAction({ type: 'taskAction', ref: rec.ref, action: 'confirm' });
  assert.equal(retry.ok, false);
  assert.equal(retry.outcome, 'duplicate');
  assert.equal(confirmCalls, 1);
  await new Promise((r) => setTimeout(r, 90));
  store1.closePort();
  store2.closePort();
});

test('03B: stale task_action reply marks task unknown and never retries', async () => {
  const storage = memoryStorage();
  let calls = 0;
  const host = fakeHost((m, ch) => {
    if (m.cmd === 'task_action') {
      calls += 1;
      ch.reply({ seq: m.seq, reply: 'task_action', ref: m.ref, outcome: 'stale' });
    }
  });
  const store = createTaskStore({ storage, connectNative: host.connectNative });
  const rec = await store.recordCaptured({
    correlation: 'st1',
    id: 66,
    task: { id: 66, file_name: 'stale.bin', state: 'awaiting_confirm', done: 0, total: 100, created_unix: 1700000066 },
  });
  const r1 = await store.runAction({ type: 'taskAction', ref: rec.ref, action: 'confirm' });
  assert.equal(r1.ok, false);
  assert.equal(r1.outcome, 'stale');
  const list = await store.list();
  assert.equal(list[0].state, 'unknown');
  assert.deepEqual(list[0].actions, []);
  const r2 = await store.runAction({ type: 'taskAction', ref: rec.ref, action: 'confirm' });
  assert.equal(r2.ok, false);
  assert.equal(calls, 1);
  store.closePort();
});

test('03E: new ext + old host shows unsupported, hides all action buttons, and stops retry loop', async () => {
  const storage = memoryStorage();
  let summariesCalls = 0;
  const host = fakeHost((m, ch) => {
    if (m.cmd === 'summaries') {
      summariesCalls += 1;
      ch.reply({ seq: m.seq, reply: 'error', error: { kind: 'invalid_input', message: '拒绝执行：不支持的命令 summaries' } });
      return;
    }
    if (m.cmd === 'get') {
      ch.reply({
        seq: m.seq,
        reply: 'task',
        task: { id: m.id, file_name: 'legacy.bin', state: 'running', done: 40, total: 100, bytes_per_sec: 10, eta_secs: 6 },
      });
    }
  });
  const store = createTaskStore({ storage, connectNative: host.connectNative });
  await store.recordCaptured({
    correlation: 'oh1',
    id: 7,
    task: { id: 7, file_name: 'legacy.bin', state: 'running', done: 0, total: 100 },
  });
  const r1 = await store.refreshAll();
  assert.equal(r1.summariesSupported, false);
  assert.equal(r1.actionsSupported, false);
  assert.equal(r1.hasPollable, false);
  const r2 = await store.refreshAll();
  assert.equal(summariesCalls, 1, 'must not retry unsupported summaries');
  assert.equal(r2.actionsSupported, false);
  assert.equal(r2.hasPollable, false);

  function makeEl(tag) {
    return {
      tagName: tag.toUpperCase(),
      className: '',
      textContent: '',
      title: '',
      hidden: false,
      disabled: false,
      dataset: {},
      attributes: {},
      children: [],
      parentNode: null,
      style: {},
      isConnected: true,
      get firstChild() { return this.children[0] || null; },
      get nextSibling() {
        if (!this.parentNode) return null;
        const idx = this.parentNode.children.indexOf(this);
        return idx >= 0 && idx + 1 < this.parentNode.children.length ? this.parentNode.children[idx + 1] : null;
      },
      setAttribute(k, v) { this.attributes[k] = String(v); },
      removeAttribute(k) { delete this.attributes[k]; },
      appendChild(child) { child.parentNode = this; this.children.push(child); return child; },
      insertBefore(child, before) {
        if (child.parentNode) {
          const oldIdx = child.parentNode.children.indexOf(child);
          if (oldIdx >= 0) child.parentNode.children.splice(oldIdx, 1);
        }
        child.parentNode = this;
        const idx = before ? this.children.indexOf(before) : -1;
        if (idx >= 0) this.children.splice(idx, 0, child);
        else this.children.push(child);
        return child;
      },
      remove() {
        if (this.parentNode) {
          const idx = this.parentNode.children.indexOf(this);
          if (idx >= 0) this.parentNode.children.splice(idx, 1);
          this.parentNode = null;
        }
      },
      addEventListener() {},
    };
  }
  const prevDoc = globalThis.document;
  globalThis.document = { createElement: makeEl };
  try {
    const container = makeEl('div');
    const emptyEl = makeEl('p');
    const bannerEl = makeEl('p');
    const desktopBtn = makeEl('button');
    const view = createTasksView({
      container, emptyEl, bannerEl, desktopButton: desktopBtn,
      msg: (k, f) => k || f,
      onAction: () => {}, onRefresh: () => {}, onOpenDesktop: () => {},
    });
    view.render({
      tasks: [
        { ref: 't_' + '1'.repeat(32), name: 'a.bin', state: 'running', received: 10, total: 100, speed: 5, eta: 10, actions: ['pause', 'cancel'], rev: 1 },
        { ref: 't_' + '2'.repeat(32), name: 'u.bin', state: 'unknown', received: 0, total: null, speed: null, eta: null, actions: [], rev: 1 },
      ],
      connected: true,
      actionsSupported: false,
    });
    assert.equal(bannerEl.hidden, false);
    assert.equal(bannerEl.textContent, 'taskOldHost');
    assert.equal(container.children[0].children[3].children.length, 0, 'no action buttons for running task on old host');
    assert.equal(container.children[1].children[3].children.length, 0, 'no check/action buttons for unknown task on old host');
  } finally {
    globalThis.document = prevDoc;
  }
  store.closePort();
});

test('03D: no setInterval in shipped extension JS', async () => {
  const fs = await import('node:fs');
  const path = await import('node:path');
  const { fileURLToPath } = await import('node:url');
  const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
  const stack = [root];
  while (stack.length > 0) {
    const dir = stack.pop();
    for (const ent of fs.readdirSync(dir, { withFileTypes: true })) {
      const full = path.join(dir, ent.name);
      const rel = path.relative(root, full).replace(/\\/g, '/');
      if (ent.isDirectory()) {
        if (rel !== 'test') stack.push(full);
      } else if (ent.name.endsWith('.js')) {
        const text = fs.readFileSync(full, 'utf8');
        assert.equal(/\bsetInterval\s*\(/.test(text), false, `setInterval forbidden in ${rel}`);
      }
    }
  }
});

test('03B: cancel is offered and allowed only for unstarted awaiting/queued tasks with zero progress', async () => {
  const refusedCases = [
    { state: 'awaiting_confirm', done: 10 },
    { state: 'queued', done: 10 },
    { state: 'probing', done: 0 },
    { state: 'running', done: 0 },
    { state: 'running', done: 250 },
    { state: 'paused', done: 0 },
    { state: 'paused', done: 250 },
    { state: 'failed', done: 0 },
    { state: 'failed', done: 250 },
    { state: 'merging', done: 250 },
  ];
  const storage = memoryStorage();
  let hostCalls = 0;
  const host = fakeHost((m, ch) => {
    hostCalls += 1;
    if (m.cmd === 'task_action' && m.action === 'cancel') {
      ch.reply({ seq: m.seq, reply: 'task_action', ref: m.ref, outcome: 'canceled' });
    }
  });
  const store = createTaskStore({ storage, connectNative: host.connectNative });

  for (let i = 0; i < refusedCases.length; i += 1) {
    const c = refusedCases[i];
    const summary = toTaskSummary(
      { id: i + 1, file_name: `r${i}.bin`, state: c.state, done: c.done, total: 1000, actions: ['pause', 'resume', 'cancel'] },
      't_' + String(i + 1).padStart(32, '0'),
      1,
    );
    assert.equal(summary.actions.includes('cancel'), false, `toTaskSummary must omit cancel for ${c.state} done=${c.done}`);
    const rec = await store.recordCaptured({
      correlation: `refuse-${i}`,
      id: 100 + i,
      task: { id: 100 + i, file_name: `r${i}.bin`, state: c.state, done: c.done, total: 1000, created_unix: 1700002000 + i },
    });
    const res = await store.runAction({ type: 'taskAction', ref: rec.ref, action: 'cancel' });
    assert.equal(res.ok, false, `${c.state} done=${c.done}`);
    assert.equal(res.outcome, 'not_allowed', `${c.state} done=${c.done}`);
  }
  assert.equal(hostCalls, 0, 'refused cancel must never reach native host');

  // Unstarted awaiting and queued (done=0) allow cancel.
  for (const [id, state] of [[201, 'awaiting_confirm'], [202, 'queued']]) {
    const rec = await store.recordCaptured({
      correlation: `allow-${id}`,
      id,
      task: { id, file_name: `u${id}.bin`, state, done: 0, total: 1000, created_unix: 1700003000 + id },
    });
    const res = await store.runAction({ type: 'taskAction', ref: rec.ref, action: 'cancel' });
    assert.equal(res.ok, true, `${state} done=0 must allow cancel`);
    assert.equal(res.outcome, 'canceled');
  }
  assert.equal(hostCalls, 2);
  store.closePort();
});

test('03D: popup tasks rows are keyboard-reachable buttons with aria-labels, open-desktop-to-remove, live region, 320px wrap and reduced motion', async () => {
  const fs = await import('node:fs');
  const path = await import('node:path');
  const { fileURLToPath } = await import('node:url');
  const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
  const html = fs.readFileSync(path.join(root, 'popup/popup.html'), 'utf8');
  const css = fs.readFileSync(path.join(root, 'popup/popup.css'), 'utf8');

  assert.match(html, /id="notice"[^>]*aria-live="polite"/);
  assert.match(html, /id="taskBanner"[^>]*aria-live="polite"/);
  assert.match(html, /id="taskList"[^>]*aria-live="polite"/);
  assert.match(css, /\.task-top\s+\.name\s*\{[^}]*(?:overflow-wrap\s*:\s*anywhere|word-break\s*:\s*break-word)/);
  assert.match(css, /\.task-row-btn:focus-visible\s*\{[^}]*outline:/);
  assert.match(css, /\.task-btn:focus-visible\s*\{[^}]*outline:/);
  assert.match(css, /@media\s*\(prefers-reduced-motion:\s*reduce\)/);

  function makeEl(tag) {
    const el = {
      tagName: tag.toUpperCase(),
      type: '',
      className: '',
      textContent: '',
      title: '',
      hidden: false,
      disabled: false,
      dataset: {},
      attributes: {},
      style: {},
      children: [],
      parentNode: null,
      listeners: {},
      get firstChild() { return el.children[0] || null; },
      get nextSibling() {
        if (!el.parentNode) return null;
        const idx = el.parentNode.children.indexOf(el);
        return idx >= 0 && idx + 1 < el.parentNode.children.length ? el.parentNode.children[idx + 1] : null;
      },
      get isConnected() { return !!el.parentNode; },
      setAttribute(k, v) { el.attributes[k] = String(v); },
      removeAttribute(k) { delete el.attributes[k]; },
      addEventListener(ev, fn) { (el.listeners[ev] ||= []).push(fn); },
      appendChild(child) { child.parentNode = el; el.children.push(child); return child; },
      insertBefore(child, before) {
        child.parentNode = el;
        const idx = before ? el.children.indexOf(before) : -1;
        if (idx >= 0) el.children.splice(idx, 0, child);
        else el.children.push(child);
        return child;
      },
      remove() {
        if (el.parentNode) {
          const idx = el.parentNode.children.indexOf(el);
          if (idx >= 0) el.parentNode.children.splice(idx, 1);
          el.parentNode = null;
        }
      },
    };
    return el;
  }
  let openedDesktop = 0;
  const prevDoc = globalThis.document;
  globalThis.document = { createElement: makeEl };
  try {
    const container = makeEl('div');
    const view = createTasksView({
      container,
      emptyEl: makeEl('p'),
      bannerEl: makeEl('p'),
      desktopButton: makeEl('button'),
      msg: (k, fb) => fb || k,
      onAction: async () => {},
      onRefresh: async () => {},
      onOpenDesktop: () => { openedDesktop += 1; },
    });
    view.render({
      tasks: [
        { ref: 't_' + '1'.repeat(32), name: 'very-long-report-2026.pdf', state: 'paused', received: 400, total: 1000, speed: 0, eta: null, actions: ['resume'], rev: 1 },
        { ref: 't_' + '2'.repeat(32), name: 'fresh-invite.zip', state: 'awaiting', received: 0, total: 500, speed: 0, eta: null, actions: ['confirm', 'cancel'], rev: 1 },
      ],
      connected: true,
      actionsSupported: true,
    });
    const pausedRow = container.children[0];
    const headerBtn = pausedRow.children[0];
    assert.equal(headerBtn.tagName, 'BUTTON', 'task row header must be a real button reachable by Tab/Enter/Space');
    assert.equal(headerBtn.type, 'button');
    assert.ok(headerBtn.attributes['aria-label']?.includes('very-long-report-2026.pdf'));
    const pausedBtns = pausedRow.children[3].children;
    assert.equal(pausedBtns.some((b) => b.dataset.action === 'cancel'), false, 'paused task must not show cancel button');
    const openBtn = pausedBtns.find((b) => b.dataset.action === 'open_desktop');
    assert.ok(openBtn, 'paused task must show open-desktop-to-remove button');
    assert.ok(openBtn.attributes['aria-label']?.includes('very-long-report-2026.pdf'));
    for (const btn of pausedBtns) {
      assert.ok(btn.attributes['aria-label']?.includes('very-long-report-2026.pdf'));
    }
    openBtn.listeners.click[0]();
    assert.equal(openedDesktop, 1);
  } finally {
    globalThis.document = prevDoc;
  }
});

test('03E: en and zh_CN task wording parity, plain language, and unknown outcome wording', async () => {
  const fs = await import('node:fs');
  const path = await import('node:path');
  const { fileURLToPath } = await import('node:url');
  const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
  const en = JSON.parse(fs.readFileSync(path.join(root, '_locales/en/messages.json'), 'utf8'));
  const zh = JSON.parse(fs.readFileSync(path.join(root, '_locales/zh_CN/messages.json'), 'utf8'));
  const enKeys = Object.keys(en).filter((k) => k.startsWith('task')).sort();
  const zhKeys = Object.keys(zh).filter((k) => k.startsWith('task')).sort();
  assert.deepEqual(enKeys, zhKeys);
  for (const k of enKeys) {
    assert.equal(/\b(?:ref|summary|native|opaque)\b/i.test(en[k].message), false, `jargon in en ${k}: ${en[k].message}`);
    assert.equal(/(?:引用|摘要|原生|不透明)/.test(zh[k].message), false, `jargon in zh_CN ${k}: ${zh[k].message}`);
  }
  assert.match(en.taskActionUnknown.message, /may or may not/i);
  assert.match(en.taskActionUnknown.message, /window|desktop/i);
  assert.match(zh.taskActionUnknown.message, /可能已|也可能未/);
  assert.match(zh.taskActionUnknown.message, /主窗口/);
  assert.equal(/partial|temp/i.test(en.taskActionCanceled.message), false, 'cancel only runs before data is downloaded');
  assert.equal(/分片|临时/.test(zh.taskActionCanceled.message), false, 'cancel only runs before data is downloaded');
});

function makeTaskEl(tag) {
  const el = {
    tagName: tag.toUpperCase(),
    type: '',
    className: '',
    textContent: '',
    title: '',
    hidden: false,
    disabled: false,
    dataset: {},
    attributes: {},
    style: {},
    children: [],
    parentNode: null,
    listeners: {},
    get firstChild() { return el.children[0] || null; },
    get nextSibling() {
      if (!el.parentNode) return null;
      const idx = el.parentNode.children.indexOf(el);
      return idx >= 0 && idx + 1 < el.parentNode.children.length ? el.parentNode.children[idx + 1] : null;
    },
    get isConnected() { return !!el.parentNode; },
    setAttribute(k, v) { el.attributes[k] = String(v); },
    removeAttribute(k) { delete el.attributes[k]; },
    addEventListener(ev, fn) { (el.listeners[ev] ||= []).push(fn); },
    appendChild(child) { child.parentNode = el; el.children.push(child); return child; },
    insertBefore(child, before) {
      child.parentNode = el;
      const idx = before ? el.children.indexOf(before) : -1;
      if (idx >= 0) el.children.splice(idx, 0, child);
      else el.children.push(child);
      return child;
    },
    remove() {
      if (el.parentNode) {
        const idx = el.parentNode.children.indexOf(el);
        if (idx >= 0) el.parentNode.children.splice(idx, 1);
        el.parentNode = null;
      }
    },
  };
  return el;
}

test('03B/03D: cancel only before data exists; tasks with data offer open-desktop-to-remove and header toggles details', () => {
  const prevDoc = globalThis.document;
  globalThis.document = { createElement: makeTaskEl };
  try {
    let opened = 0;
    const container = makeTaskEl('div');
    const view = createTasksView({
      container,
      emptyEl: makeTaskEl('p'),
      bannerEl: makeTaskEl('p'),
      desktopButton: makeTaskEl('button'),
      msg: (k, fb) => fb || k,
      onAction: async () => {},
      onRefresh: async () => {},
      onOpenDesktop: () => { opened += 1; },
    });
    const ref = (n) => 't_' + String(n).padStart(32, '0');
    view.render({
      tasks: [
        // Even if a host sends cancel, the popup must not offer it once data exists.
        { ref: ref(1), name: 'part.bin', state: 'queued', received: 5, total: 100, speed: 0, eta: null, actions: ['pause', 'cancel'], rev: 1 },
        { ref: ref(2), name: 'running.bin', state: 'running', received: 50, total: 100, speed: 5, eta: 10, actions: ['pause', 'cancel'], rev: 1 },
        { ref: ref(3), name: 'waiting.bin', state: 'awaiting', received: 0, total: 100, speed: 0, eta: null, actions: ['confirm', 'cancel'], rev: 1 },
        { ref: ref(4), name: 'queued.bin', state: 'queued', received: 0, total: 100, speed: 0, eta: null, actions: ['pause', 'cancel'], rev: 1 },
        { ref: ref(5), name: 'done.bin', state: 'done', received: 100, total: 100, speed: 0, eta: null, actions: [], rev: 1 },
        { ref: ref(6), name: 'failed.bin', state: 'failed', received: 0, total: 100, speed: 0, eta: null, actions: ['resume'], rev: 1 },
      ],
      connected: true,
      actionsSupported: true,
    });
    const actionsOf = (i) => container.children[i].children[3].children.map((b) => b.dataset.action);
    assert.deepEqual(actionsOf(0), ['pause', 'open_desktop'], 'queued with progress: pause + open desktop, never cancel');
    assert.deepEqual(actionsOf(1), ['pause', 'open_desktop']);
    assert.deepEqual(actionsOf(2), ['confirm', 'cancel'], 'awaiting without data may cancel');
    assert.deepEqual(actionsOf(3), ['pause', 'cancel'], 'queued without data may cancel');
    assert.deepEqual(actionsOf(4), [], 'done has no actions');
    assert.deepEqual(actionsOf(5), ['resume', 'open_desktop']);

    for (const row of container.children) {
      const name = row.children[0].children[0].textContent;
      for (const btn of [...row.children[3].children, row.children[0]]) {
        assert.ok(
          String(btn.attributes['aria-label'] || '').includes(name),
          `aria-label must include task name for ${name}: ${JSON.stringify(btn.attributes)}`,
        );
      }
    }

    // The row header button toggles details with Enter/Space (native button click).
    const header = container.children[1].children[0];
    assert.equal(header.attributes['aria-expanded'], 'true');
    header.listeners.click[0]();
    assert.equal(header.attributes['aria-expanded'], 'false');
    assert.equal(container.children[1].children[1].hidden, true);
    assert.equal(container.children[1].children[2].hidden, true);
    header.listeners.click[0]();
    assert.equal(header.attributes['aria-expanded'], 'true');

    const openBtn = container.children[1].children[3].children.find((b) => b.dataset.action === 'open_desktop');
    openBtn.listeners.click[0]();
    assert.equal(opened, 1);
  } finally {
    globalThis.document = prevDoc;
  }
});

test('03B: toTaskSummary and runAction agree that unstarted queued/awaiting keep cancel only with zero progress', async () => {
  const storage = memoryStorage();
  const host = fakeHost(() => {});
  const store = createTaskStore({ storage, connectNative: host.connectNative });
  for (const [id, state] of [[301, 'awaiting_confirm'], [302, 'queued']]) {
    const rec = await store.recordCaptured({
      correlation: `agree-${id}`,
      id,
      task: { id, file_name: `a${id}.bin`, state, done: 0, total: 100, created_unix: 1700004000 + id },
    });
    const found = (await store.list()).find((t) => t.ref === rec.ref);
    assert.ok(found.actions.includes('cancel'), `${state} with zero progress must offer cancel`);
  }
  const progressed = await store.recordCaptured({
    correlation: 'agree-progress',
    id: 303,
    task: { id: 303, file_name: 'p.bin', state: 'queued', done: 1, total: 100, created_unix: 1700004303 },
  });
  const listed = (await store.list()).find((t) => t.ref === progressed.ref);
  assert.equal(listed.actions.includes('cancel'), false);
  store.closePort();
});

test('03C: popup row and controls never contain url, path or headers; open-desktop hidden where cancel exists', () => {
  const prevDoc = globalThis.document;
  globalThis.document = { createElement: makeTaskEl };
  try {
    const container = makeTaskEl('div');
    const view = createTasksView({
      container,
      emptyEl: makeTaskEl('p'),
      bannerEl: makeTaskEl('p'),
      desktopButton: makeTaskEl('button'),
      msg: (k, fb) => fb || k,
      onAction: async () => {},
      onRefresh: async () => {},
      onOpenDesktop: () => {},
    });
    view.render({
      tasks: [
        { ref: 't_' + '1'.padStart(32, '0'), name: 'a.bin', state: 'awaiting', received: 0, total: 10, speed: 0, eta: null, actions: ['confirm', 'cancel'], rev: 1 },
        { ref: 't_' + '2'.padStart(32, '0'), name: 'b.bin', state: 'paused', received: 4, total: 10, speed: 0, eta: null, actions: ['resume'], rev: 1 },
        { ref: 't_' + '3'.padStart(32, '0'), name: 'c.bin', state: 'done', received: 10, total: 10, speed: 0, eta: null, actions: [], rev: 1 },
        { ref: 't_' + '4'.padStart(32, '0'), name: 'd.bin', state: 'unknown', received: 0, total: null, speed: null, eta: null, actions: [], rev: 1 },
      ],
      connected: true,
      actionsSupported: true,
    });
    const actions = (i) => container.children[i].children[3].children.map((b) => b.dataset.action);
    assert.deepEqual(actions(0), ['confirm', 'cancel'], 'empty awaiting offers cancel and no open-desktop');
    assert.deepEqual(actions(1), ['resume', 'open_desktop']);
    assert.deepEqual(actions(2), [], 'done offers nothing');
    assert.deepEqual(actions(3), ['check'], 'unknown offers only check');
    const json = JSON.stringify(container.children.map((r) => ({
      cls: r.className,
      label: r.children[0].attributes['aria-label'],
      text: r.children[0].children.map((c) => c.textContent),
      buttons: r.children[3].children.map((b) => [b.dataset.action, b.attributes['aria-label'], b.textContent]),
    })));
    for (const forbidden of ['http', 'C:\\\\', 'headers', 'Cookie', 'token=']) {
      assert.equal(json.includes(forbidden), false, `popup row leaked ${forbidden}: ${json}`);
    }
  } finally {
    globalThis.document = prevDoc;
  }
});

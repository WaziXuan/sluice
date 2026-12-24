// What a row says about its download, for every order of clicks, answers, redraws and
// page changes; and what the task list shows when answers overtake each other.
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';
import { createStatusGate } from '../popup/tasks.js';
import { createTaskStore } from '../sw/tasks.js';

const source = readFileSync(new URL('../content/media.js', import.meta.url), 'utf8');

function el(tag) {
  let text = '';
  return {
    tag, children: [], listeners: {}, attrs: {}, className: '',
    get textContent() { return text; },
    set textContent(v) { text = String(v ?? ''); this.children = []; },
    appendChild(child) { this.children.push(child); },
    setAttribute(name, value) { this.attrs[name] = value; },
    addEventListener(event, fn) { this.listeners[event] = fn; },
  };
}
function* all(node) { yield node; for (const child of node.children) yield* all(child); }

const EVENTS = ['click', 'click other', 'ok', 'fail', 'late ok', 'redraw', 'next page', 'quality'];

/** Plays one order of events on the real list; returns what is wrong with it, if anything. */
let pages = 0;
function play({ renderGroupedList }, order) {
  const list = el('div');
  let page = ++pages;
  const asked = []; // still without an answer, oldest first
  // What should be shown, written down independently: by page and row.
  const want = new Map();
  const draw = () => renderGroupedList(list, {
    docGen: String(page),
    current: ['a', 'b'].map((id) => ({ groupId: id, name: id, kind: 'video', choices: [{ id: 'hd', label: 'HD' }] })), others: [],
  }, { msg: (key) => key, onDownload: (group, choice, button, sound, finish) => asked.push({ key: page + group.groupId, finish }) });
  const row = (id) => [...all(list)].find((n) => n.attrs['data-group-id'] === id);
  const part = (id, name) => [...all(row(id))].find((n) => n.attrs['data-part'] === name);
  const click = (id) => {
    const before = asked.length;
    part(id, 'get').listeners.click();
    const expected = want.get(page + id) === 'busy' ? 0 : 1;
    if (asked.length - before !== expected) return `asked ${asked.length - before} times, not ${expected}`;
    want.set(page + id, 'busy');
    return '';
  };
  const answer = (one, ok) => {
    if (!one) return;
    asked.splice(asked.indexOf(one), 1);
    one.finish(ok);
    want.set(one.key, ok ? 'sent' : '');
  };
  draw();
  for (const event of order) {
    let wrong = '';
    if (event === 'click') wrong = click('a');
    else if (event === 'click other') wrong = click('b');
    else if (event === 'ok') { answer(asked[0], true); draw(); }
    else if (event === 'late ok') { answer(asked.at(-1), true); draw(); }
    else if (event === 'fail') { answer(asked[0], false); draw(); }
    else if (event === 'redraw') draw();
    else if (event === 'next page') { page = ++pages; draw(); } else {
      const select = part('a', 'quality');
      select.value = 'hd';
      select.listeners.change();
      if (want.get(page + 'a') === 'sent') want.set(page + 'a', '');
    }
    if (wrong) return wrong;
    for (const id of ['a', 'b']) {
      const state = want.get(page + id) || '';
      const button = part(id, 'get');
      const says = { busy: 'sending', sent: 'downloadAgain', '': 'download' }[state];
      const note = [...all(row(id))].some((n) => n.className === 'sent' && !n.hidden);
      if (button.textContent !== says || button.attrs['aria-disabled'] !== String(state === 'busy') || note !== (state === 'sent')) {
        return `${id} says ${button.textContent}, should say ${says}`;
      }
    }
  }
  return '';
}

function wrongOrders(text, length) {
  const env = { document: { createElement: el } };
  runInNewContext(text, env);
  const wrong = [];
  for (let n = 0; n < EVENTS.length ** length; n += 1) {
    const order = Array.from({ length }, (_, i) => EVENTS[Math.floor(n / EVENTS.length ** i) % EVENTS.length]);
    const said = play(env.sluiceMedia, order);
    if (said) wrong.push(`${order.join(', ')}: ${said}`);
  }
  return wrong;
}

test('a row tells the truth about its download after every order of five events', () => {
  assert.deepEqual(wrongOrders(source, 5).slice(0, 3), []);
});

test('the check above notices a list that forgets, asks twice or believes a late answer', () => {
  for (const [from, to] of [
    ["if (sends.get(key)?.state === 'busy') return null;", ''],
    ['if (sends.get(key)?.run !== run) return;', ''],
    ['      sends.clear();\n', ''],
    ["      if (ok) sends.set(key, { state: 'sent', run });\n      else sends.delete(key);\n", "      sends.set(key, { state: 'sent', run });\n"],
  ]) {
    const broken = source.replace(from, to);
    assert.notEqual(broken, source, from);
    assert.ok(wrongOrders(broken, 4).length > 0, from);
  }
});

test('the task list ends at the newest state in whatever order the answers arrive', () => {
  const orders = (items) => (items.length < 2 ? [items] : items.flatMap((x, i) => orders([...items.slice(0, i), ...items.slice(i + 1)]).map((rest) => [x, ...rest])));
  const shownAfter = (order, gate) => order.reduce((shown, status) => (gate(status) ? status.stamp : shown), 0);
  for (const order of orders([1, 2, 3, 4, 5, 6].map((stamp) => ({ stamp, tasks: [] })))) {
    assert.equal(shownAfter(order, createStatusGate()), 6);
  }
  assert.equal(shownAfter([{ stamp: 2 }, { stamp: 1 }], () => true), 1, 'without the gate the older one would win');
  const gate = createStatusGate();
  assert.equal(gate({ ok: false, tasks: [] }), false, 'a refusal is not an empty list');
  assert.equal(gate(null), false);
});

const REF_ID = 7;
/** One run on the real task store: the requests of a popup overlap, and so do the answers of Sluice. */
async function overlap(ops, slow, gap) {
  const ticks = async (n) => { for (let i = 0; i < n; i += 1) await null; };
  const data = {};
  const storage = {
    get: async (keys) => Object.fromEntries((typeof keys === 'string' ? [keys] : Array.isArray(keys) ? keys : Object.keys(data)).filter((k) => k in data).map((k) => [k, structuredClone(data[k])])),
    set: async (items) => { Object.assign(data, structuredClone(items)); },
    remove: async (keys) => { for (const k of [keys].flat()) delete data[k]; },
  };
  // Sluice itself: it answers with what holds when it is asked, now or a good while later.
  let state = 'awaiting';
  let asked = 0;
  const connectNative = () => {
    const heard = [];
    return {
      onMessage: { addListener: (fn) => heard.push(fn) },
      onDisconnect: { addListener() {} },
      disconnect() {},
      postMessage(m) {
        const summary = (ref) => ({ ref, name: 'f.bin', state, received: state === 'awaiting' ? 0 : 1, total: 9, actions: { awaiting: ['confirm'], running: ['pause'], paused: ['resume'] }[state] });
        if (m.cmd === 'task_action') state = { confirm: 'running', pause: 'paused', resume: 'running' }[m.action];
        const reply = m.cmd === 'task_action'
          ? { seq: m.seq, reply: 'summary', outcome: 'ok', summary: summary(m.ref) }
          : { seq: m.seq, reply: 'summaries', summaries: m.items.map((it) => summary(it.ref)), missing: [] };
        const late = slow & (1 << asked);
        asked += 1;
        ticks(late ? 120 : 1).then(() => heard.forEach((fn) => fn(reply)));
      },
    };
  };
  const store = createTaskStore({ storage, connectNative });
  const { ref } = await store.recordCaptured({ correlation: 'c', id: REF_ID, task: { id: REF_ID, file_name: 'f.bin', state: 'awaiting_confirm', done: 0, total: 9 } });
  // As background.js answers taskList, taskRefresh and taskAction.
  const ask = async (op) => {
    if (op === 'list') return store.status();
    if (op === 'refresh') return store.refreshAll();
    await store.runAction({ ref, action: op });
    return store.status();
  };
  const running = [];
  for (const op of ops) { running.push(ask(op)); await ticks(gap); }
  const answers = await Promise.all(running);
  const kept = (await store.list())[0].state;
  store.closePort();
  return { answers, kept, daemon: state };
}

async function wrongOverlaps(makeGate) {
  const OPS = ['list', 'refresh', 'confirm', 'pause'];
  const permutations = [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]];
  const wrong = { shown: [], kept: [] };
  for (let n = 0; n < 64; n += 1) {
    const ops = [OPS[n % 4], OPS[(n >> 2) % 4], OPS[n >> 4]];
    for (let slow = 0; slow < 8; slow += 1) for (const gap of [0, 1, 5, 20, 60, 200]) {
      const { answers, kept, daemon } = await overlap(ops, slow, gap);
      if (kept !== daemon) wrong.kept.push(`${ops} slow ${slow} gap ${gap}: kept ${kept}, Sluice has ${daemon}`);
      for (const order of permutations) {
        const gate = makeGate();
        let shown = '';
        for (const i of order) if (gate(answers[i])) shown = answers[i].tasks[0].state;
        if (shown !== kept) wrong.shown.push(`${ops} slow ${slow} gap ${gap} order ${order}: shows ${shown}, is ${kept}`);
      }
    }
  }
  return wrong;
}

test('requests and answers that overlap in every way end with the true state in the popup', async () => {
  const wrong = await wrongOverlaps(createStatusGate);
  assert.deepEqual([wrong.shown.length, wrong.shown.slice(0, 3)], [0, []]);
  assert.deepEqual([wrong.kept.length, wrong.kept.slice(0, 3)], [0, []]);
  assert.ok((await wrongOverlaps(() => () => true)).shown.length > 100, 'without the stamps this would show old states');
});

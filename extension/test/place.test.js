// Where the button on a web video goes: the real `placement`, for every way to put
// a few controls on a grid. proofs/page_button.py says the same for every size.
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';

const source = readFileSync(new URL('../content/media.js', import.meta.url), 'utf8');
function load(text) {
  const context = {};
  runInNewContext(text, context);
  return context.sluiceMedia.placement;
}
const box = (left, top, width, height) => ({ left, top, right: left + width, bottom: top + height });
const apart = (a, b) => a.right <= b.left || a.left >= b.right || a.bottom <= b.top || a.top >= b.bottom;

const BUTTONS = [{ width: 104, height: 28 }, { width: 28, height: 28 }];
const PLAYERS = [box(0, 0, 320, 180), box(40.5, 30.25, 240, 180), box(-60, -20, 300, 240), box(150, 60, 400, 400)];
const SPOTS = [box(4, 4, 90, 34), box(110, 8, 30, 30), box(200, 4, 110, 34), box(60, 60, 200, 40), box(0, 46, 60, 20), box(150, 20.5, 8, 90), box(-20, -20, 500, 300)];

/** Every case that breaks a rule. `complete` also searches pixel by pixel when no place was given. */
function faults(placement, complete = false) {
  const wrong = [];
  let places = 0;
  for (const player of PLAYERS) for (const button of BUTTONS) for (let set = 0; set < 1 << SPOTS.length; set += 1) {
    const controls = SPOTS.filter((_, i) => set & (1 << i)).map((s) => box(player.left + s.left, player.top + s.top, s.right - s.left, s.bottom - s.top));
    const at = placement(player, 400, 300, controls, button);
    const clear = (x, y) => controls.every((c) => apart(box(x - 6, y - 6, button.width + 12, button.height + 12), c));
    const seen = { left: Math.max(0, player.left), top: Math.max(0, player.top), right: Math.min(400, player.right), bottom: Math.min(300, player.bottom) };
    if (at) {
      places += 1;
      const own = box(at.x, at.y, button.width, button.height);
      if (!clear(at.x, at.y) || own.left < seen.left || own.right > seen.right || own.top < seen.top || own.bottom > seen.bottom - 72) wrong.push(set);
    } else if (complete && set % 5 === 0) {
      for (let x = Math.ceil(seen.left + 10); x <= seen.right - 10 - button.width; x += 1) {
        for (let y = Math.ceil(seen.top + 10); y <= seen.bottom - 72 - button.height; y += 1) if (clear(x, y)) { wrong.push([set, x, y]); x = 1e9; break; }
      }
    }
  }
  assert.ok(places > 100);
  return wrong;
}

test('the button never lies on a control, stays in the player and is only left out when there is no place', () => {
  assert.deepEqual(faults(load(source), true), []);
});

test('the check above notices a placement that does not look at the controls', () => {
  const blind = source.replace('!near.some(', '!!near && ![].some(');
  assert.notEqual(blind, source);
  assert.ok(faults(load(blind)).length > 100);
});

test('the button stays where it is while that is free, and goes top left by itself', () => {
  const placement = load(source);
  const player = box(0, 0, 480, 300);
  const start = placement(player, 1000, 700);
  assert.deepEqual([start.x, start.y], [10, 10]);
  const moved = placement(player, 1000, 700, [box(4, 4, 60, 30)]);
  assert.deepEqual([moved.x, moved.y], [480 - 10 - 104, 10]);
  const keep = { x: moved.x - 10, y: 0 };
  assert.equal(placement(player, 1000, 700, [], undefined, keep).x, moved.x);
  assert.equal(placement(player, 1000, 700, [box(400, 4, 60, 30)], undefined, keep).x, 10);
  assert.equal(placement(box(0, 0, 200, 100), 1000, 700), null, 'too low to leave the bar at the bottom free');
});

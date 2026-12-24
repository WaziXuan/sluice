"""Z3 for all integers: where the small windows go. Translated from crates/window/src/place.rs
(apart, fitted, free, corner, resized, settled) and win.rs (keep_corner). Pixels of one screen; all
windows on it have its scale, so margin and gap are any numbers.
Left out: that Windows really puts a window where it is told, and what the user moves by hand."""
from z3 import *
bad = 0
def prove(name, assume, claim, holds=True):
    global bad
    s = Solver(); s.set(timeout=120000); s.add(*assume); sane = s.check(); s.add(Not(claim)); r = s.check()
    ok = sane == sat and r == (unsat if holds else sat); bad += not ok
    word = "PROVED  " if holds else "FAILS AS IT SHOULD  "
    print((word if ok else "WRONG   ") + name + ("" if ok or r != sat else f"\n        example: {s.model()}"))

L, T, R, B, W, H, margin, gap = Ints("L T R B W H margin gap")
def least(a, b): return If(a < b, a, b)
def most(a, b): return If(a > b, a, b)
def clamp(x, lo, hi): return most(lo, least(x, hi))
screen = [L < R, T < B, W > 0, H > 0, margin >= 0, gap >= 0]
w, h = least(W, R - L), least(H, B - T)                       # fitted
ex, ey = least(margin, (R - L - w) / 2), least(margin, (B - T - h) / 2)
def apart(a, b, gap): return Or(a[2] + gap <= b[0], b[2] + gap <= a[0], a[3] + gap <= b[1], b[3] + gap <= a[1])
def spot(right, bottom): return (right - w, bottom - h, right, bottom)
def inside(a): return And(a[0] >= L, a[1] >= T, a[2] <= R, a[3] <= B)
def allowed(r, b): return And(r - w >= L, b - h >= T, r <= R - ex, b <= B - ey)
def window(n): return Ints(f"l{n} t{n} r{n} b{n}")
def real(t): return And(t[0] < t[2], t[1] < t[3])

# Any number of windows. Take the free place furthest right and there furthest down: a pixel further
# it is not free, because of the edge or of ONE window `t`; so it ends exactly at that one.
r, b = Ints("r b"); t = window(0)
free_here = [*screen, real(t), allowed(r, b), apart(spot(r, b), t, gap)]
prove("any number: what stops it from going down is the window it ends at",
      free_here + [allowed(r, b + 1), Not(apart(spot(r, b + 1), t, gap))], b == t[1] - gap)
prove("any number: what stops it from going right is the window it ends at",
      free_here + [allowed(r + 1, b), Not(apart(spot(r + 1, b), t, gap))], r == t[0] - gap)
prove("any number: with nothing in the way it ends at the margin",
      [*screen, allowed(r, b), Not(allowed(r, b + 1)), Not(allowed(r + 1, b))], And(r == R - ex, b == B - ey))

# The same as a whole, as `free` does it, for up to 3 windows that may even lie over each other.
def tries(ts, gap_x): return [(x, y) for x in [R - ex] + [t[0] - gap_x for t in ts] for y in [B - ey] + [t[1] - gap for t in ts]]
def good(r, b, ts): return And(allowed(r, b), *[apart(spot(r, b), t, gap) for t in ts])
for n in range(4):
    ts = [window(i) for i in range(n)]
    prove(f"{n} windows: when there is room anywhere, a place is found",
          screen + [real(t) for t in ts] + [good(r, b, ts)], Or(*[good(x, y, ts) for x, y in tries(ts, gap)]))
ts = [window(0)]
prove("without the gap in the places tried, room is missed", screen + [gap > 0, real(ts[0]), good(r, b, ts)],
      Or(*[good(x, y, ts) for x, y in tries(ts, 0)]), holds=False)

# Whatever is chosen is on the screen in full, so the buttons at its lower edge are too.
prove("a place that is found is on the screen", screen + [allowed(r, b)], inside(spot(r, b)))
n = Int("n"); left, top = most(R - ex - w - n * 2 * most(gap, 1), L), most(B - ey - h - n * 2 * most(gap, 1), T)
prove("one of the steps on a full screen is on the screen", screen + [n >= 0], inside((left, top, left + w, top + h)))
k = Int("k"); step = 2 * most(gap, 1)
prove("full screen: two different steps leave a title in sight", screen + [n >= 0, k > n, B - ey - h - k * step >= T],
      B - ey - h - k * step + step <= B - ey - h - n * step)

# After a new size (`resized`, `settled`): on the screen, and the lower right corner stays if it can.
bl, bt, br, bb = Ints("bl bt br bb")
x, y = clamp(br - w, L, R - w), clamp(bb - h, T, B - h)
now = (x, y, x + w, y + h)
prove("a new size: still on the screen, wherever it was", screen, inside(now))
prove("a new size: the buttons stay where they are", screen + [br <= R, bb <= B, br - w >= L, bb - h >= T], And(now[2] == br, now[3] == bb))
prove("a new size: nothing is cut off as long as the screen is large enough", screen + [W <= R - L, H <= B - T],
      And(now[2] - now[0] == W, now[3] - now[1] == H))
prove("without the clamp a window that grows leaves the screen at the top", screen + [inside((bl, bt, br, bb))],
      inside((br - w, bb - h, br, bb)), holds=False)
raise SystemExit(bad != 0)

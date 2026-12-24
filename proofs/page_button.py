"""Z3 over every size: the download button on a web video, and its panel.
Translated from extension/content/media.js, `placement` and `menuPlace`; all in CSS pixels.
The box of a control is any box at all, so this holds for each of any number of them.
Which boxes are controls is found by content.js on the page: test/browser/run.mjs shows that part in Chrome."""
import re, sys
from pathlib import Path
from z3 import *
ext = Path(__file__).parents[1] / "extension/content"
src = (ext / "media.js").read_text(encoding="utf-8")
page = (ext / "content.js").read_text(encoding="utf-8")
bad = 0
def const(name):
    return RealVal(re.search(rf"const {name} = (\d+);", src)[1])
def prove(name, assume, claim):
    global bad
    s = Solver(); s.add(*assume); sane = s.check(); s.add(Not(claim)); r = s.check()
    ok = sane == sat and r == unsat; bad += not ok
    print(("PROVED  " if ok else "FAILED  ") + name + ("" if ok else f"\n        example: {s.model()}"))

EDGE, GAP, BAR = map(const, ("EDGE", "GAP", "BOTTOM_BAR"))
# The code this was translated from; if it changes, so must the model.
for line in ("const minX = Math.ceil(left + EDGE);", "const minY = Math.ceil(top + EDGE);",
             "const maxX = Math.floor(right - EDGE - button.width);", "const maxY = Math.floor(bottom - BOTTOM_BAR - button.height);",
             "x >= minX && x <= maxX && y >= minY && y <= maxY", "x < c.right + GAP && x + button.width > c.left - GAP",
             "y < c.bottom + GAP && y + button.height > c.top - GAP", "Math.max(8, Math.min(x, width - 328))",
             "const below = height - y - 46;", "below < 200 && y - 14 > below", "Math.min(380, above ? y - 14 : below)", "return menu.height < 120 ? null"):
    assert line in src, line
assert "width: min(320px, calc(100vw - 16px))" in page and "'calc(100% + 6px)'" in page and "height: 28px;" in page

R = Reals
l, t, r, b, W, H, x, y, w = R("left top right bottom window_w window_h x y button_w")
cl, ct, cr, cb = R("control_left control_top control_right control_bottom")
h = RealVal(28)
low = lambda a, c: If(a < c, a, c)
high = lambda a, c: If(a > c, a, c)
L, T, Rt, B = high(RealVal(0), l), high(RealVal(0), t), low(W, r), low(H, b)
world = [W >= 0, H >= 0, w >= 28, cl < cr, ct < cb]
# Rounding only ever goes inwards, so real numbers cover the whole ones.
inside = [x >= L + EDGE, x <= Rt - EDGE - w, y >= T + EDGE, y <= B - BAR - h, Rt - L >= 132]
if "--no-bar" in sys.argv: inside[3] = y <= B - h      # as if the bar at the bottom were forgotten
near = And(cr > L, cl < Rt, cb > T, ct < B)
hit = And(x < cr + GAP, x + w > cl - GAP, y < cb + GAP, y + h > ct - GAP)
free = [] if "--blind" in sys.argv else [Not(And(near, hit))]  # as before: controls were not looked at
prove("the button never touches a control", world + inside + free, Or(x >= cr, x + w <= cl, y >= cb, y + h <= ct))
prove("the button stays inside the player", world + inside, And(x >= l, x + w <= r, y >= t, y + h <= b))
prove("the button stays inside the window", world + inside, And(x >= 0, x + w <= W, y >= 0, y + h <= H))
prove("the bar at the bottom of the player stays free", world + inside, y + h <= B - 72)
menu_w = low(RealVal(320), W - 16)
menu_x = high(RealVal(8), low(x, W - 328))
below = H - y - 46
above = And(below < 200, y - 14 > below)
tall = low(RealVal(380), If(above, y - 14, below))
top = If(above, y - 6 - tall, y + h + 6)
shown = world + inside + [tall >= 120]          # else there is no button
prove("the panel stays inside the window", shown, And(menu_x >= 0, menu_x + menu_w <= W, top >= 0, top + tall <= H))
prove("the panel never lies on the button", shown, Or(top >= y + h, top + tall <= y))
raise SystemExit(bad != 0)

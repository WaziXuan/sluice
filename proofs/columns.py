"""Z3 over every width: the columns of the list and the lines of the details panel.
Translated from crates/window/src/views.rs, `Columns::new`, `row`, `DETAILS_H` and `details_body`; all in points.
How wide a text is depends on the font: the test `no_text_lies_on_another_at_any_size_and_scale` measures that."""
import re, sys
from pathlib import Path
from z3 import *
src = (Path(__file__).parents[1] / "crates/window/src/views.rs").read_text(encoding="utf-8")
main = (Path(__file__).parents[1] / "crates/window/src/main.rs").read_text(encoding="utf-8")
bad = 0
def const(name):
    return RealVal(re.search(rf"const {name}: f32 = ([\d.]+);", src)[1])
def prove(name, assume, claim):
    global bad
    s = Solver(); s.add(*assume); sane = s.check(); s.add(Not(claim)); r = s.check()
    ok = sane == sat and r == unsat; bad += not ok
    print(("PROVED  " if ok else "FAILED  ") + name + ("" if ok else f"\n        example: {s.model()}"))

pad, gap, text_at, percent = map(const, ("PAD", "GAP", "TEXT_AT", "PERCENT_W"))
low, high = map(RealVal, re.search(r"progress\.clamp\(([\d.]+), ([\d.]+)\)", src).groups())
size_w, buttons = RealVal(72), RealVal(2 * 32 + 4)
assert "72.0, BUTTONS_W]" in src and "ICON_BUTTON.x + 4.0" in src
# `--squeeze` leaves less room than the program does, to show that the claims can fail.
if "--squeeze" in sys.argv: low, high = low - 40, high + 400

window, k = Real("window"), Int("k")
least = RealVal(re.search(r"Mode::Main => \[([\d.]+), 640", main)[1])
side = If(window < 960, 192, 208)
w = window - side - 56
# k is the whole number below w * 0.06
raw = 4 * ToReal(k)
fit = [window >= least, window <= 8000, ToReal(k) <= w * RealVal("0.06"), w * RealVal("0.06") < ToReal(k) + 1]
progress = If(raw < low, low, If(raw > high, high, raw))
b1 = w - pad + 4; b0 = b1 - buttons
s1 = b0 - gap; s0 = s1 - size_w
p1 = s0 - gap; p0 = p1 - progress
n1 = p0 - gap; n0 = pad
prove("the columns follow each other with a gap", fit, And(n1 < p0, p0 < p1, p1 < s0, s0 < s1, s1 < b0, b0 < b1, b1 < w))
prove("a name always has 140 points or more", fit, n1 - n0 - text_at >= 140)
prove("the bar always has 100 points or more", fit, progress - percent >= 100)
prove("speed (64) and time left (72) fit under the bar", fit, progress >= 64 + 8 + 72)
prove("a reason has more room than a name", fit, s1 - (n0 + text_at + 20) >= 260)
# Neighbouring widths: the list does not jump while the window is dragged.
window2, k2 = Real("window2"), Int("k2")
def name_at(win, kk):
    ww = win - If(win < 960, 192, 208) - 56; r = 4 * ToReal(kk)
    return ww - pad + 4 - buttons - gap - size_w - gap - If(r < low, low, If(r > high, high, r)) - gap
near = fit + [window2 > window, window2 <= window + 1, Or(window2 < 960, window >= 960),
              ToReal(k2) <= (window2 - If(window2 < 960, 192, 208) - 56) * RealVal("0.06"),
              (window2 - If(window2 < 960, 192, 208) - 56) * RealVal("0.06") < ToReal(k2) + 1]
prove("one point more window moves a column by 4 at most", near, And(name_at(window2, k2) - name_at(window, k) <= 4, name_at(window2, k2) - name_at(window, k) >= -4))
# The panel: 12 above, head 32, facts 4 + 16, bar 8 + 8, then 8 and three lines.
closed, full = map(RealVal, re.search(r"DETAILS_H: \(f32, f32\) = \(([\d.]+), ([\d.]+)\)", src).groups())
prove("everything in the details fits", [], And(12 + 32 + 12 <= closed, 12 + 32 + 4 + 16 + 8 + 8 + 8 + 3 * const("FACT_H") + 8 <= full))
raise SystemExit(bad != 0)

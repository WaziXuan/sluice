"""Z3 over every order of events in the task list: what is chosen is always there, no removal
gets lost or goes through early, and interrupted movements end at their target.
Translated from crates/window model.rs (Selection), app.rs (remove, undo, note, Incoming) and
motion.rs. Each event starts from ANY state that keeps the rules, so the order and the number
of events do not matter. Sizes are small: N tasks and K removals on offer.
Left out: the text and the time of the notes, egui itself, commands lost with the connection."""
from itertools import count
from z3 import *

N, K, NONE = 5, 3, 7
bad, fresh = 0, count()

def show(name, assume, claim, breaks=False):
    """Proves the claim; with `breaks` the rule was broken on purpose and Z3 has to notice."""
    global bad
    s = Solver(); s.add(*assume); sane = s.check(); s.add(Not(claim)); r = s.check()
    ok = sane == sat and r == (sat if breaks else unsat); bad += not ok
    print(f"{'ok  ' if ok else 'BAD '} {str(r):5} {name}{' (broken on purpose)' if breaks else ''}")

Set = BitVecSort(N)
def new(sort): return FreshConst(sort, f"x{next(fresh)}")
def one(i): return BitVecVal(1, N) << ZeroExt(N - 3, i) if N > 3 else None
def has(s, i): return And(i != NONE, ULT(i, N), s & one(i) != 0)
def ok_id(i, s): return Or(i == NONE, has(s, i))
def first(s):
    r = BitVecVal(NONE, 3)
    for i in reversed(range(N)): r = If(Extract(i, i, s) == 1, BitVecVal(i, 3), r)
    return r
def neighbour(at, stays):
    """The row itself or the next one that stays, else the one before."""
    r = BitVecVal(NONE, 3)
    for p in range(N):
        order = list(range(p, N)) + list(range(p - 1, -1, -1))
        near = BitVecVal(NONE, 3)
        for i in reversed(order): near = If(Extract(i, i, stays) == 1, BitVecVal(i, 3), near)
        r = If(at == p, near, r)
    return r

class State:
    def __init__(s):
        s.E, s.H, s.F, s.S, s.pend = (new(Set) for _ in range(5))   # exists, hidden, filter, selected, being removed
        s.anchor, s.focus, s.place = (new(BitVecSort(3)) for _ in range(3))
        s.pull = new(BoolSort()); s.bS = new(Set); s.bA, s.bF = new(BitVecSort(3)), new(BitVecSort(3))
        s.offers = [new(Set) for _ in range(K)]                    # 0 = no offer; the last is the newest
    def copy(s):
        t = object.__new__(State); t.__dict__.update(s.__dict__); t.offers = list(s.offers); return t
    @property
    def V(s): return s.E & ~s.H & s.F
    def offered(s):
        r = BitVecVal(0, N)
        for o in s.offers: r = r | o
        return r

def rules(s):
    apart = [s.offers[i] & s.offers[j] == 0 for i in range(K) for j in range(i)]
    return And(s.S & ~s.V == 0, ok_id(s.anchor, s.V), ok_id(s.focus, s.V), ok_id(s.place, s.V),
               s.H & s.E == (s.offered() | s.pend) & s.E, s.offered() & s.pend == 0, *apart)

def retain(s, V):
    S = s.S & V
    anchor = If(ok_id(s.anchor, V), s.anchor, first(S))
    focus = If(ok_id(s.focus, V), s.focus, anchor)
    return S, anchor, focus
def follow(s, t):
    """Selection::follow; t has the new list."""
    shown = If(has(s.S, s.focus), s.focus, If(has(s.S, s.anchor), s.anchor, first(s.S)))
    at = If(shown == NONE, s.place, shown)
    t.S, t.anchor, t.focus = retain(s, t.V)
    t.place = If(And(t.focus == NONE, t.S == 0), neighbour(at, t.V), BitVecVal(NONE, 3))
    return t

def refresh(s):          # the service sends any other list, or the search changes
    t = s.copy(); t.E, t.F = new(Set), new(Set)
    t.H = s.H & (s.offered() | s.pend)
    # The service never uses a number again, so what is gone does not come back.
    return follow(s, t), [t.E & (s.offered() | s.pend) & ~s.E == 0]
def click(s):            # plain, Ctrl, Shift
    t, i, S = s.copy(), new(BitVecSort(3)), new(Set)
    t.S, t.focus, t.anchor, t.place = S, i, If(new(BoolSort()), s.anchor, i), BitVecVal(NONE, 3)
    return t, [has(s.V, i), S & ~s.V == 0]
def drag(s, filtered=True):   # the box starts or goes on: any run of rows, any keys
    t, touched, mode = s.copy(), new(Set), new(BitVecSort(2))
    go = s.pull
    bS, bA, bF = If(go, s.bS, s.S), If(go, s.bA, s.anchor), If(go, s.bF, s.focus)
    kept = bS & s.V
    t.S = If(mode == 0, touched, If(mode == 1, touched ^ kept, touched | kept))
    old = lambda i: If(ok_id(i, s.V), i, BitVecVal(NONE, 3)) if filtered else i
    a, b = new(BitVecSort(3)), new(BitVecSort(3))
    t.anchor = If(touched == 0, old(bA), a); t.focus = If(touched == 0, old(bF), b)
    t.place = BitVecVal(NONE, 3); t.pull = BoolVal(True); t.bS, t.bA, t.bF = bS, bA, bF
    return t, [touched & ~s.V == 0, Implies(touched != 0, And(has(touched, a), has(touched, b)))]
def esc(s, checked=True):     # during a box
    t = s.copy(); t.S, t.anchor, t.focus, t.pull = s.bS, s.bA, s.bF, BoolVal(False)
    t.place = BitVecVal(NONE, 3)
    if checked: t = follow(t.copy(), t)
    return t, [s.pull]
def clear(s):
    t = s.copy(); t.S = BitVecVal(0, N); t.anchor = t.focus = t.place = BitVecVal(NONE, 3)
    t.pull = BoolVal(False); return t, []
def remove(s):
    t, ids = s.copy(), new(Set)
    t.H = s.H | ids; t.offers = s.offers[1:] + [ids]; t.pull = BoolVal(False)
    gone = s.S & ~ids == 0
    shown = If(has(s.S, s.focus), s.focus, If(has(s.S, s.anchor), s.anchor, first(s.S)))
    # A list drawn before may be older than the tasks: only a row that is there is chosen.
    nxt = neighbour(shown, s.V & ~ids)
    follow(s, t); pick = And(gone, nxt != NONE, has(t.V, nxt))
    t.S = If(pick, one(nxt), t.S)
    t.anchor, t.focus = If(pick, nxt, t.anchor), If(pick, nxt, t.focus)
    t.place = If(pick, BitVecVal(NONE, 3), t.place)
    return t, [ids != 0, ids & ~s.V == 0, s.offers[0] == 0]    # room in the model, not a limit in the code
def undo(s):             # any offer: the button, or the newest with Ctrl+Z
    t, j = s.copy(), new(IntSort())
    back = BitVecVal(0, N)
    for i in range(K): back = If(j == i, s.offers[i], back)
    t.offers = [If(j == i, BitVecVal(0, N), o) for i, o in enumerate(s.offers)]
    t.H = s.H & ~back; t.pull = BoolVal(False); follow(s, t); found = back & t.V
    t.S = If(found != 0, found, t.S)
    lo = first(found); t.anchor, t.focus = If(found != 0, lo, t.anchor), If(found != 0, lo, t.focus)
    t.place = If(found != 0, BitVecVal(NONE, 3), t.place)
    t.back = back
    return t, [j >= 0, j < K, back != 0]
def expire(s):           # ten seconds are over, or the note was closed
    t, j = s.copy(), new(IntSort()); gone = BitVecVal(0, N)
    for i in range(K): gone = If(j == i, s.offers[i], gone)
    t.offers = [If(j == i, BitVecVal(0, N), o) for i, o in enumerate(s.offers)]
    t.pend = s.pend | gone; t.H = s.H | gone
    return follow(s, t), [j >= 0, j < K]
def removed(s):          # the service says that one is gone
    t, i = s.copy(), new(BitVecSort(3)); t.E = s.E & ~one(i); t.H = s.H & ~one(i); t.pend = s.pend & ~one(i)
    return follow(s, t), [ULT(i, N)]
def refused(s):          # it could not remove one
    t, i = s.copy(), new(BitVecSort(3)); t.H = s.H & ~one(i); t.pend = s.pend & ~one(i)
    return follow(s, t), [has(s.pend, i)]
def note(s, evict=False):
    t = s.copy()
    if evict:
        t.offers = [BitVecVal(0, N)] + s.offers[1:]; t.pend = s.pend | s.offers[0]
    return t, []

for event in [refresh, click, drag, esc, clear, remove, undo, expire, removed, refused, note]:
    s = State(); t, when = event(s)
    show(f"{event.__name__}: selection, focus and removals stay whole", [rules(s), *when], rules(t))

s = State(); t, when = undo(s)
show("undo: all its tasks that still exist are off the hidden list", [rules(s), *when], t.back & t.E & t.H == 0)
def unasked(s, t): return And(*[a == b for a, b in zip(s.offers, t.offers)], t.pend == s.pend)
for event in [refresh, click, drag, esc, clear, note]:
    s = State(); t, when = event(s)
    show(f"{event.__name__}: takes no undo away", [rules(s), *when], unasked(s, t))

s = State(); t, when = esc(s, checked=False)
show("esc without looking what is still there", [rules(s), *when], rules(t), breaks=True)
s = State(); t, when = drag(s, filtered=False)
show("an empty box that keeps an old anchor", [rules(s), *when], rules(t), breaks=True)
s = State(); t, when = note(s, evict=True)
show("a note that pushes out the oldest undo", [rules(s), *when], unasked(s, t), breaks=True)

# ------------------------------------------------------------------ movements (real numbers)
a, b, c, k, q = Reals("a b c k q")
def at(x, y, k): return x + (y - x) * (1 - (1 - k) * (1 - k) * (1 - k))
unit = [k >= 0, k <= 1, q >= 0, q <= 1]
show("glide: ends at its target", [], at(a, b, RealVal(1)) == b)
show("glide: turned round at any point it does not jump", unit, at(at(a, b, k), c, RealVal(0)) == at(a, b, k))
show("glide: turned round at any point it ends at the new target", unit, at(at(a, b, k), c, RealVal(1)) == c)
show("glide: never leaves the way between start and target", unit + [a <= b], And(at(a, b, k) >= a, at(a, b, k) <= b))

# The spring of a pushed item, one step of h <= 2 ms, d = distance to where it goes. The
# energy shrinks in every step whatever d and v are, so after the last press or release it
# falls below the limit at which step() puts it exactly in place.
d, v, h = Reals("d v h")
def spring(name, stiff, damp, breaks=False):
    v2 = v - (d * stiff + v * damp) * h
    d2 = d + v2 * h
    cross = RealVal(abs(damp)) / 2
    def energy(d, v): return stiff * d * d + v * v + cross * d * v
    show(f"spring, {name}: loses energy in every step", [h > 0, h <= RealVal("0.002"), Or(d != 0, v != 0)],
         And(energy(d, v) > 0, energy(d2, v2) <= energy(d, v) * (1 - h)), breaks)
spring("going down", 1600, 75)
spring("coming up", 700, 26)
spring("with damping the wrong way round", 700, -26, breaks=True)
raise SystemExit(bad != 0)

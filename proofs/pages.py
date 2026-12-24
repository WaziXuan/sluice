"""Z3 over the new-download, batch and replace-link dialogs and the settings page.
Translated from crates/window: dialogs.rs (`NewPanel::link_changed`, `new_dialog`), batch/dialog.rs
(`review`, `chosen`), app.rs (`tick_new`, `on_probe`, `on_resolved`, `submit_new`, `on_settings`,
`settings_refused`, `save_settings`, `rebase`, `Incoming::Disconnected`).
1. Dialogs: each event starts from ANY state that keeps the rules, so the order and the number of
   events do not matter. A link, a name, a quality and files are numbers.
2. Settings: every order of STEPS events, two fields, two saves and three messages under way.
Left out: how a link is recognised, egui itself, what the service does with a link, one field that
is changed here and elsewhere at the same time. News reach the window in the order they were sent."""
import sys, time
from z3 import *

bad = 0
def show(name, assume, claim, breaks=False, trace=()):
    """Proves the claim; with `breaks` a rule was broken on purpose and Z3 has to notice."""
    global bad
    t = time.time()
    s = Solver(); s.add(*assume); sane = s.check(); s.add(Not(claim)); r = s.check()
    ok = sane == sat and r == (sat if breaks else unsat); bad += not ok
    print(f"{'ok  ' if ok else 'BAD '} {str(r):5} {name}{' (broken on purpose)' if breaks else ''} {time.time() - t:.1f}s", flush=True)
    if not ok and r == sat and trace:
        words = ["set", "save", "service", "read", "elsewhere", "lost", "back"]
        m = s.model()
        print("       ", [(words[m.eval(op).as_long()], str(m.eval(v)), str(m.eval(yes))) for op, v, yes in trace])

# ---------------------------------------------------------------- 1. a new download
class Dialog:
    """`q`: the request whose answer is waited for (0: none); `ask[n]`: the link request n is
    about; `info`: what is shown was found out about the link `about`."""
    def __init__(s, tag):
        s.open, s.info = Bools(f"open{tag} info{tag}")
        s.link, s.about, s.q, s.next, s.added = Ints(f"link{tag} about{tag} q{tag} next{tag} added{tag}")
        s.ask = Array(f"ask{tag}", IntSort(), IntSort())
    def rules(s):
        return And(s.next >= 1, s.q >= 0, s.q < s.next, s.added >= 0,
                   Implies(And(s.open, s.info), s.about == s.link),
                   Implies(And(s.open, s.q != 0), s.ask[s.q] == s.link),
                   Implies(s.open, s.added == 0), s.added <= 1)
    def same(s, o, *but):
        return And(*[getattr(s, k) == getattr(o, k) for k in ("open", "info", "link", "about", "q", "next", "added", "ask") if k not in but])

a, b = Dialog(""), Dialog("2")
new_link, n = Ints("new_link n")
def typed(clears=True):
    return And(a.open, b.link == new_link, b.same(a, "link", "info", "q"),
               If(And(clears, new_link != a.link), And(Not(b.info), b.q == 0), And(b.info == a.info, b.q == a.q)))
events = lambda clears=True, by_seq=True: {
    "typing": typed(clears),
    "asking": And(a.open, b.q == a.next, b.next == a.next + 1, b.ask == Store(a.ask, a.next, a.link), Not(b.info), b.same(a, "q", "next", "ask", "info")),
    "an answer, late or not": And(n >= 1, n < a.next, If(And(a.open, n == a.q if by_seq else a.q != 0),
                              And(b.info, b.about == a.ask[n], b.q == 0, b.same(a, "info", "about", "q")), b.same(a))),
    "a lost connection": And(b.q == 0, b.same(a, "q")),
    "cancel": And(Not(b.open), b.same(a, "open")),
    "submit": And(a.open, Not(b.open), b.added == a.added + 1, b.same(a, "open", "added")),
    "Enter when it is closed": And(Not(a.open), b.same(a)),
}
for name, event in events().items():
    show(f"{name}: the rules still hold", [a.rules(), event], b.rules())
show("what is added is the link in the field, with a name, quality and files of that link only", [a.rules(), events()["submit"]],
     Implies(a.info, a.about == a.link))
show("one dialog adds its links once at most", [a.rules(), events()["submit"]], And(b.added == 1, Not(b.open)))
show("typing keeps what was found about the last link", [a.rules(), events(clears=False)["typing"]], b.rules(), breaks=True)
show("any answer is taken, whatever it is about", [a.rules(), events(by_seq=False)["an answer, late or not"]], b.rules(), breaks=True)

# The batch: `text` is in the field, the preview was made from `read`.
text, read, text2, read2, any_text = Ints("text read text2 read2 any_text")
prev, edit, prev2, edit2 = Bools("prev edit prev2 edit2")
rule = lambda p, e, t, r: Implies(And(p, Not(e)), t == r)
def step(compares=True):
    fresh = Or(Not(prev), read != text) if compares else Not(prev)
    return Or(And(Or(Not(prev), edit), text2 == any_text, read2 == read, prev2 == prev, edit2 == edit),   # typing in step 1
              And(Or(Not(prev), edit), prev2, Not(edit2), text2 == text, read2 == If(fresh, text, read)),  # Preview
              And(prev, edit2, prev2 == prev, text2 == text, read2 == read))                               # Edit links, Esc
show("batch: what is reviewed is what stands in the field", [rule(prev, edit, text, read), step()], rule(prev2, edit2, text2, read2))
show("batch: an old preview is shown for changed links", [rule(prev, edit, text, read), step(False)], rule(prev2, edit2, text2, read2), breaks=True)
# Replacing: `sent[n]` is the task request n was made for; the dialog may be another one by now.
shown, shown2, number = Ints("shown shown2 number")
up, up2 = Bools("up up2")
sent = Array("sent", IntSort(), IntSort())
def answered(carries=True):
    closes = And(up, sent[number] == shown) if carries else up
    return And(up2 == And(up, Not(closes)), shown2 == shown)
others_dialog = Implies(And(up, sent[number] != shown), And(up2, shown2 == shown))
show("replace link: an answer leaves the dialog of another task alone", [answered()], others_dialog)
show("replace link: an answer that does not say its task", [answered(False)], others_dialog, breaks=True)

# ---------------------------------------------------------------- 2. the settings page
STEPS = 10
V = BitVecSort(2)
REQS, MSGS, KEPT = 2, 3, 3
OK, REFUSED, NEWS = 0, 1, 2
def pick(c, x, y): return [If(c, p, q) for p, q in zip(x, y)]
def eq(x, y): return And(*[p == q for p, q in zip(x, y)])

def run(guard_known=True, merge=True, repeat=True, keep_refused=True, all_olds=True, prompt=False, steps=STEPS):
    """All runs. Field 0 is changed here only, field 1 elsewhere only. `prompt`: news and answers
    are read before anything else happens, and nothing is changed elsewhere while a save is under
    way. Without that the save wins, because the service takes all settings at once."""
    C = []
    two = lambda t: [Const(f"{t}{i}", V) for i in range(2)]
    service, first = two("service"), two("first")
    st = dict(known=BoolVal(False), conn=BoolVal(False), due=BoolVal(False), unsaved=BoolVal(False), saving=IntVal(0),
              base=first, draft=first, settings=first, sent=[first] * KEPT, heard=first, nsent=IntVal(0), has_heard=BoolVal(False), s=service, nreq=IntVal(0), nmsg=IntVal(0),
              req=[two(f"r{i}") for i in range(REQS)], msg=[two(f"m{i}") for i in range(MSGS)], kind=[Int(f"k{i}") for i in range(MSGS)],
              last=service[0], mine=BoolVal(False), other=service[1])
    trace, states = [], [st]
    def choose(c, x, y):
        if isinstance(x, list): return [choose(c, p, q) for p, q in zip(x, y)]
        return x if x is y else If(c, x, y)
    def push(o, kind, val):
        o["msg"] = [pick(o["nmsg"] == i, val, m) for i, m in enumerate(o["msg"])]
        o["kind"] = [If(o["nmsg"] == i, kind, k) for i, k in enumerate(o["kind"])]
        o["nmsg"] = o["nmsg"] + 1
    def rebase(o, val, when):
        mine = [Or(d != o["base"][f], *[And(o["nsent"] > i, d != o["sent"][i][f]) for i in range(KEPT) if all_olds]) for f, d in enumerate(o["draft"])]
        merged = [If(m, d, v) for m, d, v in zip(mine, o["draft"], val)] if merge else val
        o["draft"], o["base"] = pick(when, merged, o["draft"]), pick(when, val, o["base"])
        o["nsent"] = If(when, 0, o["nsent"])
    def quiet(o, when):
        o["unsaved"] = And(o["unsaved"], Not(And(when, o["saving"] == 0, Not(o["due"]), eq(o["draft"], o["settings"]))))
    def on_settings(o, val, when, answer):
        saving = o["saving"] > 0
        o["known"] = Or(when, o["known"])
        later, now = And(when, saving), And(when, Not(saving))
        newest = o["sent"][0]
        for i in range(1, KEPT): newest = pick(o["nsent"] > i, o["sent"][i], newest)
        o["base"] = pick(And(later, answer), val, pick(And(now, answer, o["nsent"] > 0), newest, o["base"]))
        o["heard"] = pick(later, val, o["heard"]); o["has_heard"] = Or(later, And(o["has_heard"], Not(now)))
        # Those that are answered are done with, the newest ones stay.
        drop, old = o["nsent"] - o["saving"], o["sent"]
        for by in range(1, KEPT + 1):
            moved = [old[min(i + by, KEPT - 1)] for i in range(KEPT)]
            o["sent"] = [pick(And(when, answer, drop == by), m, x) for m, x in zip(moved, o["sent"])]
        o["nsent"] = If(And(when, answer, drop > 0), o["saving"], o["nsent"])
        # Otherwise the page is as the service has it; `rebase` then takes everything over.
        held = Or(o["nsent"] > 0, o["due"], o["unsaved"])
        rebase(o, val, And(now, held))
        o["draft"], o["base"] = pick(And(now, Not(held)), val, o["draft"]), pick(And(now, Not(held)), val, o["base"])
        o["settings"] = pick(now, val, o["settings"])
        quiet(o, now)
    for k in range(steps):
        op, v, yes = Int(f"op{k}"), Const(f"v{k}", V), Bool(f"yes{k}")
        trace.append((op, v, yes))
        outs = []
        o = dict(st); o["draft"] = [v, st["draft"][1]]; o["due"] = BoolVal(True); o["last"] = v
        # Set back to what the page showed before anything was sent: that is no change.
        o["mine"] = Or(v != st["base"][0], *[And(st["nsent"] > i, v != st["sent"][i][0]) for i in range(KEPT)])
        outs.append((BoolVal(True), o))                                                        # 0 the user changes it
        o = dict(st); differs = Not(eq(st["draft"], st["settings"]))
        o["due"] = BoolVal(False); o["settings"] = pick(differs, st["draft"], st["settings"])
        o["req"] = [pick(And(differs, st["nreq"] == i), st["draft"], r) for i, r in enumerate(st["req"])]
        o["nreq"] = If(differs, st["nreq"] + 1, st["nreq"]); o["saving"] = If(differs, st["saving"] + 1, st["saving"])
        o["sent"] = [pick(And(differs, st["nsent"] == i), st["draft"], x) for i, x in enumerate(st["sent"])]
        o["nsent"] = If(differs, st["nsent"] + 1, st["nsent"])
        quiet(o, Not(differs))
        outs.append((And(Or(st["due"], st["unsaved"]), Or(st["known"], Not(guard_known)), st["nreq"] < REQS, st["nsent"] < KEPT), o)) # 1 it is saved, or "Try again"
        o = dict(st); o["s"] = pick(yes, st["req"][0], st["s"]); push(o, If(yes, OK, REFUSED), o["s"])
        o["req"] = st["req"][1:] + [st["req"][-1]]; o["nreq"] = st["nreq"] - 1
        outs.append((And(st["conn"], st["nreq"] > 0, st["nmsg"] < MSGS), o))                    # 2 the service takes or refuses it
        o = dict(st); kind, val = st["kind"][0], st["msg"][0]
        o["msg"] = st["msg"][1:] + [st["msg"][-1]]; o["kind"] = st["kind"][1:] + [st["kind"][-1]]; o["nmsg"] = st["nmsg"] - 1
        o["saving"] = If(kind == NEWS, st["saving"], st["saving"] - 1)
        o["unsaved"] = If(kind == OK, False, st["unsaved"])
        refused = kind == REFUSED
        on_settings(o, val, Not(refused), kind == OK)
        o["unsaved"] = Or(o["unsaved"], And(refused, keep_refused))
        last, has = And(refused, o["saving"] == 0), pick(o["has_heard"], o["heard"], o["base"])
        rebase(o, has, last)
        o["settings"] = pick(last, has, o["settings"]); o["has_heard"] = And(o["has_heard"], Not(last))
        outs.append((st["nmsg"] > 0, o))                                                       # 3 the window reads a message
        o = dict(st); o["s"] = [st["s"][0], v]; o["other"] = v; push(o, NEWS, o["s"])
        outs.append((And(st["conn"], st["nmsg"] < MSGS, Or(Not(prompt), st["nreq"] == 0)), o))   # 4 changed elsewhere
        o = dict(st); both = And(yes, st["nreq"] > 1, v == 0)                                 # some may still arrive
        o["s"] = pick(both, st["req"][1], pick(And(yes, st["nreq"] > 0), st["req"][0], st["s"])); o["due"] = Or(st["due"], And(st["saving"] > 0, repeat))
        o["nreq"], o["nmsg"], o["saving"] = IntVal(0), IntVal(0), IntVal(0); o["conn"] = o["known"] = o["has_heard"] = BoolVal(False)
        outs.append((st["conn"], o))                                                           # 5 the connection is lost
        o = dict(st); o["conn"] = BoolVal(True); push(o, NEWS, st["s"])
        outs.append((And(Not(st["conn"]), st["nmsg"] < MSGS), o))                              # 6 and comes back
        C += [op >= 0, op < len(outs)] + [Implies(op == i, g) for i, (g, _) in enumerate(outs)]
        if prompt: C.append(Implies(st["nmsg"] > 0, op == 3))
        nxt = outs[-1][1]
        for i in reversed(range(len(outs) - 1)):
            nxt = {key: choose(op == i, outs[i][1][key], nxt[key]) for key in nxt}
        st = nxt; states.append(st)
    return C, st, trace

rest = lambda s: And(s["conn"], s["known"], Not(s["due"]), s["saving"] == 0, s["nreq"] == 0, s["nmsg"] == 0)
kept = lambda s: Implies(s["mine"], s["draft"][0] == s["last"])
said = lambda s: Implies(rest(s), Or(s["unsaved"], eq(s["draft"], s["s"])))
def lost(s): return Implies(And(rest(s), Not(s["unsaved"]), s["mine"]), s["s"][0] == s["last"])
def others(s): return Implies(rest(s), s["s"][1] == s["other"])

C, end, how_ = run()
show(f"settings: what the user set stays on the page, {STEPS} events", C, kept(end), trace=how_)
show("settings: at rest the service has exactly what the page shows, or the page says that it is not saved", C, said(end))
show("settings: at rest the service has the last value that was set here", C, lost(end), trace=how_)
C, end, _ = run(prompt=True)
show("settings: a save here never takes back what was changed elsewhere", C, others(end))
for name, how, claim in [("saves before the service has said what it has", dict(guard_known=False, prompt=True), others),
                         ("news replace the whole page", dict(merge=False), kept),
                         ("a save that was cut off is not repeated", dict(repeat=False), lost),
                         ("only what the service had last counts as old", dict(all_olds=False), kept),
                         ("a refusal is not remembered", dict(keep_refused=False), said)]:
    C, end, _ = run(**how)
    show(name, C, claim(end), breaks=True)
raise SystemExit(bad != 0)

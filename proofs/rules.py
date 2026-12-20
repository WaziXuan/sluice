"""Z3 over every combination: when may old bytes be reused, and when may a request go direct.
Translated from crates/manager relink.rs + lifecycle.rs, crates/http run.rs, client.rs, crates/daemon factory.rs."""
from z3 import *
bad = 0
def prove(name, assume, claim):
    global bad
    s = Solver(); s.add(*assume); sane = s.check(); s.add(Not(claim)); r = s.check()
    ok = sane == sat and r == unsat; bad += not ok
    print(("PROVED  " if ok else "FAILED  ") + name + ("" if ok else f"\n        example: {s.model()}"))

# A validator is 0 when missing, otherwise its value.
ot, nt, oe, ne, ol, nl = Ints("old_total new_total old_etag new_etag old_date new_date")
keeps = And(ot == nt, Implies(oe != 0, ne == oe), Implies(ol != 0, nl == ol))
fit = And(ot == nt, (oe == 0) == (ne == 0), Implies(oe != 0, oe == ne),
          (ol == 0) == (nl == 0), Implies(ol != 0, ol == nl))
prove("resume: bytes are reused only for the same size, ETag and date", [fit],
      And(ot == nt, oe == ne, ol == nl))
prove("resume: what the engine accepts, the manager accepts too", [fit], keeps)

# Which way a request goes. strict = manual proxy and the switch is off.
manual, fallback, local, up, ftp = Bools("manual fallback local up ftp")
refused = And(manual, Not(fallback), ftp)
direct = And(Not(refused), Or(ftp, Not(manual), And(manual, fallback, local, Not(up))))
prove("proxy: with the switch off a new request never goes direct", [manual, Not(fallback)], Not(direct))
prove("proxy: http through a proxy on another computer never goes direct", [manual, Not(local), Not(ftp)], Not(direct))
raise SystemExit(bad != 0)

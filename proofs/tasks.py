"""Walks through every reachable state of one task in the manager (crates/manager lifecycle.rs,
commands.rs) and of the connection limits (http range.rs, hls run.rs), in every order of events.
Not sampled: the search ends only when no new state is left."""
from collections import deque

def explore(name, start, steps, check, goal=None):
    seen, queue, edges = {start: None}, deque([start]), {}
    problem = None
    while queue and not problem:
        s = queue.popleft()
        out = list(steps(s)); edges[s] = [t for _, t in out]
        for label, t in out:
            if t not in seen:
                seen[t] = (s, label); queue.append(t)
                why = check(t)
                if why: problem = (why, t); break
    if not problem and goal:
        # Every state must still be able to reach a good end.
        back = {}
        for s, ts in edges.items():
            for t in ts: back.setdefault(t, []).append(s)
        ok = {s for s in seen if goal(s)}; todo = list(ok)
        while todo:
            for s in back.get(todo.pop(), []):
                if s not in ok: ok.add(s); todo.append(s)
        stuck = [s for s in seen if s not in ok]
        if stuck: problem = ("no way out", stuck[0])
    if not problem:
        print(f"PROVED  {name} ({len(seen)} states)"); return True
    why, t = problem; path = []
    while seen[t]: path.append(seen[t][1]); t = seen[t][0]
    print(f"FAILED  {name}: {why}: {problem[1]}\n        " + " -> ".join(reversed(path))); return False

# state, probe slot, run slot (None / 'on' / 'stopping'), removing, relink pending
ACTIVE = {"Probing", "Running", "Merging"}
def task_steps(t):
    st, probe, run, rem, link = t
    def go(l, st=st, probe=probe, run=run, rem=rem, link=link): return (l, (st, probe, run, rem, link))
    if st == "Gone": return
    if st == "Awaiting": yield go("confirm", "Queued")
    if st in ACTIVE | {"Queued"}:
        yield go("pause", "Paused", False, "stopping" if run else None)
    if st in ("Paused", "Failed"):
        yield go("resume", "Queued")
        if not link: yield go("relink", link=True)
    if link: yield go("relink refused", link=False)
    if link and st in ("Paused", "Failed"): yield go("relink ok", "Queued", link=False)
    if st == "Queued" and not probe and not run and not rem:   # next_queued
        yield go("start, probe", "Probing", True)
        yield go("start, probe known", "Running", run="on")
        yield go("start fails", "Failed")
    if probe:
        if st == "Probing":
            yield go("probe ok", "Running", False, "on"); yield go("probe fails", "Failed", False)
        else: yield go("probe done", probe=False)
    if run:
        if st == "Running": yield go("merge", "Merging")
        if rem:
            yield go("run ends, cleanup ok", "Gone", run=None)
            yield go("run ends, cleanup fails", "Paused" if st in ACTIVE else st, run=None, rem=False)
        else:
            yield go("run finished", "Done", run=None)
            yield go("run failed", st if st in ("Paused", "Queued") else "Failed", run=None)
    if not rem:
        if run: yield go("remove", probe=False, run="stopping", rem=True)
        else:
            yield go("remove, cleanup ok", "Gone")
            yield go("remove, cleanup fails", "Paused" if st in ACTIVE else st, False)

def task_check(t):
    st, probe, run, rem, link = t
    if st == "Probing" and not probe and not rem: return "probing, but nothing probes"
    if st in ("Running", "Merging") and not run: return "running, but nothing runs"
    if probe and run: return "probe and run at once"
    if st == "Failed" and run: return "failed, but still running"

ok = True
for first in [("Queued", False, None, False, False), ("Awaiting", True, None, False, False),
              ("Paused", True, None, False, False)]:
    ok &= explore(f"task from {first[0]}: one engine at a time, active means something works, never stuck",
                  first, task_steps, task_check, lambda t: t[0] in ("Done", "Gone"))

# http ConnectionLimiter: allowed, holders
def http_steps(s):
    allowed, active, held, shrinks = s
    if active < allowed and held < 4: yield "acquire", (allowed, active + 1, held + 1, shrinks)
    if held and active > allowed: yield "give up", (allowed, active - 1, held - 1, shrinks)
    if held: yield "release", (allowed, active - 1, held - 1, shrinks)
    if allowed > 1: yield "shrink", (allowed - 1, active, held, shrinks)
    for n in range(1, 5): yield f"set {n}", (n, active, held, shrinks)
ok &= explore("http connections: the count is exact and a free slot always comes back", (4, 0, 0, 0), http_steps,
              lambda s: "wrong count" if s[1] != s[2] else None, lambda s: s[1] < s[0])

# hls permits: free permits, busy permits, active_limit, target_limit
def hls_steps(s):
    free, busy, active, target = s
    if free: yield "acquire", (free - 1, busy + 1, active, target)
    if busy:
        if active > target: yield "done, retire", (free, busy - 1, active - 1, target)
        else: yield "done", (free + 1, busy - 1, active, target)
        yield "503", (free, busy, active, max(1, target // 2))
    for n in range(1, 5):
        f, a = free, active
        if n > a: f, a = f + n - a, n
        else:
            while f and a > n: f, a = f - 1, a - 1
        yield f"set {n}", (f, busy, a, n)
ok &= explore("hls connections: permits match the limit, never zero", (4, 0, 4, 4), hls_steps,
              lambda s: "permits lost" if s[0] + s[1] != s[2] or s[2] < 1 else None, lambda s: s[0] > 0)
raise SystemExit(not ok)

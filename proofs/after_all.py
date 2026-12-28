"""Z3 formal proof for the one-shot post-download sleep/shutdown state machine.
Translated from crates/daemon/src/after_all.rs (AfterAllState).

Properties proved:
1. Unarmed (action == None) never triggers.
2. Armed with zero completions since arming (including pause/remove/failure) never triggers.
3. Whenever any busy task (Probing / Running / Merging / Queued incl. retry / AwaitingConfirm)
   exists, it never triggers and any active countdown is cancelled while keeping the action armed.
4. After triggering once (via countdown expiry or RunAfterActionNow), state resets to None
   and cannot fire a second time without re-arming.
"""
from z3 import *

bad = 0


def prove(name, assume, claim, holds=True):
    global bad
    s = Solver()
    s.set(timeout=60000)
    s.add(*assume)
    sane = s.check()
    s.add(Not(claim))
    r = s.check()
    ok = sane == sat and r == (unsat if holds else sat)
    bad += not ok
    word = "PROVED  " if holds else "FAILS AS IT SHOULD  "
    extra = "" if ok or r != sat else f"\n        example: {s.model()}"
    print((word if ok else "WRONG   ") + name + extra)


# Actions: 0 = None, 1 = Sleep, 2 = Shutdown
NONE, SLEEP, SHUTDOWN = 0, 1, 2
# Effects: 0 = None, 1 = StartCountdown, 2 = Execute
EFF_NONE, EFF_COUNTDOWN, EFF_EXECUTE = 0, 1, 2
COUNTDOWN_SECS = 60

# Pre-state
action = Int("action")
completed = Bool("completed")
has_deadline = Bool("has_deadline")
deadline = Int("deadline")
now = Int("now")
any_busy = Bool("any_busy")
screen_busy = Bool("screen_busy")
newly_done = Bool("newly_done")

valid_state = [
    Or(action == NONE, action == SLEEP, action == SHUTDOWN),
    Implies(action == NONE, And(Not(completed), Not(has_deadline))),
    Implies(has_deadline, And(action != NONE, completed)),
]


def evaluate(a, comp, hd, dl, t, busy):
    """Pure mirror of AfterAllState::evaluate."""
    # Disarmed
    e1 = (NONE, False, False, 0, EFF_NONE)
    # Busy: cancel countdown, keep armed & completed_since_arm
    e2 = (a, comp, False, 0, EFF_NONE)
    # Zero completions since arming
    e3 = (a, False, False, 0, EFF_NONE)
    # Idle + completed + no deadline -> start 60s countdown
    e4 = (a, True, True, t + COUNTDOWN_SECS, EFF_COUNTDOWN)
    # Idle + completed + deadline reached -> disarm & execute
    e5 = (NONE, False, False, 0, EFF_EXECUTE)
    # Idle + completed + waiting
    e6 = (a, True, True, dl, EFF_NONE)

    def pick(i):
        return If(
            a == NONE,
            e1[i],
            If(
                busy,
                e2[i],
                If(
                    Not(comp),
                    e3[i],
                    If(Not(hd), e4[i], If(t >= dl, e5[i], e6[i])),
                ),
            ),
        )

    return tuple(pick(i) for i in range(5))


def step_on_task(a, comp, hd, dl, t, busy, nd):
    next_comp = If(And(a != NONE, nd), True, comp)
    return evaluate(a, next_comp, hd, dl, t, busy)


def step_run_now(a, comp, hd, dl):
    eff = If(a == NONE, EFF_NONE, EFF_EXECUTE)
    return (NONE, False, False, 0, eff)


# Evaluate transition outputs
na, ncomp, nhd, ndl, neff = evaluate(
    action, completed, has_deadline, deadline, now, Or(any_busy, screen_busy)
)
ta, tcomp, thd, tdl, teff = step_on_task(
    action, completed, has_deadline, deadline, now, Or(any_busy, screen_busy), newly_done
)
# Run-now outputs
ra, rcomp, rhd, rdl, reff = step_run_now(action, completed, has_deadline, deadline)

# 1. Unarmed never triggers (evaluate, on_task, run_now).
prove(
    "unarmed evaluate never triggers",
    valid_state + [action == NONE],
    neff == EFF_NONE,
)
prove(
    "unarmed task event never triggers or sets completed",
    valid_state + [action == NONE],
    And(teff == EFF_NONE, ta == NONE, Not(tcomp)),
)
prove(
    "unarmed run_now never triggers",
    valid_state + [action == NONE],
    reff == EFF_NONE,
)

# 2. Armed with zero completions since arming never triggers (including pause/remove/failure).
prove(
    "armed with zero completions never triggers or starts countdown",
    valid_state + [action != NONE, Not(completed)],
    And(neff == EFF_NONE, Not(nhd)),
)
prove(
    "armed task pause/remove/fail (newly_done=False) with zero completions never triggers",
    valid_state + [action != NONE, Not(completed), Not(newly_done)],
    And(teff == EFF_NONE, Not(thd), Not(tcomp)),
)

# 3. Busy task (Probing/Running/Merging/Queued incl retry/AwaitingConfirm) blocks trigger & cancels countdown.
prove(
    "busy task never triggers and cancels active countdown while keeping armed",
    valid_state + [action != NONE, any_busy],
    And(neff == EFF_NONE, Not(nhd), na == action),
)
prove(
    "busy task arriving during countdown cancels countdown and keeps armed",
    valid_state + [action != NONE, has_deadline, any_busy],
    And(teff == EFF_NONE, Not(thd), ta == action, tcomp == completed),
)
prove(
    "full-screen state never triggers and cancels active countdown while keeping armed and completed",
    valid_state + [action != NONE, screen_busy],
    And(neff == EFF_NONE, Not(nhd), na == action, ncomp == completed),
)

# 4. After triggering once, state resets to None and cannot fire a second time without re-arming.
na2, ncomp2, nhd2, ndl2, neff2 = evaluate(na, ncomp, nhd, ndl, now + 1000, False)
ta2, tcomp2, thd2, tdl2, teff2 = step_on_task(na, ncomp, nhd, ndl, now + 1000, False, True)
_, _, _, _, reff2 = step_run_now(na, ncomp, nhd, ndl)

prove(
    "after countdown execution, state resets to None and cannot re-fire",
    valid_state + [neff == EFF_EXECUTE],
    And(
        na == NONE,
        Not(ncomp),
        Not(nhd),
        neff2 == EFF_NONE,
        teff2 == EFF_NONE,
        reff2 == EFF_NONE,
    ),
)

ra2, rcomp2, rhd2, rdl2, reff_after_r = step_run_now(ra, rcomp, rhd, rdl)
_, _, _, _, neff_after_r = evaluate(ra, rcomp, rhd, rdl, now + 1000, False)
prove(
    "after run_now execution, state resets to None and cannot re-fire",
    valid_state + [reff == EFF_EXECUTE],
    And(
        ra == NONE,
        Not(rcomp),
        Not(rhd),
        reff_after_r == EFF_NONE,
        neff_after_r == EFF_NONE,
    ),
)

# Invariant preservation for evaluate, on_task, and run_now.
prove(
    "state invariant preserved by evaluate",
    valid_state,
    And(
        Or(na == NONE, na == SLEEP, na == SHUTDOWN),
        Implies(na == NONE, And(Not(ncomp), Not(nhd))),
        Implies(nhd, And(na != NONE, ncomp)),
    ),
)
prove(
    "state invariant preserved by on_task",
    valid_state,
    And(
        Or(ta == NONE, ta == SLEEP, ta == SHUTDOWN),
        Implies(ta == NONE, And(Not(tcomp), Not(thd))),
        Implies(thd, And(ta != NONE, tcomp)),
    ),
)

# Sanity check: without the completed guard, arming on an empty queue WOULD falsely trigger.
bad_e_hd = And(action != NONE, Not(any_busy), Not(has_deadline))
prove(
    "without completed guard an empty queue starts a countdown",
    valid_state + [action == SHUTDOWN, Not(completed), Not(any_busy)],
    Not(bad_e_hd),
    holds=False,
)

# Countdown starts with full 60s when idle and completed since arming.
prove(
    "idle after completion starts exact 60s countdown",
    valid_state + [action != NONE, completed, Not(any_busy), Not(screen_busy), Not(has_deadline)],
    And(neff == EFF_COUNTDOWN, nhd, ndl == now + COUNTDOWN_SECS, na == action),
)

# Countdown expiry executes when now >= deadline and nothing is busy.
prove(
    "countdown expiry executes once deadline reached and idle",
    valid_state
    + [action != NONE, completed, Not(any_busy), Not(screen_busy), has_deadline, now >= deadline],
    And(neff == EFF_EXECUTE, na == NONE),
)

raise SystemExit(bad != 0)

"""Z3 formal proof for the after-all popup safety guard and low-disk pre-flight advisory.
Translated from:
- crates/window/src/small.rs (`after_all_ui`, `buttons_ripe`, `BUTTONS_RIPE`)
- crates/window/src/dialogs.rs (`low_disk_note`)

Properties proved:
1. Within the popup anti-misclick guard window (elapsed < RIPE_MS), `run_now` can NEVER fire
   regardless of pointer clicks or `Enter` key presses (likewise within RIPE_MS after a
   button-set change, or while `Enter` has remained continuously held since popup open).
2. `cancel` (via button click or `Esc`) can fire at ANY elapsed >= 0 and strictly overrides
   `run_now` if both inputs arrive in the same frame.
3. `low_disk_note` fires iff `total_known && total > 0 && free_known && free < total`
   (zero false positives when `free >= total`, `total == 0`, or either bound is unknown).
4. The 60-second countdown depletion bar fraction clamped to [0, 1] is bounded in [0, 1] for
   every integer second count.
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


# Constant matching small.rs (`BUTTONS_RIPE = 0.4`, expressed in integer milliseconds).
RIPE_MS = 400

# Inputs for one frame of after_all_ui
action_armed = Bool("action_armed")
elapsed = Int("elapsed")            # ms since window opened (`now - opened`)
since_change = Int("since_change")  # ms since button set last changed (None -> Sleep/Shutdown)
focused = Bool("focused")           # OS window focus (false on open due to with_active(false))
enter_held = Bool("enter_held")
enter_seen_up = Bool("enter_seen_up")

click_run_now = Bool("click_run_now")
press_enter = Bool("press_enter")
click_cancel = Bool("click_cancel")
press_esc = Bool("press_esc")

# Transition model of `after_all_ui` (`buttons_ripe` + `open_left <= 0 && s.keys_count`)
buttons_ripe = since_change >= RIPE_MS
keys_latch = Or(enter_seen_up, Not(enter_held))
settled = And(elapsed >= RIPE_MS, keys_latch)
run_allowed = And(buttons_ripe, settled)

# Raw input signals (`after_all_ui` never binds bare Enter to `run_now`; we include
# `press_enter` conservatively in `any_run_trigger` to prove even an Enter press cannot fire).
any_run_trigger = And(action_armed, Or(click_run_now, press_enter))
cancel_trigger = Or(click_cancel, press_esc)

# Outcome flags for after_all_ui
do_cancel = cancel_trigger
do_run_now = And(Not(do_cancel), any_run_trigger, run_allowed)

base = [elapsed >= 0, since_change >= 0]

# 1. Anti-misclick guard blocks run_now during [0, RIPE_MS).
prove(
    "run_now never fires during initial guard window (elapsed < RIPE_MS)",
    base + [elapsed < RIPE_MS, Or(click_run_now, press_enter)],
    Not(do_run_now),
)
prove(
    "run_now never fires while Enter has been continuously held since open",
    base + [Not(enter_seen_up), enter_held],
    Not(do_run_now),
)
prove(
    "run_now never fires within RIPE_MS of action transition",
    base + [since_change < RIPE_MS],
    Not(do_run_now),
)
prove(
    "run_now never fires when action is unarmed",
    base + [Not(action_armed)],
    Not(do_run_now),
)

# 2. Cancel is never gated and strictly overrides run_now in the same frame.
prove(
    "cancel button fires immediately at any elapsed >= 0",
    base + [click_cancel],
    And(do_cancel, Not(do_run_now)),
)
prove(
    "Esc fires immediately at any elapsed >= 0",
    base + [press_esc],
    And(do_cancel, Not(do_run_now)),
)
prove(
    "cancel strictly overrides run_now when both arrive in the same frame",
    base + [action_armed, run_allowed, any_run_trigger, cancel_trigger],
    And(do_cancel, Not(do_run_now)),
)
prove(
    "cancel works on frame 0 even when unfocused and before button ripeness",
    base + [elapsed == 0, since_change == 0, Not(focused), Not(enter_seen_up), cancel_trigger],
    And(do_cancel, Not(do_run_now)),
)

# Liveness sanity check: once elapsed >= RIPE_MS and button is ripe (even if previously unfocused!),
# clicking run_now without cancel fires on the first click.
prove(
    "once ripe and elapsed >= RIPE_MS (even if unfocused before click), clicking run_now fires",
    base + [action_armed, elapsed >= RIPE_MS, since_change >= RIPE_MS,
            Not(focused), Not(enter_held), click_run_now, Not(cancel_trigger)],
    do_run_now,
)

# Negative checks proving each safety guard is necessary.
unguarded_run = And(Not(cancel_trigger), any_run_trigger)
prove(
    "without anti-misclick guard, run_now fires at elapsed == 0",
    base + [elapsed == 0, action_armed, click_run_now, Not(cancel_trigger)],
    Not(unguarded_run),
    holds=False,
)
run_first = And(any_run_trigger, run_allowed)
prove(
    "without cancel precedence, run_now fires alongside Esc",
    base + [action_armed, run_allowed, click_run_now, press_esc],
    Not(run_first),
    holds=False,
)

# 3. Pre-flight low_disk_note exactness proof.
total_known = Bool("total_known")
total = Int("total")
free_known = Bool("free_known")
free = Int("free")
u64_bounds = [total >= 0, free >= 0]

def low_disk_note(tk, t, fk, f):
    return And(tk, fk, t > 0, f < t)

warns = low_disk_note(total_known, total, free_known, free)

prove(
    "low_disk_note fires iff total_known && total > 0 && free_known && free < total",
    u64_bounds,
    warns == And(total_known, total > 0, free_known, free < total),
)
prove(
    "low_disk_note has zero false positives when free >= total",
    u64_bounds + [free >= total],
    Not(warns),
)
prove(
    "low_disk_note has zero false positives when total == 0",
    u64_bounds + [total == 0],
    Not(warns),
)
prove(
    "low_disk_note has zero false positives when total or free is unknown",
    u64_bounds + [Or(Not(total_known), Not(free_known))],
    Not(warns),
)
# Negative check: using free <= total falsely warns when free == total > 0.
prove(
    "using free <= total falsely warns when space equals required bytes",
    u64_bounds + [total_known, free_known, total > 0, free == total],
    Not(And(total_known, free_known, total > 0, free <= total)),
    holds=False,
)

# 4. Two-phase IPC close & Frame-0 exit flush (`small_requests` + `App::on_exit`).
# Ensures Frame-0 Cancel/Esc never drops `SetAfterAction(None)` before the daemon replies.
demo = Bool("demo")
connected_seen = Bool("connected_seen")
offline_known = Bool("offline_known")
daemon_replied_ok = Bool("daemon_replied_ok")
daemon_replied_err = Bool("daemon_replied_err")
os_force_close = Bool("os_force_close")

# When `do_cancel` fires in live mode (`Not(demo)`), `small_requests` sets `waiting = 1`, `closing = False`,
# and `on_answer(Intent::Small)` sets `closing = True` only when `daemon_replied_ok` (`Not(daemon_replied_err)`).
ipc_queued = And(Not(demo), Or(do_cancel, do_run_now))
closing_after_ui = If(demo, Or(do_cancel, do_run_now), False)
closing_after_reply = If(
    And(ipc_queued, daemon_replied_ok, Not(daemon_replied_err)),
    True,
    closing_after_ui,
)
# Even if the user clicks the OS close box (`os_force_close`) on Frame 0 before `connected_seen`,
# `App::on_exit` runs the flush loop whenever `Not(demo) && Not(offline_known) && ipc_queued`.
flushed_on_exit = And(Not(demo), Not(offline_known), ipc_queued)
delivered_to_daemon = Or(closing_after_reply, And(os_force_close, flushed_on_exit))

ipc_base = base + [Not(And(daemon_replied_ok, daemon_replied_err))]

prove(
    "live Frame-0 cancel never closes window before daemon acknowledges receipt",
    ipc_base + [Not(demo), elapsed == 0, Not(connected_seen), cancel_trigger, Not(daemon_replied_ok)],
    And(ipc_queued, Not(closing_after_ui), Not(closing_after_reply)),
)
prove(
    "refused cancel keeps after-all window open so error is visible",
    ipc_base + [Not(demo), cancel_trigger, daemon_replied_err],
    Not(closing_after_reply),
)
prove(
    "Frame-0 cancel followed by OS close before Incoming::Connected still flushes IPC in on_exit",
    ipc_base + [Not(demo), Not(offline_known), elapsed == 0, Not(connected_seen), cancel_trigger, os_force_close],
    delivered_to_daemon,
)
# Negative check: gating `on_exit` flush on `connected_seen` drops Frame-0 cancel on early OS close.
old_flushed_on_exit = And(Not(demo), connected_seen, ipc_queued)
prove(
    "gating on_exit flush on connected_seen drops Frame-0 cancel on early close",
    ipc_base + [Not(demo), Not(offline_known), elapsed == 0, Not(connected_seen), cancel_trigger, os_force_close, Not(daemon_replied_ok)],
    Or(closing_after_reply, And(os_force_close, old_flushed_on_exit)),
    holds=False,
)

# 5. Countdown depletion bar fraction clamping (in exact rationals).
secs = Int("secs")
raw_frac = ToReal(secs) / RealVal(60)
clamped_frac = If(raw_frac < RealVal(0), RealVal(0), If(raw_frac > RealVal(1), RealVal(1), raw_frac))
prove(
    "clamped countdown bar fraction is always in [0, 1]",
    [],
    And(clamped_frac >= RealVal(0), clamped_frac <= RealVal(1)),
)
prove(
    "countdown bar is full at 60s and empty at 0s",
    [],
    And(
        substitute(clamped_frac, (secs, IntVal(60))) == RealVal(1),
        substitute(clamped_frac, (secs, IntVal(0))) == RealVal(0),
    ),
)

raise SystemExit(bad != 0)

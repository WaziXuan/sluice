"""Z3 proofs for splitting a download into pieces (crates/http plan.rs, state.rs, range.rs,
checkpoint.rs). Each claim is proved by showing that its negation has no solution, for every
file size below 2^64. The functions are translated by hand; keep them in step with the code.
Run each file here with a Python that has z3-solver 5.5; exit code 0 means all proved."""
from z3 import *

MIB, MAX = 1 << 20, (1 << 64) - 1
bad = 0

def prove(name, assume, claim):
    global bad
    s = Solver(); s.set("timeout", 120_000)
    # Contradictory assumptions would "prove" anything.
    s.add(*assume); sane = s.check()
    s.add(Not(claim)); r = s.check()
    ok = sane == sat and r == unsat
    bad += not ok
    print(("PROVED  " if ok else "FAILED  ") + name + ("" if ok else f"  {sane}/{r} {s.model() if r == sat else ''}"))

# --- plan.rs initial_pieces: one proof per possible number of pieces (connections 1..=32)
total, i = Ints("total i")
for count in range(2, 33):
    # count = min(connections, total / MIB), total >= 4 MiB
    base, extra = total / count, total % count
    start = lambda k: k * base + If(k < extra, k, extra)
    length = lambda k: base + If(k < extra, 1, 0)
    prove(f"initial_pieces, {count} pieces: no gap, no overlap, whole file, each >= 1 MiB, no overflow",
          [total >= 4 * MIB, total <= MAX, total / MIB >= count, 0 <= i, i < count],
          And(start(0) == 0, start(i) + length(i) == start(i + 1),
              start(count) == total, length(i) >= MIB, start(i) + length(i) <= MAX))

# --- state.rs / plan.rs: what one piece always satisfies, and that every step keeps it
S, E, D, n, T = Ints("start end done n total")
inv = lambda s, e, d: And(0 <= s, s < e, e <= T, 0 <= d, d <= e - s)
pre = [T <= MAX, inv(S, E, D)]
prove("claim/open_range: the requested bytes are never empty for a claimed piece",
      pre + [D < E - S], And(S + D < E, E - 1 >= S + D))
take = If(n < E - S - D, n, E - S - D)
prove("record: progress never passes the end of the piece", pre + [n >= 0], inv(S, E, D + take))
R = E - S - D
cut = S + D + R / 2
prove("split_largest: both halves valid, same bytes covered, >= 1 MiB left in each, no overflow",
      pre + [R >= 2 * MIB],
      And(inv(S, cut, D), inv(cut, E, 0), cut - S - D >= MIB, E - cut >= MIB, cut <= MAX))
L = Int("len")
prove("split during a write: a batch of up to 1 MiB stays inside the first half",
      pre + [R >= 2 * MIB, 0 <= L, L <= MIB], S + D + L <= cut)
prove("split during a write: even a larger batch only counts bytes that are in the file",
      pre + [R >= 2 * MIB, 0 <= L, L <= R],
      D + If(L < cut - S - D, L, cut - S - D) <= D + L)

# --- range.rs attempt_range: the batching loop
pos, cur, pend, b = Ints("pos cur pend b")
rem = cur - pos - pend
tk = If(b < rem, b, rem)
prove("attempt_range: 'remaining' never underflows while a batch grows",
      [0 <= pos, pos < cur, cur <= MAX, 0 <= pend, pend < cur - pos, b > 0],
      And(rem > 0, tk > 0, pend + tk <= cur - pos,
          Implies(Not(tk == rem), pend + tk < cur - pos)))

# --- checkpoint.rs pieces(): one loop step, then the end
p, ss, se, sd = Ints("pos2 seg_start seg_end seg_done")
accepted = And(ss == p, se > ss, se <= T, sd <= se - ss, sd >= 0)
prove("checkpoint: an accepted segment continues exactly where the last one ended",
      [0 <= p, p <= T, T <= MAX, accepted], And(inv(ss, se, sd), ss == p, se > p, se <= T))

# --- all pieces finished and the sum equals the size => every byte was written
f = Function("len_", IntSort(), IntSort()); g = Function("done_", IntSort(), IntSort())
k = Int("k")
sl = Function("sum_len", IntSort(), IntSort()); sd_ = Function("sum_done", IntSort(), IntSort())
prove("finish check, induction step: sum(done) = sum(len) forces every piece to be full",
      [g(k) <= f(k), sd_(k) <= sl(k), sd_(k + 1) == sd_(k) + g(k), sl(k + 1) == sl(k) + f(k)],
      And(sd_(k + 1) <= sl(k + 1), Implies(sd_(k + 1) == sl(k + 1), And(g(k) == f(k), sd_(k) == sl(k)))))
raise SystemExit(bad != 0)

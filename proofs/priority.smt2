; Queue-admission model. A single actor reads and reserves atomically. A start
; is an admission, including an attempt that subsequently fails. A new
; capacity can be below busy, and a slot may never free (no wall-time bound).
; The fairness proof concerns the oldest continuously eligible normal.
(set-logic QF_LIA)
(define-fun room ((busy Int) (capacity Int) (exit Bool)) Bool
  (and (not exit) (< busy capacity)))
(define-fun prefer ((streak Int) (normal Bool) (priority Bool)) Bool
  (and priority (or (not normal) (< streak 3))))
(define-fun advance ((streak Int) (normal Bool) (priority-chosen Bool)) Int
  (ite (and normal priority-chosen) (+ streak 1) 0))
(define-fun eligible ((queued Bool) (probe Bool) (run Bool) (removing Bool)) Bool
  (and queued (not probe) (not run) (not removing)))

(declare-const busy Int)
(declare-const capacity Int)
(declare-const exit Bool)
(assert (>= busy 0))
(assert (> capacity 0))
(push)
; Admission never crosses the limit, including immediately after lowering it.
(assert (room busy capacity exit))
(assert (or (> (+ busy 1) capacity) exit))
(check-sat) ; unsat
(pop)

; Within the selected tier, each pair is compared by the stable sequence.
; Any larger queue is a fold of those same pairwise minima.
(declare-const queued-a Bool)
(declare-const queued-b Bool)
(declare-const paused-a Bool)
(declare-const paused-b Bool)
(declare-const probe-a Bool)
(declare-const probe-b Bool)
(declare-const run-a Bool)
(declare-const run-b Bool)
(declare-const removing-a Bool)
(declare-const removing-b Bool)
(declare-const seq-a Int)
(declare-const seq-b Int)
(assert (not (= seq-a seq-b)))
(assert (=> paused-a (not queued-a)))
(assert (=> paused-b (not queued-b)))
(define-fun can-a () Bool (eligible queued-a probe-a run-a removing-a))
(define-fun can-b () Bool (eligible queued-b probe-b run-b removing-b))
(define-fun pick-a () Bool (and can-a (or (not can-b) (< seq-a seq-b))))
(define-fun pick-b () Bool (and can-b (or (not can-a) (< seq-b seq-a))))
(push)
(assert (or (and pick-a can-b (< seq-b seq-a))
            (and pick-b can-a (< seq-a seq-b))
            (and pick-a paused-a) (and pick-b paused-b)))
(check-sat) ; unsat
(pop)

(declare-const s Int)
(declare-const normal Bool)
(declare-const priority Bool)
(assert (and (>= s 0) (<= s 3)))
(push)
; Inductive streak bound for every admission, with arbitrary tier presence.
(assert (> (advance s normal (prefer s normal priority)) 3))
(check-sat) ; unsat
(pop)

; Each of four opportunities has a waiting normal and a priority to compete
; with it. A missing priority would admit the normal earlier.
(define-fun s1 () Int (advance s true (prefer s true true)))
(define-fun s2 () Int (advance s1 true (prefer s1 true true)))
(define-fun s3 () Int (advance s2 true (prefer s2 true true)))
(push)
(assert (and (prefer s true true) (prefer s1 true true)
             (prefer s2 true true) (prefer s3 true true)))
(check-sat) ; unsat
(pop)

; Broken variant never reads the streak when a priority is available.
(define-fun broken-prefer ((streak Int) (normal Bool) (priority Bool)) Bool
  priority)
(define-fun b1 () Int (advance s true (broken-prefer s true true)))
(define-fun b2 () Int (advance b1 true (broken-prefer b1 true true)))
(define-fun b3 () Int (advance b2 true (broken-prefer b2 true true)))
(define-fun b4 () Int (advance b3 true (broken-prefer b3 true true)))
(push)
(assert (= s 0))
(assert (> b4 3))
(check-sat) ; sat
(get-value (s b1 b2 b3 b4))
(pop)

; A new oldest normal, or a transition that made the same task ineligible,
; begins a new wait. An admission never has to observe that task absent.
(define-fun wait-streak ((streak Int) (same-head Bool) (continuous Bool)) Int
  (ite (and same-head continuous) streak 0))
(push)
(assert (not (prefer (wait-streak s true false) true true)))
(check-sat) ; unsat: resuming the same task opens a full new burst
(pop)

; Slot admission charges the burst whether or not the launch succeeds.
(define-fun after-priority-attempt ((streak Int) (launch-ok Bool)) Int
  (advance streak true true))
(push)
(assert (= s 2))
(assert (prefer s true true))
(assert (prefer (after-priority-attempt s false) true true))
(check-sat) ; unsat: a failed third launch makes the next slot normal
(pop)

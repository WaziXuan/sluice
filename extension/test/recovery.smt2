;; Z3 model for Task 05 safe relink session invariants.
;;
;; Assumptions:
;; - Bounded trace of N=4 steps over a single session reference.
;; - Status values: 0=Waiting, 1=Completed, 2=Canceled, 3=Expired,
;;   4=TaskRemoved, 5=RevisionChanged, 6=RestartLost.
;; - Verdict values: 0=SameVersion, 1=DifferentVersion, 2=Unknown.
;; - Event values: 0=Noop, 1=MatchCandidate, 2=FinishProbe,
;;   3=Cancel, 4=Timeout, 5=TaskRemove, 6=RevChange, 7=Restart.
;; - Pairs with Rust tests in crates/manager/tests/recovery.rs:
;;     stale_probe_cannot_commit_after_cancel_timeout_remove_or_rev_change
;;     failed_new_link_allows_retry_and_restart_ends_waiting
;;     conservative_source_check_verdicts
;;     starting_second_session_for_same_task_cancels_previous_waiting_session

(set-logic QF_LIA)

(define-const WAITING Int 0)
(define-const COMPLETED Int 1)
(define-const CANCELED Int 2)
(define-const EXPIRED Int 3)
(define-const TASK_REMOVED Int 4)
(define-const REV_CHANGED Int 5)
(define-const RESTART_LOST Int 6)

(define-const VERDICT_SAME Int 0)
(define-const VERDICT_DIFF Int 1)
(define-const VERDICT_UNKNOWN Int 2)

(define-const EV_NOOP Int 0)
(define-const EV_MATCH Int 1)
(define-const EV_PROBE Int 2)
(define-const EV_CANCEL Int 3)
(define-const EV_TIMEOUT Int 4)
(define-const EV_REMOVE Int 5)
(define-const EV_REV Int 6)
(define-const EV_RESTART Int 7)

(define-fun valid_event ((e Int)) Bool (and (>= e 0) (<= e 7)))
(define-fun valid_verdict ((v Int)) Bool (and (>= v 0) (<= v 2)))

;; Build a reusable transition predicate parameterized by two bug flags:
;; - bug_commit_after_cancel: allows FinishProbe to commit from CANCELED
;; - bug_splice_unknown: allows FinishProbe to commit on UNKNOWN even when has_progress=true
(define-fun step_rel (
    (s Int) (att Bool) (c Int) (inv_term Bool)
    (e Int) (v Int) (has_prog Bool) (task_ok Bool) (rev_ok Bool) (not_exp Bool) (att_ok Bool)
    (s2 Int) (att2 Bool) (c2 Int) (inv_term2 Bool)
    (did_commit Bool)
    (bug_commit_after_cancel Bool)
    (bug_splice_unknown Bool)) Bool
  (and
    (valid_event e)
    (valid_verdict v)
    (ite (= e EV_NOOP)
      (and (= s2 s) (= att2 att) (= c2 c) (= inv_term2 inv_term) (not did_commit))
    (ite (= e EV_MATCH)
      (ite (and (= s WAITING) (not att) not_exp)
        (and (= s2 WAITING) att2 (= c2 c) (= inv_term2 inv_term) (not did_commit))
        (ite (and (= s WAITING) (not not_exp))
          (and (= s2 EXPIRED) (not att2) (= c2 c) inv_term2 (not did_commit))
          (and (= s2 s) (= att2 att) (= c2 c) (= inv_term2 inv_term) (not did_commit))))
    (ite (= e EV_CANCEL)
      (ite (= s WAITING)
        (and (= s2 CANCELED) (= att2 (and bug_commit_after_cancel att)) (= c2 c) inv_term2 (not did_commit))
        (and (= s2 s) (= att2 att) (= c2 c) (= inv_term2 inv_term) (not did_commit)))
    (ite (= e EV_TIMEOUT)
      (ite (= s WAITING)
        (and (= s2 EXPIRED) (not att2) (= c2 c) inv_term2 (not did_commit))
        (and (= s2 s) (= att2 att) (= c2 c) (= inv_term2 inv_term) (not did_commit)))
    (ite (= e EV_REMOVE)
      (ite (= s WAITING)
        (and (= s2 TASK_REMOVED) (not att2) (= c2 c) inv_term2 (not did_commit))
        (and (= s2 s) (= att2 att) (= c2 c) (= inv_term2 inv_term) (not did_commit)))
    (ite (= e EV_REV)
      (ite (= s WAITING)
        (and (= s2 REV_CHANGED) (not att2) (= c2 c) inv_term2 (not did_commit))
        (and (= s2 s) (= att2 att) (= c2 c) (= inv_term2 inv_term) (not did_commit)))
    (ite (= e EV_RESTART)
      (ite (= s WAITING)
        (and (= s2 RESTART_LOST) (not att2) (= c2 c) inv_term2 (not did_commit))
        (and (= s2 s) (= att2 att) (= c2 c) (= inv_term2 inv_term) (not did_commit)))
    ;; EV_PROBE
    (let ((status_ok (or (= s WAITING) (and bug_commit_after_cancel (= s CANCELED))))
          (evidence_ok (or (= v VERDICT_SAME)
                           (and (= v VERDICT_UNKNOWN) (or (not has_prog) bug_splice_unknown)))))
      (ite (and status_ok att att_ok not_exp task_ok rev_ok evidence_ok)
        (and (= s2 COMPLETED) (not att2) (= c2 (+ c 1)) (= inv_term2 inv_term) did_commit)
        (ite (and (= s WAITING) att att_ok (not not_exp))
          (and (= s2 EXPIRED) (not att2) (= c2 c) inv_term2 (not did_commit))
          (ite (and (= s WAITING) att att_ok (not task_ok))
            (and (= s2 TASK_REMOVED) (not att2) (= c2 c) inv_term2 (not did_commit))
            (ite (and (= s WAITING) att att_ok (not rev_ok))
              (and (= s2 REV_CHANGED) (not att2) (= c2 c) inv_term2 (not did_commit))
              (ite (and (= s WAITING) att att_ok)
                ;; Failed probe or DifferentVersion/Unknown-with-progress releases attempt and stays Waiting.
                (and (= s2 WAITING) (not att2) (= c2 c) (= inv_term2 inv_term) (not did_commit))
                (and (= s2 s) (= att2 att) (= c2 c) (= inv_term2 inv_term) (not did_commit)))))))))))))))))

;; Trace declarations (t = 0..4)
(declare-const s0 Int) (declare-const s1 Int) (declare-const s2 Int) (declare-const s3 Int) (declare-const s4 Int)
(declare-const a0 Bool) (declare-const a1 Bool) (declare-const a2 Bool) (declare-const a3 Bool) (declare-const a4 Bool)
(declare-const c0 Int) (declare-const c1 Int) (declare-const c2 Int) (declare-const c3 Int) (declare-const c4 Int)
(declare-const t0 Bool) (declare-const t1 Bool) (declare-const t2 Bool) (declare-const t3 Bool) (declare-const t4 Bool)

(declare-const e0 Int) (declare-const e1 Int) (declare-const e2 Int) (declare-const e3 Int)
(declare-const v0 Int) (declare-const v1 Int) (declare-const v2 Int) (declare-const v3 Int)
(declare-const p0 Bool) (declare-const p1 Bool) (declare-const p2 Bool) (declare-const p3 Bool)
(declare-const tk0 Bool) (declare-const tk1 Bool) (declare-const tk2 Bool) (declare-const tk3 Bool)
(declare-const rv0 Bool) (declare-const rv1 Bool) (declare-const rv2 Bool) (declare-const rv3 Bool)
(declare-const nx0 Bool) (declare-const nx1 Bool) (declare-const nx2 Bool) (declare-const nx3 Bool)
(declare-const ao0 Bool) (declare-const ao1 Bool) (declare-const ao2 Bool) (declare-const ao3 Bool)
(declare-const dc0 Bool) (declare-const dc1 Bool) (declare-const dc2 Bool) (declare-const dc3 Bool)

;; Initial state: fresh Waiting session, no active attempt, zero commits, not terminated.
(assert (= s0 WAITING))
(assert (not a0))
(assert (= c0 0))
(assert (not t0))

;; Safety violation predicate:
;; (1) more than one commit,
;; (2) commit after any terminating event (cancel/timeout/remove/rev/restart), or
;; (3) commit without SameVersion and with existing progress.
(define-fun violated () Bool
  (or
    (> c4 1)
    (and dc0 (or t0 (and (not (= v0 VERDICT_SAME)) p0)))
    (and dc1 (or t1 (and (not (= v1 VERDICT_SAME)) p1)))
    (and dc2 (or t2 (and (not (= v2 VERDICT_SAME)) p2)))
    (and dc3 (or t3 (and (not (= v3 VERDICT_SAME)) p3)))))

;; 1. Correct model: must be UNSAT.
(push)
(assert (step_rel s0 a0 c0 t0 e0 v0 p0 tk0 rv0 nx0 ao0 s1 a1 c1 t1 dc0 false false))
(assert (step_rel s1 a1 c1 t1 e1 v1 p1 tk1 rv1 nx1 ao1 s2 a2 c2 t2 dc1 false false))
(assert (step_rel s2 a2 c2 t2 e2 v2 p2 tk2 rv2 nx2 ao2 s3 a3 c3 t3 dc2 false false))
(assert (step_rel s3 a3 c3 t3 e3 v3 p3 tk3 rv3 nx3 ao3 s4 a4 c4 t4 dc3 false false))
(assert violated)
(echo "good-model-expect-unsat:")
(check-sat)
(pop)

;; 2. Broken variant A: allow commit after cancel (must be SAT).
(push)
(assert (step_rel s0 a0 c0 t0 e0 v0 p0 tk0 rv0 nx0 ao0 s1 a1 c1 t1 dc0 true false))
(assert (step_rel s1 a1 c1 t1 e1 v1 p1 tk1 rv1 nx1 ao1 s2 a2 c2 t2 dc1 true false))
(assert (step_rel s2 a2 c2 t2 e2 v2 p2 tk2 rv2 nx2 ao2 s3 a3 c3 t3 dc2 true false))
(assert (step_rel s3 a3 c3 t3 e3 v3 p3 tk3 rv3 nx3 ao3 s4 a4 c4 t4 dc3 true false))
(assert violated)
(echo "broken-commit-after-cancel-expect-sat:")
(check-sat)
(pop)

;; 3. Broken variant B: allow splice on Unknown with existing progress (must be SAT).
(push)
(assert (step_rel s0 a0 c0 t0 e0 v0 p0 tk0 rv0 nx0 ao0 s1 a1 c1 t1 dc0 false true))
(assert (step_rel s1 a1 c1 t1 e1 v1 p1 tk1 rv1 nx1 ao1 s2 a2 c2 t2 dc1 false true))
(assert (step_rel s2 a2 c2 t2 e2 v2 p2 tk2 rv2 nx2 ao2 s3 a3 c3 t3 dc2 false true))
(assert (step_rel s3 a3 c3 t3 e3 v3 p3 tk3 rv3 nx3 ao3 s4 a4 c4 t4 dc3 false true))
(assert violated)
(echo "broken-splice-unknown-expect-sat:")
(check-sat)
(pop)

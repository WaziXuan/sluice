; Run with z3 tracks.smt2. Expected: unsat, unsat, sat.
; IDs resolve uniquely inside an immutable catalog snapshot. The current
; snapshot and target variant are checked together before a plan is used.
; This model does not cover network races, hash collisions or persisted jobs.
(set-logic QF_LIA)
(declare-const master Int)
(declare-const revision Int)
(declare-const old-group Int)
(declare-const new-group Int)
(declare-const track-master Int)
(declare-const track-revision Int)
(declare-const track-group Int)
(declare-const track-id Int)
(declare-const kept-id Int)
(declare-const stale Bool)
(define-fun compatible ((group Int)) Bool
  (and (= master track-master) (= revision track-revision) (= group track-group)))

(push)
(assert (compatible old-group))
(assert (or (not (= master track-master)) (not (= old-group track-group))))
(check-sat)
(pop)

(push)
(assert (compatible old-group))
(assert (= stale (not (compatible new-group))))
(assert (=> (not stale) (= kept-id track-id)))
(assert (and (not stale) (or (not (compatible new-group)) (not (= kept-id track-id)))))
(check-sat)
(pop)

; Broken resolver trusts the position of a track and ignores catalog membership.
(push)
(assert (not stale))
(assert (and (not (= master track-master)) (not (= new-group track-group))))
(check-sat)
(pop)

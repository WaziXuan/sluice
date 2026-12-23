; Model one correlation inside its TTL and capacity window.
; One actor serializes reservation, task save and acknowledgment.
; Atomic replacement leaves the old or new document. Task ids are unique.
; Task deletion, index corruption, rollback writes and power loss are outside this model.
(set-logic QF_LIA)
(declare-const crash-point Int)
(assert (and (<= 0 crash-point) (<= crash-point 3)))
; 0: before either write, 1: reservation only, 2: both writes, 3: acknowledged.
(define-fun durable-task () Bool (>= crash-point 2))
(define-fun reservation () Bool (>= crash-point 1))
(define-fun acknowledged () Bool (= crash-point 3))
(define-fun replay () Bool (and reservation durable-task))
(define-fun tasks-after-retry () Int (+ (ite durable-task 1 0) (ite replay 0 1)))

(push)
(assert (or (not (= tasks-after-retry 1)) (and acknowledged (not durable-task))))
(check-sat) ; unsat
(pop)

(push)
; Broken: a reservation without a task incorrectly suppresses all retries.
(define-fun broken-task-count () Int (+ (ite durable-task 1 0) (ite reservation 0 1)))
(assert (= broken-task-count 0))
(check-sat) ; sat
(get-value (crash-point))
(pop)

; Both decoders accept the complete version-one base record. The new reader
; projects Normal when the optional tier is absent. The old reader projects
; base task data unchanged, including the checkpoint, and may drop the tier.
(declare-const base-task Int)
(declare-const checkpoint Int)
(declare-const has-priority Bool)
(define-fun projected-task () Int base-task)
(define-fun projected-checkpoint () Int checkpoint)
(define-fun new-tier () Int (ite has-priority 1 0))
(push)
(assert (not has-priority))
(assert (or (not (= new-tier 0)) (not (= projected-task base-task))))
(check-sat) ; unsat
(pop)
(push)
(assert has-priority)
(assert (or (not (= projected-task base-task)) (not (= projected-checkpoint checkpoint))))
(check-sat) ; unsat
(pop)

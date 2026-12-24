; Run with z3 extension/test/reload.smt2. Model one arbitrary tab and URL.
; A generation represents one page object. Only observed requests are modeled.
; "reload" is a new document. A page that only changes its own address ("moved")
; keeps its entries and its generation; its entries may be marked as old.
; Count is for the exact URL, not the filename or a guessed content identity.
; Serial writes are modeled in enqueue order. Dropping entries at the cap can
; only reduce their multiplicity. This is not a model of Chrome event delivery.
(set-logic QF_LIA)
(declare-const generation Int)
(declare-const origin Int)
(declare-const count Int)
(declare-const reload Bool)
(declare-const moved Bool)
(declare-const response Bool)
(declare-const inspection Bool)
(declare-const sameUrl Bool)
(declare-const evicted Bool)
(assert (and (>= origin 0) (<= origin generation)))
(assert (and (<= 0 count) (<= count 1)))
(assert (not (and reload (or response inspection))))
(assert (not (and response inspection)))
(assert (not (and moved (or reload response inspection))))
(define-fun fresh () Bool (= origin generation))
(define-fun insert () Bool (and response fresh sameUrl))
(define-fun applyInfo () Bool (and inspection fresh sameUrl (= count 1)))
; The new entry comes first, followed by all entries whose URL differs.
(define-fun nextCount () Int
  (ite reload 0 (ite insert 1 (ite evicted 0 count))))
(define-fun nextGeneration () Int (ite reload (+ generation 1) generation))
; Old code ignored status-only reloads. A fresh signed address then coexists
; with a retained address for the same resource.
(push)
(assert (and reload (= count 1)))
(declare-const urlChanged Bool)
(assert (not urlChanged))
(define-fun oldRetained () Int (ite urlChanged 0 count))
(assert (> (+ oldRetained 1) 1))
(check-sat) ; sat
(pop)
; Old arrival could await storage and enqueue AFTER a clear.
(push)
(declare-const arrived Int)
(declare-const cleared Int)
(declare-const queued Int)
(assert (and (< arrived cleared) (< cleared queued)))
(check-sat) ; sat
(assert (= queued arrived))
(check-sat) ; unsat
(pop)
; Base state is empty. Inductive step for any number of observed events.
(push)
(assert (or (< nextCount 0) (> nextCount 1)))
(check-sat) ; unsat
(pop)
(push)
(assert (and reload (or (not (= nextCount 0)) (<= nextGeneration generation))))
(check-sat) ; unsat
(pop)
(push)
(assert (and (< origin generation) (or (> nextCount count) applyInfo)))
(check-sat) ; unsat
(pop)
; Changing the address neither drops nor adds an entry.
(push)
(assert (and moved (not evicted) (or (not (= nextCount count)) (not (= nextGeneration generation)))))
(check-sat) ; unsat
(pop)
; A current response is not accidentally suppressed by the old generation.
(push)
(assert (and response fresh sameUrl (not (= nextCount 1))))
(check-sat) ; unsat
(pop)
; Model a concrete 3-slot transition with an empty sentinel (-1).
; Starting with distinct occupied keys, prepend k, compact survivors and cap.
(push)
(declare-const k Int)
(declare-const a Int)
(declare-const b Int)
(declare-const c Int)
(define-fun duplicate ((x Int) (y Int)) Bool (and (>= x 0) (= x y)))
(define-fun bad ((x Int) (y Int) (z Int)) Bool
  (or (duplicate x y) (duplicate x z) (duplicate y z)))
(assert (and (>= k 0) (>= a -1) (>= b -1) (>= c -1) (not (bad a b c))))
(assert (and (=> (= a -1) (= b -1)) (=> (= b -1) (= c -1))))
(define-fun second () Int (ite (= a k) b a))
(define-fun third () Int (ite (or (= a k) (= b k)) c b))
(assert (bad k second third))
(check-sat) ; unsat
(pop)

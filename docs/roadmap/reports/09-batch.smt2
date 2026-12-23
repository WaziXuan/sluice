; Two attempts after sanitisation in one stable destination. The transaction
; serializes check and reservation. Fold abstracts destination equivalence.
(set-logic QF_SLIA)
(define-fun fold ((name String)) String
  (ite (= name "Report.pdf") "report.pdf" name))
(declare-const first String)
(declare-const second String)
(assert (= first "Report.pdf"))
(assert (= second "report.pdf"))

(push)
(assert (distinct (fold first) (fold second))) ; both claims admitted
(assert (= (fold first) (fold second))) ; bad state
(check-sat) ; unsat
(pop)

(push)
(assert (distinct first second)) ; intentionally broken admission
(assert (= (fold first) (fold second)))
(check-sat) ; sat
(pop)

; Enqueue and key registration are one transaction. Same-key lookup is
; authoritative; a lost reply does not erase the record. A restart without
; the record is outside this model and must be treated as unknown.
(declare-const first-created Bool)
(declare-const second-created Bool)
(assert first-created)
(assert second-created) ; bad state

(push)
(assert (= second-created (not first-created)))
(check-sat) ; unsat
(pop)

(push)
(assert (= second-created true)) ; intentionally retry committed row
(check-sat) ; sat
(pop)

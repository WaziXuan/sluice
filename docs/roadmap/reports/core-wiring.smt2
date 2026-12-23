; One actor serializes session validation, policy and commit.
; Same-resource validators (or a selected-playlist fingerprint) are assumed
; to describe the served bytes. A later engine response is outside this model.
(set-logic QF_LIA)
(declare-const saved Bool)
(declare-const live Bool)
(declare-const scoped-resumable Bool)
(declare-const strong-version Bool)
(declare-const same-size Bool)
(declare-const baseline Int) ; 0 = decline, 1 = ask, 2 = direct
(declare-const site Int)
(assert (and (<= 0 baseline) (<= baseline 2) (<= 0 site) (<= site 2)))
(define-fun can-attach () Bool
  (and live (or (not saved) (and scoped-resumable strong-version))))
(define-fun broken-attach () Bool
  (and live (or (not saved) (and scoped-resumable same-size))))
(define-fun effective () Int (ite (< site baseline) site baseline))

; unsat: neither invalid probes nor weaker site modes can commit.
(push)
(assert (or (and can-attach saved (not (and live scoped-resumable strong-version)))
            (> effective baseline)))
(check-sat)
(pop)

; sat: treating a same-size result as strong identity admits the wrong version.
(push)
(assert (and broken-attach saved (not strong-version)))
(check-sat)
(pop)

; sat: replacing the capture decision with the site mode bypasses confirmation.
(push)
(assert (= baseline 1))
(assert (= site 2))
(assert (> site baseline))
(check-sat)
(pop)

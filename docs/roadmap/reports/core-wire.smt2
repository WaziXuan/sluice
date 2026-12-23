; Each step models one dispatch attempt for a fixed user intent. An accepted
; correlated command atomically creates and records its result in the actor.
; Ledger entries survive these steps. Expiry, removal and crash gaps are outside
; this model. The legacy decision is abstracted as whether it creates a task.
(set-logic QF_LIA)
(declare-const corr_first Bool)
(declare-const corr_retry Bool)
(declare-const first_delivered Bool)
(declare-const retry_delivered Bool)
(declare-const legacy_creates Bool)
(define-fun sent_correlated () Bool corr_first)
(define-fun recorded () Bool (and sent_correlated first_delivered))
(define-fun allow_retry () Bool (and sent_correlated corr_retry retry_delivered))
(define-fun creates_on_retry () Bool (and allow_retry (not recorded)))

; Correlated retry with a durable record or a missing feature cannot create a copy.
(push)
(assert (> (+ (ite recorded 1 0) (ite creates_on_retry 1 0)) 1))
(check-sat) ; unsat
(pop)

; A first attempt in legacy mode uses the same decision and is never
; reconciled by a later correlated retry, even if the feature appears.
(define-fun actual_legacy () Bool (and (not sent_correlated) first_delivered legacy_creates))
(push)
(assert (not corr_first))
(assert (or allow_retry (distinct actual_legacy (and first_delivered legacy_creates))))
(check-sat) ; unsat
(pop)

; Broken retry uses a fresh correlation, so the original record cannot match.
(push)
(assert recorded)
(assert allow_retry)
(assert (> (+ (ite recorded 1 0) (ite allow_retry 1 0)) 1))
(check-sat) ; sat
(pop)

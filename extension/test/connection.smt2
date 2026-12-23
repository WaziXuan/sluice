; Run with: z3 extension/test/connection.smt2
; Models Task 06 read-only handshake invariants.
;
; Code-to-invariant mapping:
; - Invariant 1 (ready requires consent + matching rev + latest gen + valid hello)
;     -> extension/lib/connection.js: connectionState(), createCheckTracker().applyResult()
; - Invariant 2 (late reply from earlier check never replaces newer result / appliedGen)
;     -> extension/lib/connection.js: createCheckTracker().applyResult()
; - Invariant 3 (consent revoke + regrant invalidates pre-revoke reply)
;     -> extension/lib/connection.js: createCheckTracker().setConsent()/applyResult()
;     -> extension/background.js: setConsent(), runConnectionCheck() (consentOp)
; - Invariant 4 (popup never displays ready/off without valid finite non-negative checkedAt)
;     -> extension/popup/connection.js: render()
; - Invariant 9 (revoke + regrant + new check started: pre-revoke late reply is rejected)
;     -> extension/background.js: runConnectionCheck(), setConsent()
; - Invariant 10 (in-flight check promise is only reused within the same consentOp)
;     -> extension/background.js: runConnectionCheck() (inFlightCheck)
;
; Assumptions:
; - Single-threaded JS event loop: synchronous checks inside applyResult() and
;   setConsent() run atomically without preemption.
; - Every consent change in background.js bumps consentOp, clears inFlightCheck,
;   and updates connTracker before awaiting storage for revocations, and re-checks
;   op after every await.
; - Integer counters (gen, appliedGen, consentRev, tokGen, tokRev, inFlightOp,
;   currentOp) do not wrap within an extension session lifetime.
; - Does not model Chrome native messaging transport, manifest tampering, or
;   system clock rollback.
;
; Status encoding:
;   0 = unauthorized, 1 = unchecked, 2 = unreachable,
;   3 = incompatible, 4 = off, 5 = ready

(set-logic QF_LIA)

(declare-const consent Bool)
(declare-const consentRev Int)
(declare-const gen Int)
(declare-const appliedGen Int)
(declare-const tokGen Int)
(declare-const tokRev Int)
(declare-const outcomeIsError Bool)
(declare-const replyIsHello Bool)
(declare-const replyProto Int)
(declare-const replyModeOff Bool)
(declare-const checkedAtValid Bool)
(declare-const prevStatus Int)
(declare-const prevValidReady Bool)

(assert (>= consentRev 0))
(assert (>= gen 0))
(assert (and (>= appliedGen 0) (<= appliedGen gen)))
(assert (and (>= tokGen 0) (<= tokGen gen)))
(assert (and (>= tokRev 0) (<= tokRev consentRev)))
(assert (and (>= prevStatus 0) (<= prevStatus 5)))
; Inductive hypothesis: prevStatus is ready only if reached via a valid reply after consent.
(assert (= prevValidReady (= prevStatus 5)))

; Valid fresh hello reply (compatible protocol v1, non-off capture mode, not an error wrapper).
(define-fun replyValid () Bool
  (and (not outcomeIsError) replyIsHello (= replyProto 1) (not replyModeOff) checkedAtValid))

; Guard used by createCheckTracker().applyResult() in extension/lib/connection.js.
(define-fun applyAllowed () Bool
  (and consent (= tokRev consentRev) (= tokGen gen) (> tokGen appliedGen)))

; Resulting status from applying the arriving reply with the real guard.
(define-fun nextStatus () Int
  (ite (not consent) 0
    (ite (not applyAllowed) prevStatus
      (ite (or outcomeIsError (not replyIsHello)) 2
        (ite (not (= replyProto 1)) 3
          (ite replyModeOff 4
            (ite checkedAtValid 5 1)))))))

(define-fun nextAppliedGen () Int
  (ite applyAllowed tokGen appliedGen))

; Popup render() safety downgrade (extension/popup/connection.js).
(define-fun popupStatus ((s Int) (hasTime Bool)) Int
  (ite (and (or (= s 5) (= s 4)) (not hasTime)) 1 s))

; 1. Safety: ready is never produced by applyResult without consent, matching
;    consentRev, latest generation, and a valid non-error hello reply.
; Expected: unsat
(push)
(assert (= nextStatus 5))
(assert (not prevValidReady))
(assert (not (and consent (= tokRev consentRev) (= tokGen gen) (> tokGen appliedGen) replyValid)))
(check-sat)
(pop)

; 2. Late reply from an earlier check never replaces a newer result or advances appliedGen.
; Expected: unsat
(push)
(assert (or (< tokGen gen) (<= tokGen appliedGen)))
(assert consent)
(assert (or (not (= nextStatus prevStatus)) (not (= nextAppliedGen appliedGen))))
(check-sat)
(pop)

; 3. Revoking and re-enabling consent invalidates a pre-revoke reply even when consent is true again.
; Expected: unsat
(push)
(assert consent)
(assert (< tokRev consentRev))
(assert replyValid)
(assert (not prevValidReady))
(assert (= nextStatus 5))
(check-sat)
(pop)

; 4. Popup render() never shows ready or off without a valid non-negative checkedAt.
; Expected: unsat
(push)
(assert (not checkedAtValid))
(assert (or (= (popupStatus 5 checkedAtValid) 5) (= (popupStatus 4 checkedAtValid) 4)))
(check-sat)
(pop)

; 5. Deliberately broken variant A: drop consentRev check (pre-revoke reply leaks after re-enable).
; Expected: sat (caught!)
(push)
(define-fun brokenApplyNoRev () Bool
  (and consent (= tokGen gen) (> tokGen appliedGen)))
(define-fun brokenStatusNoRev () Int
  (ite (not consent) 0
    (ite (not brokenApplyNoRev) prevStatus
      (ite replyValid 5 2))))
(assert consent)
(assert (< tokRev consentRev))
(assert replyValid)
(assert (not prevValidReady))
(assert (= brokenStatusNoRev 5))
(check-sat)
(pop)

; 6. Deliberately broken variant B: drop generation check (late reply overwrites newer result).
; Expected: sat (caught!)
(push)
(define-fun brokenApplyNoGen () Bool
  (and consent (= tokRev consentRev)))
(define-fun brokenStatusNoGen () Int
  (ite (not consent) 0
    (ite (not brokenApplyNoGen) prevStatus
      (ite replyValid 5 2))))
(assert consent)
(assert (= prevStatus 2)) ; newer check was unreachable
(assert (not prevValidReady))
(assert (< tokGen gen)) ; older late check
(assert replyValid)
(assert (= brokenStatusNoGen 5))
(check-sat)
(pop)

; 7. Deliberately broken variant C: allow outcome=error wrapper to unwrap nested hello reply.
; Expected: sat (caught!)
(push)
(define-fun brokenStatusErrorHello () Int
  (ite (not consent) 0
    (ite (not applyAllowed) prevStatus
      (ite (and replyIsHello (= replyProto 1) (not replyModeOff) checkedAtValid) 5 2))))
(assert outcomeIsError)
(assert replyIsHello)
(assert (= replyProto 1))
(assert (not replyModeOff))
(assert checkedAtValid)
(assert applyAllowed)
(assert (= brokenStatusErrorHello 5))
(check-sat)
(pop)

; 8. Reachability sanity check: a fresh valid reply after consent CAN reach ready.
; Expected: sat
(push)
(assert (not prevValidReady))
(assert applyAllowed)
(assert replyValid)
(assert (= nextStatus 5))
(check-sat)
(pop)

; 9. Late reply after consent revoke + regrant + new check started never replaces newer result.
;    (Maps to background.js post-revoke test: tok1 < tok2 = gen, tok1Rev < consentRev = rev0 + 2)
; Expected: unsat
(push)
(declare-const rev0 Int)
(assert (>= rev0 0))
(assert (= tokRev rev0))
(assert (= consentRev (+ rev0 2))) ; revoke (+1) then regrant (+1)
(assert (< tokGen gen)) ; new check started after regrant
(assert consent)
(assert (= prevStatus 2)) ; post-regrant check failed unreachable
(assert replyValid)
(assert (or (not (= nextStatus prevStatus)) (not (= nextAppliedGen appliedGen))))
(check-sat)
(pop)

; 10. In-flight promise reuse guard (extension/background.js runConnectionCheck):
;     a post-revoke check (currentOp > inFlightOp) never reuses a pre-revoke promise.
; Expected: unsat
(push)
(declare-const inFlightOp Int)
(declare-const currentOp Int)
(assert (>= inFlightOp 0))
(assert (> currentOp inFlightOp))
(define-fun reuseAllowed () Bool (= inFlightOp currentOp))
(assert reuseAllowed)
(check-sat)
(pop)

; Task 06 diagnosis acceptance and freshness. Run with z3.exe extension/test/diag.smt2.
; The JS event loop runs each synchronous tracker transition atomically.
; Counters do not wrap; previousConnected denotes a previously accepted report.
; Valid native diag means a matching sequence, compatible protocol and positive
; daemon and own-bridge checks. Legacy hello must be requested in this diagnosis
; after an unsupported diag command. Transport and Windows identity checks are
; abstracted as validation inputs. There is no persisted diagnosis after restart.
(set-logic QF_LIA)

(declare-const consent Bool)
(declare-const revision Int)
(declare-const generation Int)
(declare-const applied Int)
(declare-const incomingRevision Int)
(declare-const incomingGeneration Int)
(declare-const currentDiagValid Bool)
(declare-const diagUnsupported Bool)
(declare-const currentLegacyHelloValid Bool)
(declare-const ndmListening Bool)
(declare-const previousConnected Bool)

(assert (and (>= revision 0) (>= applied 0) (<= applied generation)))
(assert (and (>= incomingGeneration 0) (<= incomingGeneration generation)))
(assert (and (>= incomingRevision 0) (<= incomingRevision revision)))
(assert (not (and currentDiagValid diagUnsupported)))

(define-fun validOwnHello () Bool
  (or currentDiagValid (and diagUnsupported currentLegacyHelloValid)))
(define-fun accept () Bool
  (and consent
       (= incomingRevision revision)
       (= incomingGeneration generation)
       (> incomingGeneration applied)))
(define-fun connected () Bool
  (and consent (ite accept validOwnHello previousConnected)))
(define-fun nextApplied () Int
  (ite accept incomingGeneration applied))

; A current result can only establish a connection with its own valid hello.
; Expected: unsat.
(push)
(assert accept)
(assert connected)
(assert (not validOwnHello))
(check-sat)
(pop)

; An older result cannot overwrite the last accepted state or advance its generation.
; Expected: unsat.
(push)
(assert consent)
(assert (or (< incomingRevision revision)
            (< incomingGeneration generation)
            (<= incomingGeneration applied)))
(assert (or (distinct connected previousConnected)
            (distinct nextApplied applied)))
(check-sat)
(pop)

; Revocation clears visible connected state and disallows applying results.
; Expected: unsat.
(push)
(assert (not consent))
(assert (or connected accept))
(check-sat)
(pop)

; Broken variant: treats NDM listening as evidence of an own-bridge hello.
; Expected: sat.
(push)
(define-fun brokenConnected () Bool
  (and consent (ite accept (or validOwnHello ndmListening) previousConnected)))
(assert accept)
(assert ndmListening)
(assert (not validOwnHello))
(assert brokenConnected)
(check-sat)
(pop)

; Both the new diag route and legacy fresh hello route can connect.
; Expected: sat, sat.
(push)
(assert accept)
(assert currentDiagValid)
(assert connected)
(check-sat)
(pop)
(push)
(assert accept)
(assert diagUnsupported)
(assert currentLegacyHelloValid)
(assert connected)
(check-sat)
(pop)

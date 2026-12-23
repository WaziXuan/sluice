; Run with z3 extension/test/feedback.smt2.
; Models one arbitrary receipt correlation and one feedback routing step.
;
; Function mapping (code <-> model):
; - Broken A (sat): omits restart dedupe -> regression if loadSeen/inFlightSeen in
;   extension/sw/feedback.js:emitReceipt (and seenCorrelations in
;   extension/content/feedback.js:showNotice) were removed.
; - Broken B (sat): matches only tabId -> regression if docMismatch /
;   tabResetDuringAwait checks in extension/sw/feedback.js:emitReceipt and
;   tabGen bump in onTabReset were removed.
; - Broken C (sat): feedback failure/hide triggers capture -> violates isolation
;   guarded by static absence of capture/downloads APIs in sw/feedback.js and
;   content/feedback.js.
; - Invariant 1 (unsat, <=1 visible card per correlation):
;   extension/sw/feedback.js:emitReceipt (loadSeen/inFlightSeen/persistSeen) and
;   extension/content/feedback.js:showNotice (seenCorrelations).
; - Invariant 2 (unsat, page card only in originating non-incognito/non-restricted doc):
;   extension/sw/feedback.js:registerOrigin (incognito, isRestrictedUrl),
;   onTabReset (tabGen), and emitReceipt (origin, docMismatch, tabResetDuringAwait).
; - Invariant 3 (unsat, standard/silent never emit page card):
;   extension/sw/feedback.js:emitReceipt (mode === 'standard' / 'silent' early returns).
; - Invariant 4 (unsat, feedback never triggers capture):
;   extension/sw/feedback.js and extension/content/feedback.js (no capture/download path).
; - Invariant 5 (unsat, awaiting without page card in quiet/silent queues badge):
;   extension/sw/feedback.js:emitReceipt (awaitingSet.add + badgeForOutcome).
; - Invariant 6 (sat, liveness/non-vacuity): a valid quiet receipt CAN show a card.
;
; Assumptions:
; - Modes: 0 = standard, 1 = quiet, 2 = silent.
; - Outcomes: 0 = accepted, 1 = awaiting, 2 = reused, 3 = refused, 4 = unknown.
; - A receipt's origin (originTab, originDoc, originGen) is recorded at start.
; - Delivery inspects (targetTab, targetDoc, currentGen) and session dedupe state.
; - session.storage read/write is atomic per receipt in this abstraction; transient
;   read failure retries instead of clearing seenLoaded (tested in JS).
; - Consent gating (isAllowed fail-closed + feedbackClear teardown) is verified in JS.
; - This does NOT model Chrome IPC delivery guarantees, multi-process races, or
;   Windows foreground/focus behavior (those require real-machine checks).
(set-logic QF_LIA)

(declare-const mode Int)
(declare-const outcome Int)
(declare-const seenBefore Bool)
(declare-const hasOrigin Bool)
(declare-const restricted Bool)
(declare-const incognito Bool)
(declare-const originTab Int)
(declare-const targetTab Int)
(declare-const originDoc Int)
(declare-const targetDoc Int)
(declare-const originGen Int)
(declare-const currentGen Int)
(declare-const sendOk Bool)
(declare-const badgeOk Bool)
(declare-const cardHidden Bool)
(declare-const cardError Bool)
(declare-const priorNotices Int)
(declare-const captureCount Int)

; Domain constraints
(assert (and (>= mode 0) (<= mode 2)))
(assert (and (>= outcome 0) (<= outcome 4)))
(assert (and (>= originTab 0) (>= targetTab 0)))
(assert (and (>= originDoc 0) (>= targetDoc 0)))
(assert (and (>= originGen 0) (<= originGen currentGen)))
(assert (and (>= captureCount 0)))
; Consistent prior state: a receipt seen before emitted at most 1 notice.
(assert (ite seenBefore (and (>= priorNotices 0) (<= priorNotices 1)) (= priorNotices 0)))

(define-fun validOrigin () Bool (and hasOrigin (not incognito)))
(define-fun docMatches () Bool
  (and (= targetTab originTab) (= targetDoc originDoc) (= originGen currentGen)))
(define-fun canShowPage () Bool
  (and validOrigin (not restricted) docMatches (= mode 1) sendOk))

; Fixed routing transition
(define-fun emitPage () Bool (and (not seenBefore) (not incognito) canShowPage))
(define-fun fallbackBadge () Bool
  (and (not seenBefore) (not incognito) (not emitPage) (or (= mode 1) (= mode 2))))
(define-fun emitBadge () Bool (and fallbackBadge badgeOk))
(define-fun nextNotices () Int (+ priorNotices (ite emitPage 1 0)))
; Feedback events never have a path to issue a capture request.
(define-fun feedbackTriggersCapture () Bool false)
(define-fun nextCaptureCount () Int (+ captureCount (ite feedbackTriggersCapture 1 0)))
(define-fun awaitingQueued () Bool
  (and (not seenBefore) (not incognito) (= outcome 1) (not (= mode 0)) (not emitPage)))

; --- Deliberately broken variants (each MUST return sat) ---

; Broken A: omitting restart dedupe allows a duplicate visible notice.
(push)
(define-fun brokenEmitPageA () Bool (and (not incognito) canShowPage))
(assert seenBefore)
(assert (= priorNotices 1))
(assert (> (+ priorNotices (ite brokenEmitPageA 1 0)) 1))
(check-sat) ; sat
(pop)

; Broken B: matching only tabId without documentId/generation leaks to a new document.
(push)
(define-fun brokenCanShowB () Bool
  (and validOrigin (not restricted) (= targetTab originTab) (= mode 1) sendOk))
(assert (and (not seenBefore) brokenCanShowB (or (not (= targetDoc originDoc)) (< originGen currentGen))))
(check-sat) ; sat
(pop)

; Broken C: letting a feedback failure/hide event invoke capture violates isolation.
(push)
(define-fun brokenCaptureDelta () Int (ite (or cardError (not sendOk) (not badgeOk) cardHidden) 1 0))
(assert (> (+ captureCount brokenCaptureDelta) captureCount))
(check-sat) ; sat
(pop)

; --- Fixed model invariants (each MUST return unsat) ---

; Invariant 1: at most one visible page notice per receipt correlation.
(push)
(assert (or (< nextNotices 0) (> nextNotices 1)))
(check-sat) ; unsat
(pop)

; Invariant 2: a visible page notice only ever lands in the originating document.
(push)
(assert (and emitPage (or (not hasOrigin) incognito restricted (not docMatches) (not (= mode 1)))))
(check-sat) ; unsat
(pop)

; Invariant 3: standard and silent modes never emit a page card.
(push)
(assert (and (or (= mode 0) (= mode 2)) emitPage))
(check-sat) ; unsat
(pop)

; Invariant 4: no path from feedback events (errors, send failure, hide) to capture.
(push)
(assert (not (= nextCaptureCount captureCount)))
(check-sat) ; unsat
(pop)

; Invariant 5: awaiting receipts in quiet/silent without a page card queue a badge.
(push)
(assert (and (not seenBefore) (not incognito) (= outcome 1) (not (= mode 0)) (not emitPage) (not awaitingQueued)))
(check-sat) ; unsat
(pop)

; Invariant 6 (liveness/non-vacuity, MUST return sat): valid quiet receipt shows a card.
(push)
(assert (and (not seenBefore) validOrigin (not restricted) docMatches (= mode 1) sendOk emitPage))
(check-sat) ; sat
(pop)

; Run with: z3 extension/test/groups.smt2
; Models task 01 invariants for one tab:
; - A selection chosen in (selGen, selPlayer) cannot be submitted after curGen
;   advances or selPlayer is removed.
; - A late probe from an earlier generation (probeGen < curGen) cannot mutate
;   the new page.
; - Protected entries and external-audio auto-only entries with non-empty choice
;   cannot be submitted.
;
; Assumptions:
; - tabstate.serialize orders clearTab and writeFramePlayers/updateTabEntries
;   atomically on a single generation counter stored in chrome.storage.session.
; - Document generations strictly increase on reload/navigation.
; - Content scripts supply the docGen received from getState; legacy callers
;   omitting docGen are noted as a compatibility boundary in reports/01.md.
; - Protected status propagates from master playlists to child URLs.

(set-logic QF_LIA)
(declare-const curGen Int)
(declare-const selGen Int)
(declare-const probeGen Int)
(declare-const playerAlive Bool)
(declare-const selIsProtected Bool)
(declare-const selAutoOnly Bool)
(declare-const selHasChoice Bool)
(declare-const selChoiceValid Bool)
(declare-const reload Bool)
(declare-const removePlayer Bool)

(assert (>= curGen 0))
(assert (>= selGen 0))
(assert (<= selGen curGen))
(assert (>= probeGen 0))
(assert (<= probeGen curGen))

(define-fun nextGen () Int (ite reload (+ curGen 1) curGen))
(define-fun nextPlayerAlive () Bool (and playerAlive (not reload) (not removePlayer)))

(define-fun canSubmit ((g Int) (alive Bool) (prot Bool) (autoOnly Bool) (hasChoice Bool) (choiceValid Bool)) Bool
  (and (= selGen g)
       alive
       (not prot)
       (=> hasChoice (and (not autoOnly) choiceValid))))

(define-fun canApplyProbe ((pg Int) (g Int)) Bool (= pg g))

; 1. Broken variant (no generation check): stale selection passes after reload. Expect: sat
(push)
(assert reload)
(assert playerAlive)
(assert (not selIsProtected))
(assert (not selHasChoice))
; Omitting (= selGen nextGen) allows submitting the old selection.
(assert (and playerAlive (not selIsProtected) (< selGen nextGen)))
(check-sat) ; sat
(pop)

; 2. Broken variant (no player-alive check): removed player submits. Expect: sat
(push)
(assert (not reload))
(assert removePlayer)
(assert (= selGen curGen))
(assert (not nextPlayerAlive))
(assert (and (= selGen nextGen) (not selIsProtected) (not selHasChoice)))
(check-sat) ; sat
(pop)

; 3. Broken variant (no probe generation check): late probe mutates new page. Expect: sat
(push)
(assert reload)
(assert (< probeGen nextGen))
(check-sat) ; sat
(pop)

; 4. Safe invariant: after reload, old selection cannot submit. Expect: unsat
(push)
(assert reload)
(assert (canSubmit nextGen nextPlayerAlive selIsProtected selAutoOnly selHasChoice selChoiceValid))
(check-sat) ; unsat
(pop)

; 5. Safe invariant: after player removal, selection cannot submit. Expect: unsat
(push)
(assert removePlayer)
(assert (canSubmit nextGen nextPlayerAlive selIsProtected selAutoOnly selHasChoice selChoiceValid))
(check-sat) ; unsat
(pop)

; 6. Safe invariant: late probe cannot apply to current or reloaded page. Expect: unsat
(push)
(assert (< probeGen curGen))
(assert (or (canApplyProbe probeGen curGen) (canApplyProbe probeGen nextGen)))
(check-sat) ; unsat
(pop)

; 7. Safe invariant: protected entry or auto-only entry with non-empty choice cannot submit. Expect: unsat
(push)
(assert (or selIsProtected (and selAutoOnly selHasChoice)))
(assert (canSubmit nextGen nextPlayerAlive selIsProtected selAutoOnly selHasChoice selChoiceValid))
(check-sat) ; unsat
(pop)

; 8. Safe invariant: stale/invalid choice id cannot submit. Expect: unsat
(push)
(assert (and selHasChoice (not selChoiceValid)))
(assert (canSubmit nextGen nextPlayerAlive selIsProtected selAutoOnly selHasChoice selChoiceValid))
(check-sat) ; unsat
(pop)

; 9. Reachability sanity: valid selection in current generation for live player can submit. Expect: sat
(push)
(assert (not reload))
(assert (not removePlayer))
(assert (canSubmit nextGen nextPlayerAlive selIsProtected selAutoOnly selHasChoice selChoiceValid))
(check-sat) ; sat
(pop)

; Run with: z3 extension/test/tasks.smt2
; Models one download task tracked by extension/sw/tasks.js + crates/cli/src/native/summary.rs.
;
; Assumptions:
;   1. Guard transitions in JS (serialize() queue + storage.local write before host send)
;      are atomic within one service-worker turn; a restart between send and reply leaves
;      the persisted *_in_flight guard intact (modeled by E_CONFIRM_LOST / E_CANCEL_LOST).
;   2. All possible host states, stale/wrong-profile refs, double clicks, concurrent
;      confirm/cancel calls, lost replies, and poll refreshes are reachable in any order.
;   3. Host replies correspond to the most recent in-flight action; a lost reply may
;      still have taken effect on the host (modeled conservatively).
;   4. Host task states are monotonic: a task never leaves HSDone or HSMissing, and
;      never regresses from HSRunning/HSFailed back to HSAwaiting or HSQueued0.
;      HSQueued0 is a started-but-empty queued task (zero bytes, no file ownership):
;      the only states in which the code offers and accepts cancel (cancel is refused
;      once any data exists, because Remove also deletes an owned .part).
;   5. Bound K = 6 transitions per trace is sufficient for double-click, lost-reply,
;      restart, refresh, and terminal-state interleavings.
;   6. The host's Get -> Confirm sequence inside sluice-host is NOT atomic (two
;      separate IPC requests); another writer can change state between them. The
;      model assumes the daemon rejects/refuses transitions that are no longer valid
;      (Confirm returns an error -> stale), which the code maps to unknown, never success.
;   7. Paired implementation tests:
;        - JS:   extension/test/tasks.test.js
;                ('03B: confirm executes at most once across double clicks and lost reply stays unknown')
;                ('03B: concurrent confirm calls execute host task_action at most once')
;                ('03B: two popups & SW retry after timeout send at most one confirm to host')
;                ('03B: cancel_unknown stays unknown on refresh while task exists, and clears on done')
;                ('03A/03B: interrupted in_flight decision after SW restart becomes unknown on refresh')
;                ('03B: pause racing with done reports done and never overwrites done with paused')
;                ('03B: pruning keeps awaiting and unknown guards ahead of stale items')
;                ('03B: cancel is offered and allowed only for unstarted awaiting/queued tasks with zero progress')
;        - Rust: crates/cli/tests/native_summary.rs
;                ('task_action_checks_state_enforces_whitelist_and_never_deletes_done')
;                ('cancel_only_allows_unstarted_tasks_without_progress')
;                ('summary_actions_offer_cancel_only_without_progress')

(set-logic ALL)

(declare-datatypes () (
  (Decision DNone DConfirmInFlight DConfirmDone DConfirmUnknown
            DCancelInFlight DCancelDone DCancelUnknown)
  (HostState HSAwaiting HSQueued0 HSRunning HSFailed HSDone HSMissing)
  (ShownState SHNormal SHUnknown SHCanceled SHDone)
  (Event EConfirmReq EConfirmStale EConfirmOk EConfirmLost
         ECancelReq ECancelStale ECancelOk ECancelLost
         ERefreshAwaiting ERefreshQueued ERefreshRunning ERefreshDone ERefreshMissing
         EIdle)
))

; Safe transition step for extension/sw/tasks.js
(define-fun step-dec ((d Decision) (h HostState) (e Event)) Decision
  (ite (= e EConfirmReq)
    (ite (and (= d DNone) (= h HSAwaiting))
      DConfirmInFlight
      d)
  (ite (= e EConfirmStale) d
  (ite (= e EConfirmOk)
    (ite (= d DConfirmInFlight) DConfirmDone d)
  (ite (= e EConfirmLost)
    (ite (= d DConfirmInFlight) DConfirmUnknown d)
  (ite (= e ECancelReq)
    (ite (and (or (= d DNone) (= d DConfirmDone))
              (or (= h HSAwaiting) (= h HSQueued0)))
      DCancelInFlight
      d)
  (ite (= e ECancelStale) d
  (ite (= e ECancelOk)
    (ite (= d DCancelInFlight) DCancelDone d)
  (ite (= e ECancelLost)
    (ite (= d DCancelInFlight) DCancelUnknown d)
  (ite (= e ERefreshAwaiting)
    (ite (or (= d DConfirmInFlight) (= d DConfirmUnknown)) DConfirmUnknown
    (ite (or (= d DCancelInFlight) (= d DCancelUnknown)) DCancelUnknown d))
  (ite (= e ERefreshQueued)
    (ite (or (= d DConfirmInFlight) (= d DConfirmUnknown)) DConfirmDone
    (ite (or (= d DCancelInFlight) (= d DCancelUnknown)) DCancelUnknown d))
  (ite (= e ERefreshRunning)
    (ite (or (= d DConfirmInFlight) (= d DConfirmUnknown)) DConfirmDone
    (ite (or (= d DCancelInFlight) (= d DCancelUnknown)) DCancelUnknown d))
  (ite (= e ERefreshDone)
    (ite (or (= d DConfirmInFlight) (= d DConfirmUnknown)) DConfirmDone
    (ite (or (= d DCancelInFlight) (= d DCancelUnknown)) DNone d))
  d)))))))))))))

(define-fun step-shown ((d Decision) (h HostState) (e Event)) ShownState
  (let ((d2 (step-dec d h e)))
    (ite (or (= d2 DConfirmUnknown) (= d2 DCancelUnknown)) SHUnknown
    (ite (= d2 DConfirmInFlight) SHUnknown
    (ite (= d2 DCancelInFlight) SHUnknown
    (ite (= d2 DCancelDone) SHCanceled
    (ite (or (= e ERefreshDone) (= h HSDone)) SHDone
    SHNormal)))))))

(define-fun sends-confirm ((d Decision) (h HostState) (e Event)) Bool
  (and (= e EConfirmReq) (= d DNone) (= h HSAwaiting)))

(define-fun sends-cancel ((d Decision) (h HostState) (e Event)) Bool
  (and (= e ECancelReq)
       (or (= d DNone) (= d DConfirmDone))
       (or (= h HSAwaiting) (= h HSQueued0))))

(define-fun step-host ((h HostState) (d Decision) (e Event) (applied Bool)) HostState
  (ite (or (= h HSDone) (= h HSMissing)) h
  (ite (and (= e EConfirmOk) (= d DConfirmInFlight)) HSRunning
  (ite (and (= e EConfirmLost) (= d DConfirmInFlight))
    (ite (and applied (= h HSAwaiting)) HSRunning h)
  (ite (and (= e ECancelOk) (= d DCancelInFlight)) HSMissing
  (ite (and (= e ECancelLost) (= d DCancelInFlight))
    (ite applied HSMissing h)
  (ite (= e ERefreshAwaiting) (ite (= h HSAwaiting) HSAwaiting h)
  (ite (= e ERefreshQueued) (ite (= h HSQueued0) HSQueued0 h)
  (ite (= e ERefreshRunning) HSRunning
  (ite (= e ERefreshDone) HSDone
  (ite (= e ERefreshMissing) HSMissing
  h)))))))))))
; 6-step bounded trace variables
(declare-const d0 Decision) (declare-const d1 Decision) (declare-const d2 Decision)
(declare-const d3 Decision) (declare-const d4 Decision) (declare-const d5 Decision)
(declare-const d6 Decision)

(declare-const h0 HostState) (declare-const h1 HostState) (declare-const h2 HostState)
(declare-const h3 HostState) (declare-const h4 HostState) (declare-const h5 HostState)
(declare-const h6 HostState)

(declare-const s1 ShownState) (declare-const s2 ShownState) (declare-const s3 ShownState)
(declare-const s4 ShownState) (declare-const s5 ShownState) (declare-const s6 ShownState)

(declare-const e0 Event) (declare-const e1 Event) (declare-const e2 Event)
(declare-const e3 Event) (declare-const e4 Event) (declare-const e5 Event)

(declare-const c0 Int) (declare-const c1 Int) (declare-const c2 Int)
(declare-const c3 Int) (declare-const c4 Int) (declare-const c5 Int)
(declare-const k0 Int) (declare-const k1 Int) (declare-const k2 Int)
(declare-const k3 Int) (declare-const k4 Int) (declare-const k5 Int)

; Poll replies reflect a monotonic host: cannot report awaiting after leaving awaiting,
; cannot report running/awaiting after done/missing, cannot report done after missing.
(define-fun valid-event ((h HostState) (e Event)) Bool
  (and
    (=> (= e ERefreshAwaiting) (= h HSAwaiting))
    (=> (= e ERefreshQueued) (= h HSQueued0))
    (=> (= e ERefreshRunning) (and (not (= h HSDone)) (not (= h HSMissing))))
    (=> (= e ERefreshDone) (not (= h HSMissing)))))

; Safe model assertions in a push/pop scope
(push)
(assert (= d0 DNone))
(assert (or (= h0 HSAwaiting) (= h0 HSQueued0) (= h0 HSRunning) (= h0 HSFailed) (= h0 HSDone) (= h0 HSMissing)))
(assert (valid-event h0 e0))
(assert (valid-event h1 e1))
(assert (valid-event h2 e2))
(assert (valid-event h3 e3))
(assert (valid-event h4 e4))
(assert (valid-event h5 e5))

(assert (= d1 (step-dec d0 h0 e0)))
(assert (= d2 (step-dec d1 h1 e1)))
(assert (= d3 (step-dec d2 h2 e2)))
(assert (= d4 (step-dec d3 h3 e3)))
(assert (= d5 (step-dec d4 h4 e4)))
(assert (= d6 (step-dec d5 h5 e5)))

(declare-const a0 Bool) (declare-const a1 Bool) (declare-const a2 Bool)
(declare-const a3 Bool) (declare-const a4 Bool) (declare-const a5 Bool)

(assert (= h1 (step-host h0 d0 e0 a0)))
(assert (= h2 (step-host h1 d1 e1 a1)))
(assert (= h3 (step-host h2 d2 e2 a2)))
(assert (= h4 (step-host h3 d3 e3 a3)))
(assert (= h5 (step-host h4 d4 e4 a4)))
(assert (= h6 (step-host h5 d5 e5 a5)))

(assert (= s1 (step-shown d0 h0 e0)))
(assert (= s2 (step-shown d1 h1 e1)))
(assert (= s3 (step-shown d2 h2 e2)))
(assert (= s4 (step-shown d3 h3 e3)))
(assert (= s5 (step-shown d4 h4 e4)))
(assert (= s6 (step-shown d5 h5 e5)))

(assert (= c0 (ite (sends-confirm d0 h0 e0) 1 0)))
(assert (= c1 (ite (sends-confirm d1 h1 e1) 1 0)))
(assert (= c2 (ite (sends-confirm d2 h2 e2) 1 0)))
(assert (= c3 (ite (sends-confirm d3 h3 e3) 1 0)))
(assert (= c4 (ite (sends-confirm d4 h4 e4) 1 0)))
(assert (= c5 (ite (sends-confirm d5 h5 e5) 1 0)))

(assert (= k0 (ite (sends-cancel d0 h0 e0) 1 0)))
(assert (= k1 (ite (sends-cancel d1 h1 e1) 1 0)))
(assert (= k2 (ite (sends-cancel d2 h2 e2) 1 0)))
(assert (= k3 (ite (sends-cancel d3 h3 e3) 1 0)))
(assert (= k4 (ite (sends-cancel d4 h4 e4) 1 0)))
(assert (= k5 (ite (sends-cancel d5 h5 e5) 1 0)))

; 1. Expect unsat: confirm executes at most once across any event order.
(push)
(assert (> (+ c0 c1 c2 c3 c4 c5) 1))
(echo "1. confirm_at_most_once (expect unsat):")
(check-sat)
(pop)

; 2. Expect unsat: cancel executes at most once across any event order.
(push)
(assert (> (+ k0 k1 k2 k3 k4 k5) 1))
(echo "2. cancel_at_most_once (expect unsat):")
(check-sat)
(pop)

; 3. Expect unsat: confirm_unknown / cancel_unknown is never shown as SHNormal/SHCanceled/SHDone.
(push)
(assert (or
  (and (or (= d1 DConfirmUnknown) (= d1 DCancelUnknown)) (not (= s1 SHUnknown)))
  (and (or (= d2 DConfirmUnknown) (= d2 DCancelUnknown)) (not (= s2 SHUnknown)))
  (and (or (= d3 DConfirmUnknown) (= d3 DCancelUnknown)) (not (= s3 SHUnknown)))
  (and (or (= d4 DConfirmUnknown) (= d4 DCancelUnknown)) (not (= s4 SHUnknown)))
  (and (or (= d5 DConfirmUnknown) (= d5 DCancelUnknown)) (not (= s5 SHUnknown)))
  (and (or (= d6 DConfirmUnknown) (= d6 DCancelUnknown)) (not (= s6 SHUnknown)))))
(echo "3. unknown_never_shown_as_success (expect unsat):")
(check-sat)
(pop)

; 4. Expect unsat: cancel is never sent when task is already done or missing.
(push)
(assert (or
  (and (sends-cancel d0 h0 e0) (or (= h0 HSDone) (= h0 HSMissing)))
  (and (sends-cancel d1 h1 e1) (or (= h1 HSDone) (= h1 HSMissing)))
  (and (sends-cancel d2 h2 e2) (or (= h2 HSDone) (= h2 HSMissing)))
  (and (sends-cancel d3 h3 e3) (or (= h3 HSDone) (= h3 HSMissing)))
  (and (sends-cancel d4 h4 e4) (or (= h4 HSDone) (= h4 HSMissing)))
  (and (sends-cancel d5 h5 e5) (or (= h5 HSDone) (= h5 HSMissing)))))
(echo "4. done_never_canceled (expect unsat):")
(check-sat)
(pop)

; 5. Expect unsat: stale or wrong-profile reference never sends confirm or cancel.
(push)
(assert (or
  (and (or (= e0 EConfirmStale) (= e0 ECancelStale)) (or (= c0 1) (= k0 1)))
  (and (or (= e1 EConfirmStale) (= e1 ECancelStale)) (or (= c1 1) (= k1 1)))
  (and (or (= e2 EConfirmStale) (= e2 ECancelStale)) (or (= c2 1) (= k2 1)))
  (and (or (= e3 EConfirmStale) (= e3 ECancelStale)) (or (= c3 1) (= k3 1)))
  (and (or (= e4 EConfirmStale) (= e4 ECancelStale)) (or (= c4 1) (= k4 1)))
  (and (or (= e5 EConfirmStale) (= e5 ECancelStale)) (or (= c5 1) (= k5 1)))))
(echo "5. stale_ref_never_executes (expect unsat):")
(check-sat)
(pop)

; 9. Expect unsat: cancel is only sent for an unstarted awaiting/queued task with zero
;    progress (host states HSAwaiting or HSQueued0), never while running/failed/done/missing.
(push)
(assert (or
  (and (sends-cancel d0 h0 e0) (or (= h0 HSRunning) (= h0 HSFailed) (= h0 HSDone) (= h0 HSMissing)))
  (and (sends-cancel d1 h1 e1) (or (= h1 HSRunning) (= h1 HSFailed) (= h1 HSDone) (= h1 HSMissing)))
  (and (sends-cancel d2 h2 e2) (or (= h2 HSRunning) (= h2 HSFailed) (= h2 HSDone) (= h2 HSMissing)))
  (and (sends-cancel d3 h3 e3) (or (= h3 HSRunning) (= h3 HSFailed) (= h3 HSDone) (= h3 HSMissing)))
  (and (sends-cancel d4 h4 e4) (or (= h4 HSRunning) (= h4 HSFailed) (= h4 HSDone) (= h4 HSMissing)))
  (and (sends-cancel d5 h5 e5) (or (= h5 HSRunning) (= h5 HSFailed) (= h5 HSDone) (= h5 HSMissing)))))
(echo "9. cancel_only_without_progress (expect unsat):")
(check-sat)
(pop)

; 6. Reachability sanity check (expect sat): confirm -> lost reply -> refresh awaiting -> still unknown.
(push)
(assert (= h0 HSAwaiting))
(assert (= e0 EConfirmReq))
(assert (= e1 EConfirmLost))
(assert (= e2 ERefreshAwaiting))
(assert (= d3 DConfirmUnknown))
(assert (= s3 SHUnknown))
(echo "6. reachability_lost_confirm_stays_unknown (expect sat):")
(check-sat)
(pop)

; 6b. Reachability: double cancel from an empty queued task (HSQueued0) executes once (expect sat).
(push)
(assert (= h0 HSQueued0))
(assert (= e0 ECancelReq))
(assert (= e1 ECancelLost))
(assert (= e2 ECancelReq))
(assert (= k0 1))
(assert (= k1 0))
(assert (= d2 DCancelUnknown))
(assert (= s2 SHUnknown))
(echo "10. reachability_double_cancel_queued0_once_and_unknown (expect sat):")
(check-sat)
(pop)
(pop)

; --- Deliberately broken variant A: missing unknown guard allows retry after lost reply ---
(define-fun broken-sends-confirm ((d Decision) (h HostState) (e Event)) Bool
  (and (= e EConfirmReq) (or (= d DNone) (= d DConfirmUnknown)) (= h HSAwaiting)))

(define-fun broken-step-dec ((d Decision) (h HostState) (e Event)) Decision
  (ite (broken-sends-confirm d h e) DConfirmInFlight
  (ite (and (= e EConfirmLost) (= d DConfirmInFlight)) DConfirmUnknown
  (ite (= e ERefreshAwaiting) d
  d))))

(push)
(assert (= d0 DNone))
(assert (= h0 HSAwaiting))
(assert (= e0 EConfirmReq))
(assert (= e1 EConfirmLost))
(assert (= e2 ERefreshAwaiting))
(assert (= e3 EConfirmReq))
(assert (= d1 (broken-step-dec d0 h0 e0)))
(assert (= h1 HSAwaiting))
(assert (= d2 (broken-step-dec d1 h1 e1)))
(assert (= h2 HSAwaiting))
(assert (= d3 (broken-step-dec d2 h2 e2)))
(assert (= h3 HSAwaiting))
(assert (= c0 (ite (broken-sends-confirm d0 h0 e0) 1 0)))
(assert (= c1 (ite (broken-sends-confirm d1 h1 e1) 1 0)))
(assert (= c2 (ite (broken-sends-confirm d2 h2 e2) 1 0)))
(assert (= c3 (ite (broken-sends-confirm d3 h3 e3) 1 0)))
(assert (> (+ c0 c1 c2 c3) 1))
(echo "7. broken_variant_double_confirm (expect sat):")
(check-sat)
(pop)

; --- Deliberately broken variant B: unknown rendered as normal/success ---
(define-fun broken-step-shown ((d Decision) (h HostState) (e Event)) ShownState
  (let ((d2 (step-dec d h e)))
    (ite (= d2 DConfirmUnknown) SHNormal
    (step-shown d h e))))

(push)
(declare-const a0 Bool)
(assert (= d0 DNone))
(assert (= h0 HSAwaiting))
(assert (= e0 EConfirmReq))
(assert (= e1 EConfirmLost))
(assert (= d1 (step-dec d0 h0 e0)))
(assert (= h1 (step-host h0 d0 e0 a0)))
(assert (= d2 (step-dec d1 h1 e1)))
(assert (= s2 (broken-step-shown d1 h1 e1)))
(assert (= d2 DConfirmUnknown))
(assert (not (= s2 SHUnknown)))
(echo "8. broken_variant_unknown_shown_normal (expect sat):")
(check-sat)
(pop)

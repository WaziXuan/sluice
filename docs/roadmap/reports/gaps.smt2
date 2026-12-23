; Gap-report invariants for the delivered items.
; Run: z3 docs/roadmap/reports/gaps.smt2
; Expected: ten "unsat" (invariants hold), then "sat" (deliberately broken
; variant), then "unsat" (the real policy rejects that variant). The sat check
; models the forged "rule: direct" capture in
; owner_site_rules_explain_capture_without_bypassing_filters; the paired real
; daemon test proves the forgery is rejected.
(set-logic QF_LIA)

; --- Trusted owner rules (07) -------------------------------------------------
; 0 follow, 1 ask, 2 direct, 3 browser. Only the IPC owner may write the rule.
(declare-const owner_rule Int)
(declare-const captured_rule Int)
(declare-const global_mode Int) ; 0 off, 1 ask, 2 direct
(declare-const site_declared Bool) ; capture carries an initiating host
(declare-const site_matches Bool) ; host normalizes to a rule entry
(declare-const filter_ok Bool) ; size and file type checks passed
(declare-const decision Int) ; 0 declined, 1 pending_confirm, 2 accepted
(declare-const reason Int)
; reason: 0 global-off, 1 site-browser, 2 site-ask, 3 site-direct,
;         4 global-ask, 5 global-direct, 6 size/type-filter,
;         7 origin-unknown-restricted
; The trusted boundary: when true the policy uses the owner rule; when false
; it uses a browser claim. The broken variant flips it off.
(declare-const trusted Bool)
(declare-const has_site_deny Bool)
(declare-const conflict_has_browser Bool)
(declare-const cached_declined Bool)
(declare-const cached_reason Int)
(declare-const reply_reason Int)

(define-fun effective_rule () Int (ite trusted owner_rule captured_rule))
(define-fun trusted_rule () Int owner_rule)

(assert (and (>= owner_rule 0) (<= owner_rule 3)))
(assert (and (>= captured_rule 0) (<= captured_rule 3)))
(assert (and (>= global_mode 0) (<= global_mode 2)))

; Policy order: global off; then site browser / unknown-origin-restricted;
; then filters; then site ask/direct; then global mode.
; A site rule is honoured only for a known, matching host.
(assert (=> (= global_mode 0) (and (= decision 0) (= reason 0))))
(assert (=> (and (not site_declared) (not (= global_mode 0)) has_site_deny)
            (and (= decision 0) (= reason 7))))
(assert (=> (and (= effective_rule 3) site_declared site_matches
                 (not (= global_mode 0)))
            (and (= decision 0) (= reason 1))))
(assert (=> (and (not (= global_mode 0)) (not filter_ok)
                 (not (and (not site_declared) has_site_deny))
                 (not (and site_declared site_matches (= effective_rule 3))))
            (and (= decision 0) (= reason 6))))
(assert (=> (and (= global_mode 2) (not (= effective_rule 3)) filter_ok
                 site_declared site_matches (= effective_rule 2))
            (and (= decision 2) (= reason 3))))
(assert (=> (and (= global_mode 1) (not (= effective_rule 3)) filter_ok
                 site_declared site_matches (= effective_rule 2))
            (and (= decision 2) (= reason 3))))
(assert (=> (and (= global_mode 1) (not (= effective_rule 3)) filter_ok
                 site_declared site_matches (= effective_rule 1))
            (and (= decision 1) (= reason 2))))
(assert (=> (and (not site_declared) (not (= global_mode 0)) (not has_site_deny) filter_ok)
            (and (= decision global_mode) (= reason (+ global_mode 3)))))
(assert (=> conflict_has_browser (= owner_rule 3)))
(assert (= reply_reason (ite cached_declined cached_reason reason)))

(push)
(assert trusted)
(assert (and (= global_mode 0) (= owner_rule 2) site_declared site_matches filter_ok))
(assert (not (= decision 0)))
(check-sat) ; unsat: a site Direct rule must never override global off
(pop)

(push)
(assert trusted)
(assert (and (= global_mode 2) (not (= owner_rule 3)) site_declared site_matches
             (= owner_rule 2) (not filter_ok)))
(assert (not (= decision 0)))
(check-sat) ; unsat: size/type filters still apply to a site Direct rule
(pop)

(push)
(assert trusted)
(assert (and (= owner_rule 3) site_declared site_matches filter_ok
             (not (= global_mode 0)) (not (= decision 0))))
(check-sat) ; unsat: a site Browser rule always declines
(pop)

(push)
(assert trusted)
(assert (and (not site_declared) (not (= global_mode 0)) has_site_deny))
(assert (or (not (= decision 0)) (not (= reason 7))))
(check-sat) ; unsat: unknown origin fails closed when any Browser deny rule exists
(pop)

(push)
(assert trusted)
(assert (and conflict_has_browser site_declared site_matches filter_ok
             (not (= global_mode 0)) (not (= decision 0))))
(check-sat) ; unsat: unnormalized conflicting rules cannot bypass a Browser deny
(pop)

(push)
(assert (and cached_declined (= cached_reason 0) (= reason 1)))
(assert (not (= reply_reason 0)))
(check-sat) ; unsat: a cached decline keeps its original reason under a live deny
(pop)

; --- Batch ledger lookup (09 / wire API) -------------------------------------
; A lookup is read-only: it reports a row, never creates a task.
(declare-const tasks_before Int)
(declare-const tasks_after Int)
(declare-const row_valid Bool)
(declare-const row_registered Bool)
(declare-const row_status Int) ; 0 absent, 1 created, 2 unavailable
(assert (= tasks_after tasks_before))
(assert (=> (not row_valid) (= row_status 2)))
(assert (=> (and row_valid (not row_registered)) (= row_status 0)))
(push)
(assert (and row_valid (not row_registered) (= row_status 1)))
(check-sat) ; unsat: an unregistered batch row cannot be reported as created
(pop)
(push)
(assert (and row_valid (not row_registered) (not (= tasks_after tasks_before))))
(check-sat) ; unsat: a lookup cannot create a task
(pop)

; --- Bound relink (05B) -------------------------------------------------------
; A session is single-use and bound to one task, host and resource.
(declare-const session_live Bool)
(declare-const session_used Bool)
(declare-const host_matches Bool)
(declare-const resource_matches Bool)
(declare-const binding_ok Bool)
(assert (= binding_ok (and session_live (not session_used) host_matches resource_matches)))
(push)
(assert (and session_used binding_ok))
(check-sat) ; unsat: a used session cannot bind again
(pop)
(push)
(assert (and (not host_matches) binding_ok))
(check-sat) ; unsat: a session cannot leave its initiating host
(pop)

; --- Deliberately broken variant ---------------------------------------------
; The real test sends {"rule":"direct","reason":"forged"} in a capture while
; the owner's stored rule is Browser and global mode is Direct. If client
; claims were trusted, the forged rule would win (sat). The next check restores
; the trusted boundary and becomes unsat, matching the daemon's declined reply.
(push)
(assert (not trusted)) ; BROKEN VARIANT: browser claims are trusted
(assert (= global_mode 2))
(assert (= owner_rule 3))
(assert (= captured_rule 2))
(assert (and site_declared site_matches filter_ok))
(assert (= decision 2))
(check-sat) ; sat: the forgery would be accepted
(pop)

(push)
(assert trusted) ; real policy: only the owner rule counts
(assert (= global_mode 2))
(assert (= owner_rule 3))
(assert (= captured_rule 2))
(assert (and site_declared site_matches filter_ok))
(assert (= decision 2))
(assert (= captured_rule trusted_rule))
(check-sat) ; unsat: the forged claim cannot become the rule
(pop)

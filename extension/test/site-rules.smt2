; Run with: z3 extension/test/site-rules.smt2
; Models Task 07 site-rule monotonicity and temporary pause invariants.
;
; Code-to-invariant mapping:
; - Invariant 1 (unsat): extension/lib/sites.js buildSiteDecision,
;   extension/lib/capture.js autoDecision, crates/manager/src/site_policy.rs
;   decide — paired with JS tests 'decision truth table: monotonicity',
;   'decision truth table: autoDecision order (...)'
;   and Rust test 'site_policy_truth_table_is_monotone'.
; - Invariant 2 (unsat): pauseRemaining / pause_active — expired, corrupt
;   (>15 min), or large clock-rollback pauses never apply.
; - Invariant 3 (unsat): site rule 'browser' always leaves to Chrome (take=false).
; - Invariant 4 (unsat): without backend override support, site 'direct'/'ask'
;   never overrides global mode.
; - Invariant 5 (unsat): an unknown origin with any site deny rule goes to Chrome.
; - Broken variant A (sat): models a buggy decision order where site 'direct'
;   beats global 'off'; Z3 must produce a counterexample. Paired with JS test
;   'decision truth table: the same enumeration catches the broken variant'.
; - Broken variant B (sat): models an expired pause that still applies; paired
;   with the JS test '07 pause: absolute expiry, validated on every read'.
;
; Assumptions:
; - One atomic snapshot of (consent, safety, alt, global_mode, pause, host, rule).
; - Host is already normalized (exact match, no subdomain widening).
; - Wall clock now_ms is a positive integer in milliseconds.
; - Explicit manual actions (context menu / popup pick) are out of scope here;
;   this models the automatic capture paths (directClick and onCreated).

(set-logic QF_LIA)

(declare-const consent Bool)
(declare-const safety_blocked Bool)
(declare-const alt_held Bool)
(declare-const filter_blocked Bool)
(declare-const has_origin Bool)
(declare-const restrict_unknown Bool)
(declare-const overrides_supported Bool)

; GlobalMode: 0=ask, 1=direct, 2=off
(declare-const global_mode Int)
(assert (and (>= global_mode 0) (<= global_mode 2)))

; SiteRule: 0=follow, 1=browser, 2=ask, 3=direct
(declare-const site_rule Int)
(assert (and (>= site_rule 0) (<= site_rule 3)))

; Pause state (absolute expiry validated on every read)
(declare-const has_pause Bool)
(declare-const pause_until Int)
(declare-const pause_set_at Int)
(declare-const now_ms Int)
(assert (> now_ms 0))

(define-const PAUSE_DURATION_MS Int 900000)
(define-const CLOCK_SKEW_TOL_MS Int 5000)

(define-fun pause_active () Bool
  (and has_pause
       (> pause_until 0)
       (> pause_set_at 0)
       (> pause_until pause_set_at)
       (<= (- pause_until pause_set_at) PAUSE_DURATION_MS)
       (>= now_ms (- pause_set_at CLOCK_SKEW_TOL_MS))
       (< now_ms pause_until)))

; Monotone decision order: returns whether automatic capture takes the download.
(define-fun decide_take ((rule Int)) Bool
  (and consent
       (not safety_blocked)
       (not alt_held)
       (not (= global_mode 2))
       (not pause_active)
       (not (and (not has_origin) restrict_unknown))
       (not (and has_origin (= rule 1)))
       (not filter_blocked)))

; Effective mode: 0=ask, 1=direct, 2=off, 3=browser
(define-fun decide_mode ((rule Int)) Int
  (ite (not consent) 2
  (ite safety_blocked 3
  (ite alt_held 3
  (ite (= global_mode 2) 2
  (ite pause_active 3
  (ite (and (not has_origin) restrict_unknown) 3
  (ite (and has_origin (= rule 1)) 3
  (ite filter_blocked 3
  (ite (and has_origin overrides_supported (= rule 2)) 0
  (ite (and has_origin overrides_supported (= rule 3)) 1
       global_mode)))))))))))

; Rule source: 0=global, 1=site, 2=temporary-pause
(define-fun decide_source ((rule Int)) Int
  (ite (or (not consent) safety_blocked alt_held (= global_mode 2)) 0
  (ite pause_active 2
  (ite (and (not has_origin) restrict_unknown) 0
  (ite (and has_origin (= rule 1)) 1
  (ite filter_blocked 0
  (ite (and has_origin overrides_supported (or (= rule 2) (= rule 3))) 1
       0)))))))

; Invariant 1: Monotonicity — no site rule turns baseline do-not-take into take.
(push)
(assert (and (not (decide_take 0)) (decide_take site_rule)))
(echo "inv1_monotonicity (expect unsat):")
(check-sat)
(pop)

; Invariant 2: Expired, corrupt (>15 min), or large clock-rollback pause never applies.
(push)
(assert (or (>= now_ms pause_until)
            (< now_ms (- pause_set_at CLOCK_SKEW_TOL_MS))
            (> (- pause_until pause_set_at) PAUSE_DURATION_MS)))
(assert (or pause_active (= (decide_source site_rule) 2)))
(echo "inv2_pause_expiry_and_skew (expect unsat):")
(check-sat)
(pop)

; Invariant 3: Site 'browser' always declines.
(push)
(assert has_origin)
(assert (= site_rule 1))
(assert (decide_take site_rule))
(echo "inv3_site_browser_declines (expect unsat):")
(check-sat)
(pop)

; Invariant 4: Without backend override support, site 'direct'/'ask' never overrides global mode.
(push)
(assert (not overrides_supported))
(assert (decide_take site_rule))
(assert (not (= (decide_mode site_rule) global_mode)))
(echo "inv4_unsupported_override_no_effect (expect unsat):")
(check-sat)
(pop)

; Invariant 5: unknown origin with a site deny rule leaves to Chrome.
(push)
(assert (not has_origin))
(assert restrict_unknown)
(assert consent)
(assert (not safety_blocked))
(assert (not alt_held))
(assert (not (= global_mode 2)))
(assert (not pause_active))
(assert (not (= (decide_mode site_rule) 3)))
(echo "inv5_unknown_origin_restricted_goes_to_browser (expect unsat):")
(check-sat)
(pop)

; Broken variant B (must be caught): an expired pause still applies.
(define-fun broken_pause_active () Bool
  (and has_pause
       (> pause_until 0)
       (> pause_set_at 0)
       (> pause_until pause_set_at)
       (<= (- pause_until pause_set_at) PAUSE_DURATION_MS)))

(push)
(assert has_pause)
(assert (> pause_until pause_set_at))
(assert (<= (- pause_until pause_set_at) PAUSE_DURATION_MS))
(assert (>= now_ms pause_until))
(assert broken_pause_active)
(assert (not pause_active))
(echo "broken_expired_pause_still_applies (expect sat):")
(check-sat)
(pop)

; Broken variant (must be caught): site 'direct' wrongly beats global 'off'.
(define-fun broken_take ((rule Int)) Bool
  (and consent
       (not safety_blocked)
       (not alt_held)
       (or (and has_origin (= rule 3))
           (and (not (= global_mode 2))
                (not pause_active)
                (not (and (not has_origin) restrict_unknown))
                (not (and has_origin (= rule 1)))
                (not filter_blocked)))))

(push)
(assert (= global_mode 2))
(assert (= site_rule 3))
(assert has_origin)
(assert (not (decide_take 0)))
(assert (broken_take site_rule))
(echo "broken_site_direct_beats_global_off (expect sat):")
(check-sat)
(pop)

; Two serialized lookups of the same isolated-world ticket. A lookup consumes
; the ticket before browser I/O. Model only the site-browser fallback and
; assume Chrome emits byExtensionId for an accepted downloads.download call.
(declare-const plain_get Bool)
(declare-const still_allowed Bool)
(declare-const ticket_present Bool)
(declare-const first_lookup Bool)
(define-fun fallback_eligible () Bool (and plain_get still_allowed))
(define-fun replay_first () Bool (and first_lookup ticket_present fallback_eligible))
(define-fun ticket_after_first () Bool (and ticket_present (not first_lookup)))
(define-fun replay_second () Bool (and ticket_after_first fallback_eligible))
(define-fun recaptured ((started Bool) (extension_marked Bool)) Bool
  (and started (not extension_marked)))

(push)
(assert (or (and replay_first replay_second)
            (and replay_first (not fallback_eligible))
            (recaptured replay_first true)))
(echo "inv6_direct_browser_fallback (expect unsat):")
(check-sat)
(pop)

(push)
(assert replay_first)
(assert (recaptured replay_first false))
(echo "broken_missing_extension_marker (expect sat):")
(check-sat)
(pop)

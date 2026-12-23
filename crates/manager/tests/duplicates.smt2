;; Z3 formal model for Task 04 duplicate-identity decision table.
;; Maps directly to crates/manager/src/identity.rs::decide_duplicate
;; and crates/manager/tests/duplicates.rs.
;;
;; Assumptions:
;; 1. Actor executes commands serially; two intents are evaluated in order (i1 then i2).
;; 2. Unique final-name reservation (choose::unique_name + actor reserved_names) guarantees
;;    any newly created record receives a name distinct from existing active/completed records.
;; 3. Correlation cache is in-memory per daemon lifetime; strong validators (strong ETag,
;;    matching Last-Modified + size, or HLS playlist digest + variant + track) are modeled
;;    as abstract booleans proven by unit tests in identity.rs / duplicates.rs.
;; 4. Short 2-second CAPTURE_DEDUPE_WINDOW is separate and only applies to active/awaiting
;;    tasks when policy is Allow and intent is not SaveAnyway.
;;
;; Expected outputs (9 checks):
;;   1. unsat - Policy Decline never creates or swallows
;;   2. unsat - Same correlation id never yields two active records
;;   3. unsat - Strong match with active task never yields two active records
;;   4. unsat - Explicit SaveAnyway always yields exactly one new record with distinct name
;;   5. unsat - Weak evidence alone never swallows a click
;;   6. unsat - Completed file still present is never overwritten
;;   7. sat   - Broken A: weak evidence wrongly swallows click (must be caught)
;;   8. sat   - Broken B: policy checked after dedupe swallows declined click (must be caught)
;;   9. sat   - Reachability: SaveAnyway with existing active match produces 1 new distinct record

(define-fun decide_creates
  ((policy_allow Bool) (corr_hit Bool) (save_anyway Bool) (short_hit Bool)
   (strong_active Bool) (strong_paused Bool) (done_exists Bool)
   (done_missing Bool) (weak_only Bool)) Bool
  (ite (not policy_allow) false
    (ite corr_hit false
      (ite save_anyway true
        (ite short_hit false
          (ite strong_active false
            (ite strong_paused false
              (ite done_exists false
                (ite done_missing true
                  (ite weak_only true true))))))))))

(define-fun decide_swallows
  ((policy_allow Bool) (corr_hit Bool) (corr_was_declined Bool) (save_anyway Bool)
   (short_hit Bool) (strong_active Bool) (strong_paused Bool) (done_exists Bool)
   (done_missing Bool) (weak_only Bool)) Bool
  (ite (not policy_allow) false
    (ite corr_hit (not corr_was_declined)
      (ite save_anyway false
        (ite short_hit true
          (ite strong_active true
            (ite strong_paused false
              (ite done_exists false
                (ite done_missing false
                  (ite weak_only false false))))))))))

;; Broken A: weak evidence wrongly swallows click.
(define-fun broken_swallows_weak
  ((policy_allow Bool) (corr_hit Bool) (short_hit Bool) (strong_active Bool) (weak_only Bool)) Bool
  (ite (not policy_allow) false
    (ite corr_hit true
      (ite short_hit true
        (ite strong_active true
          (ite weak_only true false))))))

;; Broken B: dedupe checked before policy.
(define-fun broken_policy_after
  ((policy_allow Bool) (corr_hit Bool) (strong_active Bool)) Bool
  (ite corr_hit true
    (ite strong_active true
      (ite (not policy_allow) false false))))

(declare-const policy_allow Bool)
(declare-const corr_hit Bool)
(declare-const corr_was_declined Bool)
(declare-const save_anyway Bool)
(declare-const short_hit Bool)
(declare-const strong_active Bool)
(declare-const strong_paused Bool)
(declare-const done_exists Bool)
(declare-const done_missing Bool)
(declare-const weak_only Bool)
(declare-const name_distinct Bool)
(declare-const active_before Int)
(declare-const active_after Int)

;; Check 1: Policy Decline never creates or swallows.
(push)
(assert (not policy_allow))
(assert (or
  (decide_creates policy_allow corr_hit save_anyway short_hit strong_active strong_paused done_exists done_missing weak_only)
  (decide_swallows policy_allow corr_hit corr_was_declined save_anyway short_hit strong_active strong_paused done_exists done_missing weak_only)))
(check-sat)
(pop)

;; Check 2: Same command (corr_hit) never yields two active records.
(push)
(assert corr_hit)
(assert (<= active_before 1))
(assert (= active_after (+ active_before (ite (decide_creates policy_allow corr_hit save_anyway short_hit strong_active strong_paused done_exists done_missing weak_only) 1 0))))
(assert (> active_after 1))
(check-sat)
(pop)

;; Check 3: Strong active match (without SaveAnyway) never yields two active records.
(push)
(assert (= active_before 1))
(assert strong_active)
(assert (not save_anyway))
(assert (= active_after (+ active_before (ite (decide_creates policy_allow corr_hit save_anyway short_hit strong_active strong_paused done_exists done_missing weak_only) 1 0))))
(assert (> active_after 1))
(check-sat)
(pop)

;; Check 4: Explicit SaveAnyway (policy allow, new correlation) always creates exactly 1 distinct record.
(push)
(assert policy_allow)
(assert (not corr_hit))
(assert save_anyway)
(assert (= name_distinct (decide_creates policy_allow corr_hit save_anyway short_hit strong_active strong_paused done_exists done_missing weak_only)))
(assert (not (and
  (decide_creates policy_allow corr_hit save_anyway short_hit strong_active strong_paused done_exists done_missing weak_only)
  (not (decide_swallows policy_allow corr_hit corr_was_declined save_anyway short_hit strong_active strong_paused done_exists done_missing weak_only))
  name_distinct)))
(check-sat)
(pop)

;; Check 5: Weak evidence alone never swallows a click.
(push)
(assert (not corr_hit))
(assert (not short_hit))
(assert (not strong_active))
(assert weak_only)
(assert (decide_swallows policy_allow corr_hit corr_was_declined save_anyway short_hit strong_active strong_paused done_exists done_missing weak_only))
(check-sat)
(pop)

;; Check 6: Completed file still exists is never overwritten by a new automatic task.
(push)
(assert (not save_anyway))
(assert (not corr_hit))
(assert (not short_hit))
(assert (not strong_active))
(assert (not strong_paused))
(assert done_exists)
(assert (decide_creates policy_allow corr_hit save_anyway short_hit strong_active strong_paused done_exists done_missing weak_only))
(check-sat)
(pop)

;; Check 7 (Broken A): Weak evidence wrongly swallows click -> must be sat.
(push)
(assert policy_allow)
(assert (not corr_hit))
(assert (not short_hit))
(assert (not strong_active))
(assert weak_only)
(assert (broken_swallows_weak policy_allow corr_hit short_hit strong_active weak_only))
(check-sat)
(pop)

;; Check 8 (Broken B): Policy checked after dedupe swallows declined click -> must be sat.
(push)
(assert (not policy_allow))
(assert strong_active)
(assert (broken_policy_after policy_allow corr_hit strong_active))
(check-sat)
(pop)

;; Check 9 (Reachability): SaveAnyway with active strong match creates 1 new record with distinct name.
(push)
(assert policy_allow)
(assert (not corr_hit))
(assert save_anyway)
(assert strong_active)
(assert (= active_before 1))
(assert name_distinct)
(assert (= active_after (+ active_before (ite (decide_creates policy_allow corr_hit save_anyway short_hit strong_active strong_paused done_exists done_missing weak_only) 1 0))))
(assert (= active_after 2))
(check-sat)
(pop)

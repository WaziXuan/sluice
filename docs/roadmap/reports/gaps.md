# Gap round: owner rules, batch ledger, bound relink, report rows

Worker: w1 (`roadmap/v1`). Base: `roadmap/core`. Every command ran offline with
`CARGO_BUILD_JOBS=2` and `SLUICE_NO_AUTOSTART=1`. Daemon tests use a fresh
temporary `SLUICE_HOME`, a random `SLUICE_PIPE`, `--no-tray --no-window`, loopback
only, and never port 10007. No user Chrome, window, process, registry, download
manager or network resource was touched. No dependency, permission, root
`Cargo.toml` or `Cargo.lock` changed. New fields keep serde defaults and old
extensions, daemons and store files remain compatible.

## Commits

- `50f55db` Add failing test for owner site rules
- `d2a7376` Add failing tests for batch IPC and bound relink
- `98a137b` Add failing test for declined bound browser clicks
- `385cde9` Implement owner site rules, batch ledger lookup and bound relink handling
- `37adb9c` Add failing tests for gap report rows
- `f9f4f37` Verify gap report rows against the real daemon
- `ef168ff` Add gap report and Z3 invariants
- `529ac64` Add failing tests for round 2 hostile review and wire upgrades
- `99a6713` Fix declined correlation reasons, unnormalized site rules and closed-tab relinks
- `69d4c1d` Add failing test for cached decline reason under live deny
- Round 3 fix: preserve cached declined correlation reason on Step 1 live-deny replay, update `gaps.smt2` and `gaps.md`

## Items (from -> to)

| ID | From | To | Test name | Exact command | Result |
| --- | --- | --- | --- | --- | --- |
| 05B bound relink | O/M: no session round-trip; Chrome kept the file | V: extension forwards `AwaitingLink.session` and clears binding on tab close; manager checks task, host, scheme/port/path resource, single use; stale session dies with its daemon | `05B forwards a bound session and leaves a definitively declined click to Chrome once`, `05B clears a bound relink when its owning tab closes`, `bound_browser_relink_rejects_forgery_and_survives_only_in_its_daemon_session`, `bound_relink_blocks_scheme_change_forged_site_and_secret_leaks` | `node --test extension/test/*.test.js`; `SLUICE_TEST_BIN=./target/debug node --test extension/test/sites-bg.test.js`; `cargo test --offline -p sluice-daemon --test daemon_e2e` | 269/269; 18/18; 31/31 |
| 07 site rules | O: no trusted rule input; no decision reason | V: owner-only `capture_site_rules` via IPC, `rules` feature in hello, optional `CaptureResult.reason`, whitelist in extension, unnormalized stored rules fail closed (`Browser` > `Ask` > `Direct`), cached declined correlations keep original reason even under a different live deny | `owner_site_rules_explain_capture_without_bypassing_filters`, `site_rules_reject_bad_hosts_and_keep_previous_rules`, `unnormalized_stored_site_rules_cannot_bypass_browser_deny`, `declined_correlation_keeps_its_reason_after_policy_opens`, `legacy_client_without_site_and_old_settings_round_trip`, `07: a download whose tab already shows the file host still uses the page that linked it` | `cargo test --offline -p sluice-daemon --test daemon_e2e`; `node --test extension/test/*.test.js` | 31/31; 269/269 |
| 05/09 batch ledger | L/M: no wire query, restart untested | V: `lookup_batch_row` IPC command, `batch_ledger` hello feature, no native-bridge exposure, restart/mid-batch/corruption-safe result | `batch_ledger_query_survives_daemon_restart`, `batch_ledger_query_rejects_forged_input_and_never_creates_a_task`, `batch_ledger_survives_mid_batch_restart_and_corruption_without_creating_tasks`, `native_host_blocks_owner_commands_and_hides_batch_ledger_feature` | `cargo test --offline -p sluice-daemon --test daemon_e2e`; `cargo test --offline -p sluice-cli --test host` | 31/31; 14/14 |
| 05A relink with progress | V/M: manager handoff simulated | V: real daemon, checkpoint, 410 old link, byte-exact resume, bounded re-download | `http_relink_keeps_partial_progress_and_finishes_byte_exact` | `cargo test --offline -p sluice-daemon --test daemon_e2e` | 31/31 |
| 08D priority | M: scheduler sequence simulated | V: real daemon with `max_active=1`; priority waiter takes the freed slot before a normal waiter and manual pause persists | `priority_waiting_task_starts_before_normal_waiter_after_slot_frees`, `correlation_and_queue_priority_survive_a_daemon_restart`, `real_daemon_priority_finishes_byte_exact_and_keeps_manual_pause_across_restart` | `cargo test --offline -p sluice-daemon --test daemon_e2e` | 31/31 |
| Z3 invariants | M: no model for these gaps | V: ten invariants `unsat` (including unknown-origin deny, unnormalized conflict, and cached decline reason), one deliberately broken forged-rule variant `sat`, repaired policy `unsat` | `gaps.smt2`, paired with `owner_site_rules_explain_capture_without_bypassing_filters`, `legacy_client_without_site_and_old_settings_round_trip`, `unnormalized_stored_site_rules_cannot_bypass_browser_deny`, `declined_correlation_keeps_its_reason_after_policy_opens` | `z3 docs/roadmap/reports/gaps.smt2` | unsat x10, sat, unsat |

`V` here means verified locally by the named command. The extension tests use
the fake Chrome harness; when `SLUICE_TEST_BIN` is set they drive the real
`sluice.exe` and `sluice-host.exe` over stdio. No claim about real Chrome or
real Windows shell behaviour is made.

## Hostile review

- Forged `rule` and `reason` fields in a capture are ignored; the manager
  re-derives the rule from owner settings. The broken Z3 variant shows the
  failure that would occur if this were not true; the daemon test rejects it.
- Duplicate or invalid site hosts are rejected with `InvalidInput` and the
  previous rules stay in force. An omitted rule map preserves them; an empty
  map clears them.
- Invalid batch strings and row 0 are rejected. A query for an unknown batch
  reports `absent`, creates no task, and fabricates no history.
- Relink refuses while the previous run or probe is active; the first version
  of `http_relink_keeps_partial_progress_and_finishes_byte_exact` failed with
  `无法更换链接：请等待之前的下载或链接检查停止` (commit `37adb9c`). The test
  was corrected to wait for the guard to release; no production guard was
  weakened.
- A used relink session, a different host, a different resource or a session
  from a previous daemon is declined.
- Task views and logs keep query parts and secrets out; the relink test checks
  the view URL and the byte-exact output file.
- Round 3 audit of `529ac64`/`99a6713` kept `actor.rs`, `persist.rs`,
  `capture.rs::lookup_site_rule`, and `background.js` `tabs.onRemoved` (all
  backed by failing tests). Found and fixed a Step 1 bug in `commands.rs`:
  replaying a cached declined correlation while a different live decline rule
  was active returned the new live reason instead of the cached reason. Also
  replaced dead lines in `daemon_e2e.rs` (`other_path` assertion, removed
  unused `Batch::new`) and strengthened the priority slot-handoff assertion.

## Shared-file edits

- `crates/core/src/protocol.rs`, `crates/core/src/types.rs`: compatible new
  commands/replies, capture reason and optional owner rule map.
- `crates/daemon/tests/daemon_e2e.rs`: real-daemon gap tests (failing-test
  commit and corrected commit).
- `extension/test/sites-bg.test.js`, `extension/test/fixtures/process-host.js`,
  `extension/sw/requests.js`, `extension/background.js`: fake Chrome harness,
  real host path and reason projection.
- `crates/manager/src/{actor,capture,batch,commands,identity,persist,recovery}.rs`,
  `crates/cli/src/{output.rs,native/tests.rs}`, `crates/cli/tests/{host.rs,common/mod.rs}`:
  owner rules, ledger query, relink binding, cached decline reason, and native whitelist.
- `docs/roadmap/reports/gaps.md`, `docs/roadmap/reports/gaps.smt2`: this
  receipt and the paired Z3 model. No other report row was rewritten; the
  from/to table above is the delta.

## Full verification

- `cargo test --offline -q -p sluice-core`: 19 passed, 0 failed.
- `cargo test --offline -q -p sluice-store`: 30 passed, 0 failed.
- `cargo test --offline -q -p sluice-ipc`: 31 passed, 0 failed.
- `cargo test --offline -q -p sluice-manager`: 200 passed, 0 failed.
- `cargo test --offline -q -p sluice-cli`: 74 passed, 0 failed (`host`: 14).
- `cargo test --offline -q -p sluice-daemon`: 105 passed, 0 failed (`daemon_e2e`: 31).
- `node --test extension/test/*.test.js`: 269 passed, 0 failed.
- `SLUICE_TEST_BIN=./target/debug node --test extension/test/sites-bg.test.js`: 18 passed, 0 failed.
- `cargo fmt --all -- --check`, `cargo clippy --offline -p sluice-{core,manager,cli,daemon} --all-targets -- -D warnings`, `git diff --check roadmap/core..`: all clean.
- Z3 (`gaps.smt2`): `unsat` x10, `sat`, `unsat`; all 18 repo `*.smt2` models exited 0.

## Open / not claimed

- O: real Chrome download bubble, real Windows shell folder opening, real user
  click on a live site. These need a human on a real desktop and were not run.
- M: old-version binaries were not installed; compatibility is argued from
  serde defaults, hello features and the old-shape wire tests, not from an
  old executable.
- L: FFmpeg material checks remain marked M/L in the older reports; the
  installed FFmpeg was not used in this round.
- No TEST-DISPUTE: no test contradicted the task brief. The only failing test
  found during hostile review was fixed in the test, not by weakening the
  manager's relink guard.

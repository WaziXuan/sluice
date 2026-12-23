# 05 Batch 2 Report — Failure Recovery & Safe Relink

```text
Task: 05 / recovery / relink (batch 2)
Branch: roadmap/s05
Base commit: 94c38d2
Failing-tests commit: d42ea24
```

## Changed paths and entry points

- New: `crates/manager/src/recovery.rs` (pure `classify_error`, `sanitize_text`, `sanitize_origin`, `safe_return_page_url`, `is_strong_etag`, `SourceCheck` trait, `ConservativeSourceCheck`, `StoredIdentity`, `ProbedIdentity`, `CheckVerdict`, `RelinkStore`, `RelinkOutcome`).
- Modified: `crates/manager/src/lib.rs` (exports `pub mod recovery`).
- Modified: `crates/manager/src/relink.rs` (rejects Range loss, HTML login Content-Type, weak ETags, and missing validators when `has_progress` is true).
- Modified: `crates/http/src/source.rs` (checks unexpected HTML login response on 206 before Range validation and on 200 instead of misreporting `RemoteChanged`).
- Modified: `crates/hls/src/run.rs` (adds `verify_relink_identity` to fail with `ErrorKind::RemoteChanged` on playlist/sequence/segment/key/map/variant change while keeping existing `.part` intact).
- Modified: `crates/window/src/{model,dialogs,views,text}.rs` (two-step failed-row relink entry via `needs_relink`, safe `recovery_hint` shown inside `relink_dialog` with file name, saved bytes, redacted cause, and primary next step; zh_CN and en labels; `allows_change_dir: false` until safe directory migration exists).
- New: `extension/sw/recovery.js` (in-memory safe relink session manager binding `taskRef`, `taskRev`, sanitized `sourceSite`, optional `tabId`, `deadline`, and one-time `sessionRef`; restart marks waiting session `restart_lost`; sender check; control/bidi stripping).
- New: `extension/popup/recovery.js` (safe DOM banner using `textContent` only: waiting title, file/saved bytes, stop-waiting button, restart-lost/outcome text).
- Modified (minimal delegating hooks): `extension/background.js`, `extension/popup/{popup.html,popup.js,popup.css}`, `extension/_locales/{en,zh_CN}/messages.json` (`recover*` keys only, exact key parity), `scripts/package-webstore.py` (added `popup/recovery.js` and `sw/recovery.js`).
- Tests and model: `crates/manager/tests/recovery.rs`, `crates/http/tests/recovery.rs`, `crates/hls/src/run.rs` (`hls_relink_rejects_sequence_or_segment_change_before_touching_part`), `extension/test/recovery.test.js`, `extension/test/recovery.smt2`.

## User flow

- Desktop window: on a failed task needing relink (`LinkExpired`, `NotFound`, `RemoteChanged`), the row quick button opens the relink dialog directly (two-step entry). The dialog displays the original file name, saved bytes, safe cause wording with the primary next step, and never offers directory migration.
- Extension popup (Tasks panel): when a recovery session is active or ended after a restart, a polite status banner shows "Getting a new link for this task" (zh_CN: "正在为此任务获取新链接") with a "Stop waiting" ("停止等待") button; all dynamic text uses `textContent`.

## Acceptance receipt

| ID | Test name | Exact command | Result | Evidence |
|---|---|---|---|---|
| 05A | `relink_at_95_percent_resumes_byte_exact_and_records_redownloaded` | `CARGO_BUILD_JOBS=2 SLUICE_NO_AUTOSTART=1 cargo test --offline -p sluice-http --test recovery -- --nocapture` | PASS (3/3) | `crates/http/tests/recovery.rs` |
| 05B | `unrelated_downloads_and_wrong_tabs_never_hijack_session`, `stale_probe_cannot_commit_after_cancel_timeout_remove_or_rev_change`, `starting_second_session_for_same_task_cancels_previous_waiting_session`, `sw/recovery:*` | `CARGO_BUILD_JOBS=2 SLUICE_NO_AUTOSTART=1 cargo test --offline -p sluice-manager` & `node --test extension/test/*.test.js` | PASS (103/103 Rust, 173/173 JS) | `crates/manager/tests/recovery.rs`, `extension/test/recovery.test.js` |
| 05C | `relink_rejects_same_size_different_etag_login_page_and_range_200`, `hls_relink_rejects_sequence_or_segment_change_before_touching_part`, `conservative_source_check_verdicts`, `strong_etag_check_rejects_weak_and_empty_etags`, `relink::tests::*` | `cargo test --offline -p sluice-http --test recovery`, `cargo test --offline -p sluice-hls --lib hls_relink_rejects`, `cargo test --offline -p sluice-manager` | PASS | `crates/http/tests/recovery.rs`, `crates/hls/src/run.rs`, `crates/manager/src/relink.rs`, `crates/manager/tests/recovery.rs` |
| 05D | `classifies_every_recovery_reason_and_fallback`, `redacts_tokens_cookies_auth_and_queries`, `sanitize_text_scrubs_quoted_and_embedded_urls_and_compact_headers`, `safe_return_page_url_never_exposes_signed_download_url_or_query`, `http_403_does_not_claim_expired_and_failed_new_link_can_be_retried`, `failed_new_link_allows_retry_and_restart_ends_waiting`, `recovery_hint_covers_reasons_and_redacts_secrets` | `cargo test --offline -p sluice-manager`, `cargo test --offline -p sluice-http --test recovery`, `cargo test --offline -p sluice-window` | PASS (79/79 window) | `crates/manager/tests/recovery.rs`, `crates/http/tests/recovery.rs`, `crates/window/src/model.rs` |
| Z3 | `extension/test/recovery.smt2` (4-step bounded trace, good model + 2 broken variants) | `z3 extension/test/recovery.smt2` | PASS (`unsat` / `sat` / `sat`, exit 0) | `extension/test/recovery.smt2` paired with `crates/manager/tests/recovery.rs` |
| Regression Z3 | `reload.smt2`, `connection.smt2`, `feedback.smt2`, `groups.smt2`, `tasks.smt2`, `check-navigation.smt2`, `check-release.smt2` | `z3 <file>` | PASS (exit 0) | Existing models untouched |
| Package | Chrome Web Store zip allowlist & verification | `python3 scripts/package-webstore.py` | PASS (`target/sluice-chrome-store-0.1.5.zip`, includes `popup/recovery.js` & `sw/recovery.js`) | `scripts/package-webstore.py` |
| Lint/fmt | Formatting, clippy (`-D warnings`), diff hygiene | `cargo fmt -p sluice-manager -p sluice-http -p sluice-hls -p sluice-window -- --check && CARGO_BUILD_JOBS=2 SLUICE_NO_AUTOSTART=1 cargo clippy --offline -p sluice-manager -p sluice-http -p sluice-hls -p sluice-window --all-targets -- -D warnings && git diff --check` | PASS (exit 0) | Clean |

## Additional crate test counts run

- `sluice-http --lib`: 35 passed, 0 failed.
- `sluice-hls --lib`: 52 passed, 0 failed.
- `sluice-manager` (all targets): 37 unit + 22 lifecycle + 27 manager + 10 recovery + 7 tuning = 103 passed, 0 failed.
- `sluice-window`: 79 passed, 0 failed.
- `extension/test/*.test.js`: 173 passed, 0 failed.

## Hostile self-review findings (test-first fixes)

1. `crates/manager/src/recovery.rs` `sanitize_text`: previously missed quoted/embedded URLs (`("https://user:pw@cdn.example/f?token=...")`, `url=https://...`) and compact headers without whitespace (`Cookie:sid=...`, `Authorization:Bearer ...`). Fixed with `redact_embedded_urls`, `is_header_prefix`, and `redact_secret_kv`.
2. `crates/manager/src/recovery.rs` `RelinkStore::start`: starting a second session for the same `task_id` left the first session `Waiting`. Fixed to cancel any prior `Waiting` session and clear its `active_attempt`.
3. `extension/sw/recovery.js`: `cancel` previously allowed non-string `sessionRef` to cancel an active session, `stripControl` left Unicode bidi overrides in `fileName`, and `isTrustedRecoverySender` matched bare prefix without trailing `/`. Fixed all three.
4. `extension/background.js`: `recoveryStatus` and `recoveryStop` now await `recoveryReady` so an immediate message after worker wake-up sees `restart_lost` instead of `null`.
5. `scripts/package-webstore.py`: newly added `popup/recovery.js` and `sw/recovery.js` were missing from the allowlist; added both and verified the built zip.
6. `extension/test/recovery.smt2`: initial `broken-commit-after-cancel` variant returned `unsat` because `EV_CANCEL` still cleared `att2`; parameterized `EV_CANCEL` with `bug_commit_after_cancel` so it accurately captures the race and returns `sat`.

## Z3 assumptions

- Single-session bounded trace (`N=4` steps), atomic transitions, arbitrary event interleaving.
- Statuses: `Waiting`, `Completed`, `Canceled`, `Expired`, `TaskRemoved`, `RevisionChanged`, `RestartLost`.
- Broken variants verified `sat`: (A) cancel fails to clear `active_attempt` and late probe skips `status == Waiting`; (B) `Unknown` verdict commits when `has_progress = true`.
- Good model verified `unsat` for double-commit, commit after terminating event, and splice on non-`SameVersion` with progress.

## Privacy and permissions

- No new dependencies, no new Chrome permissions, `manifest.json` unchanged.
- No cookies, Authorization values, userinfo, URL query strings, or full local paths appear in error messages, session snapshots, logs, or popup rendering.
- `safe_return_page_url` strips query/fragment/userinfo and refuses to return the download URL itself.

## Compatibility and rollback

- Persistent store schema is unchanged; old tasks and checkpoints load as before.
- `RelinkStore` and `sw/recovery.js` keep bindings strictly in memory (with sanitized metadata mirrored to `chrome.storage.session` solely to detect restarts).
- Rollback simply leaves the new `recovery` module unhooked in `commands.rs`/`actor.rs` and reverts the popup banner wiring.

## STRUCTURE-REQUEST

- **Request B (persistent relink session schema)**: not added. Recovery sessions are kept strictly in memory with a hard deadline (`ttl_ms`); after worker/daemon restart, waiting ends explicitly with `RestartLost` / `restart_lost`. If cross-restart session resumption is wanted later, approve a `crates/store` schema migration first.

## INTEGRATOR-NOTE

Because `commands.rs`, `actor.rs`, and `capture.rs` are owned by Task 04, wire the following after merging 04:

1. **`crates/manager/src/commands.rs:172-173`**: route `Command::Relink` and `Command::AwaitLink` through `recovery::RelinkStore` (`start`, `match_candidate`, `finish_probe`, `cancel`, `on_task_removed`, `on_revision_changed`, `on_restart`), emitting the sanitized `RelinkSession` / `RelinkOutcome` to callers.
2. **`crates/manager/src/commands.rs:665`**: replace the `ConservativeSourceCheck` seam with Task 04's real `SourceIdentity` comparator implementing `recovery::SourceCheck`.
   - Assumed Task 04 contract: compares `StoredIdentity` against `ProbedIdentity` and returns `CheckVerdict::SameVersion` only on strong evidence (`StrongEtag`, `LastModifiedAndLength`, or `HlsFingerprint`); weak ETag, matching name, matching size alone, or query-stripped URL must never yield `SameVersion`.
3. **`crates/manager/src/actor.rs:27`**: bind `AwaitLink` expiration to `RelinkSession::deadline_ms` and invoke `on_task_removed` / `on_revision_changed` / `on_restart` on lifecycle transitions.
4. **`crates/hls/src/lib.rs`**: re-export `pub use run::verify_relink_identity;` once `commands.rs` calls it before touching the HLS `.part` folder on relink (then remove `#[allow(dead_code)]` on `crates/hls/src/run.rs:370`).
5. **`crates/window/src/text.rs`**: when desktop IPC returns `RelinkOutcome` / `RestartLost`, add these 4 strings (removed here to keep clippy `-D warnings` green without dead code):
   - `relink_outcome_continued`: `"已从保存位置继续下载"`, `"Continued from saved position"`
   - `relink_outcome_redownload`: `"需要重新下载，已保留原进度"`, `"Must re-download. Original progress is kept"`
   - `relink_outcome_kept`: `"未更换链接，已保留原进度"`, `"Link not replaced. Original progress is kept"`
   - `relink_restart_lost`: `"后台已重启，等待已停止"`, `"Background restarted. Waiting stopped"`
6. **`extension/background.js`**: once native host supports relink session messages, connect `recoveryManager.start`, `matchCandidate`, and `finishAttempt` to the authorized native command / user click path.

## Unverified / later batch

- Real-Chrome end-to-end download-interruption and tab-switch flows: **needs real machine** (not simulated).
- Real Windows file-lock / sharing-violation dialog and desktop focus timing: **needs real machine**.
- Safe download-directory migration button: **later batch** (`allows_change_dir` stays `false`).
- `commands.rs` / `actor.rs` / `capture.rs` end-to-end wiring against Task 04's `SourceIdentity`: pending integrator merge after 04.
- Independent reviewer: pending.

## Round 2 review fixes

- Failing-tests commit: `80485e0`.
- 1. Bounded `RelinkStore` (`MAX_SESSIONS = 64`, `TERMINAL_GRACE_MS = 60_000`, `prune` in `start`, `len`/`is_empty`): evicts expired/old terminal sessions only and never evicts live `Waiting` sessions of other tasks; returns `InvalidInput` if all 64 slots hold live `Waiting` sessions. Test: `relink_store_bounds_growth_and_never_evicts_live_waiting_session`.
- 2. Clock monotonicity & saturation: shared `is_expired(now_ms, entry)` (`now_ms < started_ms || now_ms.max(last_seen_ms) >= deadline_ms`) enforced identically in `match_candidate` and `finish_probe` (plus `prune`). Test: `backwards_and_saturating_clock_never_extend_deadline`.
- 3. Exactly-once & stale attempt isolation: verified single-in-flight rejection, stale attempt A discarded while B is active without touching session, only B commits, and post-commit replays rejected. Test: `exactly_once_and_stale_attempt_cannot_commit_or_disturb_latest`.
- 4. Equivalence table: aligned `is_strong_etag` to quoted RFC 9110 ETags (matching `roadmap/s04`'s `parse_etag` semantics without importing `s04`) and added reusable `assert_source_check_table(&dyn SourceCheck)` with 16 rows. Test: `conservative_source_check_matches_equivalence_table`.
- 5. Extension canary & restart: added `sanitizeFileName` in `extension/sw/recovery.js` (previously leaked canary URL/query/`Cookie:`/`Authorization:` in `fileName` stored in `chrome.storage.session`), applied on `start` and `restoreAfterRestart`, plus restart-with-in-flight-attempt test. Test: `sw/recovery: canary URL, query, cookie and auth never enter storage or messages; restart blocks late attempt`.
- 6. Path & combined-canary redaction: added `is_user_path` in `crates/manager/src/recovery.rs` to scrub Windows `C:\Users\<name>\...` and POSIX `/Users/`, `/home/` paths; verified canary `"https://h/x?sig=SECRET&Authorization: Bearer abc at C:\Users\AliceSecret\Downloads\movie.part"` in both `crates/manager/tests/recovery.rs` and `crates/window/src/model.rs`.


> 核心协议批更新：本报告中的 STRUCTURE-REQUEST 已由 reports/core-wire.md / core-persist.md / core-wiring.md 实施并验证，相关 O/L 行见这些报告的验收表。

# 04 交接回执 · 重复下载判断与主动另存（第二批）

```text
任务号 / 模块 / 共同快照
  04 / crates/manager 判重决策表 + extension/sw/requests.js 回执归一化 / base 94c38d2 (roadmap/s04)

改动路径与入口
  新增:
    crates/manager/src/identity.rs         (纯判重决策表、SHA-256 安全指纹、ETag 强弱分类、重核对规则)
    crates/manager/tests/duplicates.rs     (19 项单元/决策表/并发/重启/失败持久化/自审/二轮回归测试)
    crates/manager/tests/duplicates.smt2   (Z3 形式化模型，9 项检查含 2 个故意破坏变体)
    extension/test/duplicates.test.js      (5 项回执归一化、隐私脱敏与双语文案测试)
    docs/roadmap/reports/04-batch2.md      (本回执)
  修改:
    crates/manager/src/lib.rs              (导出 pub mod identity; 新增 Manager::capture_checked / check_duplicate / revalidate_candidate / task_identity)
    crates/manager/src/actor.rs            (Task.rev/track/playlist_digest、内存 correlation_cache/in_flight_correlations、异步磁盘检查消息)
    crates/manager/src/commands.rs         (Command::Capture 与 on_relink_done 回退统一走决策表；异步磁盘检查不占 actor；关联号校验；旧协议不误吞 Pause/Done)
    extension/sw/requests.js               (新增 captureReceiptFromResult 归一化 reused/awaiting/accepted/refused/unknown/candidate)
    extension/background.js                (handleDownload/captureExplicit 委托 captureReceiptFromResult 传递 reused 与 dupReused 文案)
    extension/_locales/en/messages.json    (新增 6 个 dup* key)
    extension/_locales/zh_CN/messages.json (新增 6 个 dup* key，与 en 键集一致)

未改动冻结文件（crates/core、根目录 Cargo.toml、Cargo.lock、extension/manifest.json），未新增依赖或权限，未改持久化任务格式。

用户现在从哪一步进入，看到什么，下一步做什么
  - 管理器侧：Command::Capture、Manager::capture_checked 和 Manager::check_duplicate 统一先判接管策略，再判关联号幂等，
    再判显式「仍然下载」（SaveAnyway），再判 2 秒短时缓存（仅对活跃/等待确认任务生效），最后按强证据比较候选任务。
  - 强证据匹配活跃任务时复用原任务并返回 ReusedActive（扩展侧归一化为 outcome="reused" 并提示「Sluice 中正在下载该任务」）。
  - 强证据匹配暂停/失败任务时报告已有部分数据（PausedOrFailedMatch），允许 continue/relink/save_anyway。
  - 强证据匹配已完成且文件仍在时返回 CompletedExists（不覆盖原文件），文件已删除时返回 CompletedMissing 并新建下载。
  - 弱证据（同名、同大小、弱 ETag、轮换签名 URL、不同 HLS 清晰度/音轨、缺播放列表身份）仅返回 PossibleDuplicate，不吞点击。
  - 后续批次（05 恢复、09 批量）直接复用下方公开 Rust 接口；桌面与扩展弹窗的候选提示 UI 随 03/05/09 联调。

验收编号 → 测试名 → 实际命令 → 结果 → 证据位置
  04A (同关联号重发、超过 2s 再点、并发双击/双标签、强证据复用活跃、显式另存唯一名、2s 短缓存独立、策略优先)
    → Rust: decision_table_policy_first_and_correlation_replay
    → Rust: manager_04a_correlation_replay_strong_active_and_save_anyway
    → Rust: manager_04a_concurrent_same_correlation_and_strong_active
    → Rust: review_hostile_concurrent_save_anyway_produces_distinct_names
    → Rust: capture_duplicate_within_two_seconds_merges (现有测试保持通过)
    → Rust: capture_off_within_two_seconds_declines_same_url (现有测试保持通过)
    → Z3: Check 1/2/3/4/9 (unsat/unsat/unsat/unsat/sat)
    → 命令: CARGO_BUILD_JOBS=2 SLUICE_NO_AUTOSTART=1 cargo test --offline -p sluice-manager
    → 结果: pass (115/115 passed)
    → 证据: crates/manager/tests/duplicates.rs; crates/manager/tests/duplicates.smt2

  04B (同名不同源、同路径不同版本、轮换签名 URL、弱 ETag、不同账号 Cookie/Auth、不同 POST 体、不同 HLS 轨道/清晰度、缺播放列表身份)
    → Rust: etag_parser_distinguishes_strong_and_weak
    → Rust: decision_table_weak_evidence_never_swallows_click
    → Rust: manager_04_weak_evidence_via_check_duplicate_never_swallows
    → Z3: Check 5 (unsat), Broken A Check 7 (sat)
    → JS: 04: captureReceiptFromResult does not treat possible_duplicate as swallowed reused
    → 命令: cargo test --offline -p sluice-manager; node --test extension/test/*.test.js
    → 结果: pass (Rust 115/115; JS 173/173)
    → 证据: crates/manager/tests/duplicates.rs; extension/test/duplicates.test.js

  04C (暂停/失败报告部分数据、完成文件仍在原字节不变、完成文件已删重建、外部抢占同名、后台重启、持久化失败无幽灵任务/无残留关联)
    → Rust: manager_04c_paused_completed_external_collision_and_restart
    → Rust: manager_04_failed_persist_leaves_no_ghost_task_or_correlation
    → Rust: review_hostile_unverified_done_file_exists_is_honest
    → Z3: Check 6 (unsat)
    → 命令: cargo test --offline -p sluice-manager
    → 结果: pass (115/115)
    → 证据: crates/manager/tests/duplicates.rs

  04D (候选打开时任务完成/移除/修订号变化/文件缺失重核对、不可恢复已完成任务、策略关闭优先、并发与异步磁盘检查不阻塞 actor、关联号校验、扩展回执脱敏)
    → Rust: revalidate_candidate_refuses_completed_and_removed_tasks
    → Rust: manager_04d_revalidation_and_policy_off_before_dedupe
    → Rust: review_hostile_invalid_correlation_is_rejected
    → Rust: manager_04_command_capture_never_uses_stale_error_on_invalid_url
    → JS: 04: captureReceiptFromResult maps reused, awaiting, accepted, refused, unknown
    → JS: 04: captureReceiptFromResult strips urls, paths, queries and headers from candidate
    → JS: 04 review: error/timeout with reused flag never reports reused, and bidi/long names are sanitized
    → JS: 04: dup* locale keys match across en and zh_CN without jargon or exclamations
    → Z3: Broken B Check 8 (sat)
    → 命令: cargo test --offline -p sluice-manager; node --test extension/test/*.test.js; z3 crates/manager/tests/duplicates.smt2
    → 结果: pass (Rust 115/115; JS 173/173; Z3 9/9)
    → 证据: crates/manager/tests/duplicates.rs; extension/test/duplicates.test.js; crates/manager/tests/duplicates.smt2

  后续批次 / 需实机:
    - 09 批量提交接入判重表: later batch (接口已就绪，见下文)
    - 真实 Chrome 双标签同时点击与原生下载取消时序: needs real machine

暴露给 05 与 09 的 Rust 公开接口 (sluice_manager::identity & Manager)
  类型:
    - Digest (SHA-256 256-bit 指纹; from_bytes(&[u8]), short_hex(); Debug/Display 仅输出前 8 hex)
    - EtagStrength::{Strong(String), Weak(String)}
    - SourceIdentity { kind, safe_url, final_url_digest, base_url_digest, account_digest, post_digest, file_name_lower, total, etag, last_modified, variant, track, playlist_digest }
      构造: SourceIdentity::from_parts(request, kind, file_name, size_hint, probe, variant, track, playlist_digest)
    - VersionMatch::{SameVersion, DifferentVersion, Unknown}
    - IdentityEvidence / UncertaintyReason / VersionComparison { verdict, evidence, reason }
    - CaptureIntent::{Normal, SaveAnyway} / PolicyOutcome::{Allow, Decline}
    - CandidateSnapshot { id, rev, state, identity, done, total, bytes_per_sec, finished_unix, file_name, target_exists, target_size, part_exists }
    - CorrelationHit { disposition, task_id } / DuplicateRequest<'a>
    - DuplicateOutcome::{Declined, ReplayCorrelation, ReusedShortCache, ReusedActive, PausedOrFailedMatch, CompletedExists, CompletedMissing, PossibleDuplicate, CreateNewCopy, CreateNew}
    - PartialProgress / CompletedInfo / DuplicateDecision { outcome, candidate_id, candidate_rev, evidence, reason, allowed_actions, partial, completed, creates_task, swallows_click }
    - CandidateAction::{View, Resume, Relink, SaveAnyway, Redownload, Locate, Open, Cancel}
    - RevalidateResult::{Allowed, TaskRemoved, StaleRevision { current_rev }, AlreadyDone, StateDisallowed, FileMissing}
    - CaptureRequest { capture, correlation, intent, probe, variant, track, playlist_digest }
    - CaptureOutcome { decision, task, declined, error }
  纯函数:
    - parse_etag(raw: &str) -> Option<EtagStrength>
    - request_fingerprint(identity: &SourceIdentity, intent: CaptureIntent) -> Digest
    - compare_sources(existing: &SourceIdentity, incoming: &SourceIdentity) -> VersionComparison (04/09 用: 严格要求 URL/账号/POST/kind/HLS 轨道与强校验)
    - compare_content_for_relink(existing: &SourceIdentity, incoming: &SourceIdentity) -> VersionComparison (05 用: 允许轮换签名 URL 与刷新 Cookie，仍校验 kind/HLS 轨道与强校验)
    - completed_checks_needed(candidates: &[CandidateSnapshot], incoming: &SourceIdentity) -> Vec<(TaskId, u64)>
    - decide_duplicate(req: &DuplicateRequest<'_>) -> DuplicateDecision
    - revalidate_candidate_action(action: CandidateAction, expected_rev: u64, current: Option<&CandidateSnapshot>) -> RevalidateResult
  Manager 新增方法 (不改变任何已有公开签名):
    - Manager::capture_checked(&self, request: CaptureRequest) -> BoxFuture<'_, CaptureOutcome>
    - Manager::check_duplicate(&self, request: CaptureRequest) -> BoxFuture<'_, Result<DuplicateDecision>>
    - Manager::revalidate_candidate(&self, id: TaskId, expected_rev: u64, action: CandidateAction) -> BoxFuture<'_, RevalidateResult>
    - Manager::task_identity(&self, id: TaskId) -> BoxFuture<'_, Result<(SourceIdentity, u64)>>

Z3 模型假设与对应关系 (crates/manager/tests/duplicates.smt2)
  假设:
    1. actor 串行执行命令，异步磁盘检查完成后重新校验策略、任务修订号和文件名占用；
    2. choose::unique_name + reserved_names 保证新建任务最终文件名与已有活跃/成品文件不重名；
    3. 强校验匹配（强 ETag、Last-Modified+total、HLS playlist_digest+variant+track）抽象为布尔量，由 Rust 单测验证；
    4. 2 秒 CAPTURE_DEDUPE_WINDOW 独立，仅对活跃/等待确认任务且策略允许、非 SaveAnyway 时生效。
  检查 (实测: unsat/unsat/unsat/unsat/unsat/unsat/sat/sat/sat):
    - 1 (unsat): 策略 Decline 永不建任务或吞点击 → decide_duplicate / decision_table_policy_first_and_correlation_replay
    - 2 (unsat): 同一关联号永不产生两条活跃记录 → correlation_cache + in_flight_correlations / manager_04a_concurrent_same_correlation_and_strong_active
    - 3 (unsat): 强匹配活跃任务 (非 SaveAnyway) 永不产生两条活跃记录 → decide_duplicate / manager_04a_correlation_replay_strong_active_and_save_anyway
    - 4 (unsat): 显式 SaveAnyway 必产生 1 条新记录且名称唯一 → decide_duplicate + choose::unique_name / review_hostile_concurrent_save_anyway_produces_distinct_names
    - 5 (unsat): 仅弱证据永不吞点击 → compare_sources + decide_duplicate / decision_table_weak_evidence_never_swallows_click
    - 6 (unsat): 已完成文件仍在时自动捕获永不建新任务覆盖 → decide_duplicate + spawn_blocking / manager_04c_paused_completed_external_collision_and_restart
    - 7 (sat, Broken A): 弱证据误设为吞点击 → 被 Z3 检出
    - 8 (sat, Broken B): 判重先于策略导致拒绝点击被吞 → 被 Z3 检出
    - 9 (sat, 可达性): 活跃强匹配下 SaveAnyway 可产生第 2 条独立记录

失败与竞态场景 / 权限和隐私检查
  - 并发自审修复 (先写失败测试再修):
    1. 短缓存 CAPTURE_DEDUPE_WINDOW 原先对 Paused/Failed/Done 也直接返回 ReusedShortCache，已限制仅对活跃/等待确认任务生效；
    2. unverified Done 候选 (target_exists == None) 原先硬编码 file_exists: true，已改为如实报告 false 并附原因；
    3. 关联号缺少长度与控制字符校验，已拒绝 >128 字节或含控制字符的关联号 (InvalidInput)；
    4. 旧协议 Command::Capture 对 PausedOrFailedMatch/CompletedExists 原先返回 Reply::Task 可能导致 Chrome 误取消，已改为仅在 swallows_click || creates_task 时返回 Reply::Task，其余返回 Reply::Declined；
    5. 存在更高优先级的强匹配活跃/暂停任务时跳过无谓的 Done 磁盘检查。
  - 权限与隐私: manifest.json、crates/core、Cargo.toml、Cargo.lock 零改动。SourceIdentity 仅存 safe_url 与 SHA-256 Digest，不存/不打印原始 Cookie、Authorization、POST 体或 URL 查询串。未新增任何持久化敏感 URL 索引。correlation_cache 仅驻留内存（上限 MAX_CORRELATIONS = 512，TTL CORRELATION_TTL = 600s，仅存 request_digest，无 URL）。extension/sw/requests.js 过滤 URL/路径/查询串/bidi/raw numeric id。
  - 二轮评审修复 (先提交失败测试 3605848，再实现修复):
    1. 关联号跨资源复用: CorrelationEntry 与 InFlightCorrelation 绑定 request_fingerprint(identity, intent) 摘要（不含原始 URL/查询/Cookie）；同一关联号携带不同 URL 或意图到达时以 ErrorKind::InvalidInput 拒绝，不返回原任务也不泄露其他 URL（review2_correlation_reused_for_different_url_is_refused, review2_in_flight_correlation_mismatch_refuses_without_leaking）。
    2. 已完成文件大小校验: 异步磁盘检查改用 std::fs::metadata 读取实际文件字节数 target_size（非普通文件视为缺失，非 NotFound IO 错误按错误返回）；Done + target_exists == true 但 target_size != total 时判为 CompletedMissing (reason = SizeMismatch, file_exists = true, creates_task = true, swallows_click = false)，以唯一新名下载且不覆盖现有文件（review2_decision_table_done_wrong_size_reports_size_mismatch, review2_completed_file_wrong_size_creates_unique_copy_without_overwriting）。
    3. in_flight_correlations 等待者防泄漏/防挂死: 通过 DiskCheckGuard Drop（覆盖任务 panic/abort）、磁盘检查 IO 错误分支、Msg::Shutdown 及 run_actor 退出统一调用 drain_in_flight_correlations，保证等待者必收错误回执且映射清空，错误不写入 correlation_cache（review2_disk_check_error_and_failed_guard_drain_waiters, review2_removal_during_disk_check_and_shutdown_drain_waiters）。
    4. 真实 Command::Capture 路径与可达性边界: 新增 review2_command_capture_beyond_two_seconds_creates_safe_copy_after_done 与 review2_command_capture_active_beyond_two_seconds_does_not_swallow_without_validators 驱动冻结的 Command::Capture 线协议。由于冻结的 sluice_core::protocol::Capture 不含 correlation / etag / last_modified / intent 字段，各结果实际可达性如下：
       - 今日经冻结 Command::Capture 可达: Declined、ReusedShortCache（仅活跃/等待确认任务，2s 内）、CreateNew（含超过 2s 的重复 URL，不会静默吞点击）；PossibleDuplicate 在内部产出但线协议无 possible_duplicate 标志，仍返回 Reply::Task。
       - 仅经 Manager::capture_checked / check_duplicate 可达（待冻结 protocol.rs 增补可选字段）: ReplayCorrelation、基于强校验器的 ReusedActive、PausedOrFailedMatch、CompletedExists / CompletedMissing、CreateNewCopy（SaveAnyway），以及线协议 reused / possible_duplicate / candidate 标志。强匹配活跃任务由 manager_04a_correlation_replay_strong_active_and_save_anyway 经 capture_checked 覆盖。
    5. 容量上限与淘汰语义: MAX_CORRELATIONS = 512、CORRELATION_TTL = 600s 仅作用于已完成映射 correlation_cache；in_flight_correlations 为独立映射，不受 prune_correlations 淘汰影响，因此缓存淘汰不会丢弃正在飞行的等待者，也不会导致在途点击静默双建（review2_correlation_cache_eviction_does_not_affect_in_flight）。
  - 残余边界: 跨进程重启后的关联号去重需要持久存储（见下方 STRUCTURE-REQUEST）；重启后对已有任务的强证据判重已通过 TaskRecord 中的加密 request + probe 正常工作。

兼容旧端与回退方法
  - 旧端协议 Command::Capture / Reply::Task / Reply::Declined 签名与 JSON 格式不变；老 host 缺 reused/candidate 字段时扩展侧正常回退为 accepted。
  - 回退方式：将 Command::Capture 重新切回直接调用 create_task/recent_captures 即可，无数据格式迁移。

STRUCTURE-REQUEST & INTEGRATOR-NOTE
  - STRUCTURE-REQUEST (后续批次可选，本批未改冻结文件): 若需在 Chrome 与 sluice-host 间透传 correlation / SaveAnyway 意图 / reused / possible_duplicate / candidate，并在守护进程重启后保留关联号幂等，需在冻结文件 crates/core/src/protocol.rs 的 Capture/Reply 及 crates/store/src/tasks.rs 中增加可选 #[serde(default)] 字段（本批不依赖，已通过 Manager::capture_checked 与扩展 captureReceiptFromResult 提供完整语义）。
  - INTEGRATOR-NOTE (05): 在 crates/manager/src/recovery.rs 中将 SourceCheck 实现对接到 sluice_manager::identity::compare_content_for_relink(&existing, &incoming) 与 Manager::task_identity(id)。
  - INTEGRATOR-NOTE (09): 批量预览调用 Manager::check_duplicate(req)，批量提交调用 Manager::capture_checked(req) 并为每行生成独立 correlation，用户选「仍然下载」时传 CaptureIntent::SaveAnyway。

其他校验命令实际结果
  - cargo fmt -p sluice-manager -- --check                             → exit 0
  - cargo clippy --offline -p sluice-manager --all-targets -- -D warnings → exit 0
  - cargo test --offline -p sluice-manager                             → 115 passed, 0 failed (unit 40, duplicates 19, lifecycle 22, manager 27, tuning 7)
  - node --test extension/test/*.test.js                               → 173 passed, 0 failed
  - z3 crates/manager/tests/duplicates.smt2                            → unsat x6, sat x3 (exit 0)
  - git diff --check                                                   → exit 0
  - git diff 94c38d2 -- crates/core Cargo.toml Cargo.lock extension/manifest.json → empty

未验证项 / 下一位负责人
  - 09 批量提交调用判重表（later batch）
  - 真实 Chrome 双标签同时点击与真实 Windows 文件系统竞态（needs real machine）
  - 下一位负责人：集成人（合入 04 后接线 05 与 09）

独立评审人及结论
  待独立评审。
```


> 核心协议批更新：本报告中的 STRUCTURE-REQUEST 已由 reports/core-wire.md / core-persist.md / core-wiring.md 实施并验证，相关 O/L 行见这些报告的验收表。

# Core wire · w1

共同快照 `37adc7a`（`roadmap/batch3`），工作分支 `roadmap/u1`。共享 wire 形状维持约定，协议版本仍为 1。音轨值用引擎已有的版本绑定格式 `t1:<index>:<version>`，daemon 将它同 `v1:<index>:<version>` 组合后写入引擎读取的 variant。只返回候选时 `CaptureResult` 用 `possible_duplicate`，省略 `task`，保留 `candidate`。

## 文件与入口

- `crates/core/src/protocol.rs` 定义消息和兼容测试。 `crates/ipc/src/{client,proto}.rs` 保留握手能力并限制优先级读取时限。IPC 夹具继续模拟无能力的旧端。
- `crates/cli/src/native/io.rs` 按 daemon 支持合成 hello，`crates/cli/src/output.rs` 清理新增回执的详情。原生桥对两条优先级命令返回拒绝。旧 daemon 的 hello 字节夹具继续比较原始 golden。
- `crates/daemon/src/daemon.rs` 分派带关联号的捕获，`crates/manager/src/commands.rs` 接通档位投影和设档，并保留普通捕获的显示与状态规则。
- `crates/window/src/{app,backend,main,priority_ui,views}.rs` 增加右键、更多菜单和 Ctrl+Shift+↑ / Ctrl+Shift+↓。状态为 Queued 且档位为 Priority 时显示「优先 · 等待空位」。断线或查询失败时清空档位投影。
- `extension/{background,host}.js`、`content/media.js`、`lib/{capture,tracks}.js`、`popup/popup.js`、`sw/{requests,tasks}.js` 和两个语言包接入同一宿主连接的协商、回执、音轨选择和「仍然下载」。选择被撤回或能力丢失时防止将显式选择降为自动。浏览器保留既有传统清晰度选择路径。
- 共享文件中，`crates/manager/src/batch_sink.rs` 及 manager 的既有测试 Capture 构造补默认值。 `crates/daemon/src/ndm.rs` 与 `fake_update.rs` 同类适配。持久化接口由 w2 处理。

## 验收

| ID | 等级 | 测试与实际命令 | 结果 |
|---|---|---|---|
| 04 correlation | V | `correlated_capture_retries_create_one_task_and_save_anyway_creates_another`，`cargo test --offline -p sluice-daemon --test daemon_e2e` | 实际命名管道，同号并发及重试共享任务；传统捕获仍返回 Task |
| 04 SaveAnyway / reused / candidate | V/M | 同上 Rust 测试；`native_host_forwards_correlated_track_capture_and_sanitizes_the_receipt`，`cargo test --offline -p sluice-cli`；`lost response retries with the original correlation and save anyway uses a fresh one` 与 `correlated capture requires a task and a matching intent before accepting`，`node --test (Get-ChildItem extension/test/*.test.js).FullName` | 实际 IPC 验证新号另存和重复回执；原生宿主子进程验证字段和回执清理；模拟宿主丢答、无任务候选、回执错号 |
| 08 C get/set | V | `wire_queue_priority_sets_restores_and_keeps_legacy_pause`，`cargo test --offline -p sluice-daemon --test daemon_e2e` | 实际 IPC 验证设档、还原、重复／未知／运行中 ID 以及旧 Pause / List |
| 08 窗口入口 | M | `priority_requires_a_successful_projection_and_queued_state`，`cargo test --offline -p sluice-window` | 投影视为菜单和快捷键的开关，未打开真实窗口 |
| 10 D variant / track | V/M | `capture_variant_and_track_reach_the_loopback_hls_engine`，`cargo test --offline -p sluice-daemon --test daemon_e2e`；`native catalog matches engine sort order and rendition indexes`，同上 Node 命令 | 实际引擎请求了较低画质与指定的非默认音轨片段；浏览器目录和字段协商由 Node 模拟 |
| 06 兼容矩阵 | M | 下表；`cargo test --offline -p sluice-core`、`-p sluice-ipc`、`-p sluice-cli`、`-p sluice-daemon --test daemon_e2e`、`-p sluice-window` 及同上 Node 命令 | 使用旧形状、模拟端口和本机管道；未安装交叉版本 |

| 配对 | corr | track | qprio |
|---|---|---|---|
| 旧扩展 × 新 daemon | `correlated_capture_retries_create_one_task_and_save_anyway_creates_another` 的传统 Task 分支 | `capture_fields_are_optional_and_old_parsers_ignore_them` | `host_hello_is_checked_locally_and_whitelist_is_enforced` |
| 新扩展 × 旧 daemon | `new extension uses the old capture shape when hello has no features` | 同一测试验证旧端无选轨字段且不执行显式选轨 | `host_hello_is_checked_locally_and_whitelist_is_enforced` |
| 旧窗口 × 新 daemon | `old_window_parses_hello_and_rejects_only_new_commands` | `old_window_parses_hello_and_rejects_only_new_commands` | `wire_queue_priority_sets_restores_and_keeps_legacy_pause` |
| 新窗口 × 旧 daemon | `a_legacy_hello_keeps_list_and_pause_available_without_priority` | 同一测试验证握手缺少 track | `a_legacy_hello_keeps_list_and_pause_available_without_priority`、`old_window_parses_hello_and_rejects_only_new_commands`、`garbage_input_gets_error_and_disconnect`；`priority_requires_a_successful_projection_and_queued_state` 验证隐藏 |

Z3 使用 `z3 docs/roadmap/reports/core-wire.smt2`，依次为 `unsat / unsat / sat`。假设 actor 原子创建及登记、记录在两次尝试间有效。丢答后能力消失时不降级重发，旧模式首次提交仍完全依赖旧决策。故意换号重试触发反例。配对使用实际 IPC 重试和 Node 的 `an ambiguous capture is never replayed through a host that lost corr`。模型不覆盖容量淘汰、进程崩溃或新旧存储交叉回退。

## 命令回执

测试先行提交 `f260bae`、`4189e2d`。旧协议丢弃新 Capture 字段并拒绝队列命令，实测核心测试两项失败。daemon 旧路径返回普通 Task，扩展旧解析拒绝新回执，各实测一项失败。复核时追加了没有关联回执和只提供候选的回归断言，两者均先观察到失败。

各包依次使用 `cargo fmt -p <pkg> -- --check`、`cargo clippy --offline -p <pkg> --all-targets -- -D warnings` 和 `cargo test --offline -p <pkg> --quiet`。构建使用 `CARGO_BUILD_JOBS=2`、`SLUICE_NO_AUTOSTART=1`，设置唯一管道名和临时目录。首次 Git 索引写入被沙箱拒绝，经审批后在当前分支提交。

六个包的格式、Clippy、测试命令均退出 0。测试合计 471 项通过、0 失败、0 忽略。分别为 `sluice-core` 16、`sluice-ipc` 31、`sluice-cli` 70、`sluice-manager` 173、`sluice-daemon` 86、`sluice-window` 95。

Node 全套 262 通过。 `scripts/package-webstore.py` 通过 ZIP 内容和权限清单检查。 `git diff 37adc7a --check` 通过。实现提交为 `10d5ef4` 和 `c888f29`。

## 剩余验证

- **O** 真实 Chrome、桌面交互、焦点、暗色及减少动画尚未实机验收。音轨测试观察 HTTP 片段请求，成品音轨、字幕与仅音频另有验收。
- **O** 新路径的带关联号捕获直接走 `capture_checked`。传统捕获仍保留等待换链入口。本轮未接入带关联号的自动换链匹配。
- **L** 跨进程持久化及回退由 w2 单独交付。跨重启后关联号重放需要合并持久化后再验证。
- 结合层定向复核了旧端拒绝新命令、乱序回执、降级重试、无任务候选和截断的媒体选择。独立评审待集成人。

## Round 2

- `Capture.site`、`Capture.relink` 和 `Reply::AwaitingLink.session` 与 w3 的字段声明一致。IPC hello 和原生 hello 增加 `site`、`relink`。能力列表 golden 随实现更新，旧 daemon 的 hello 字节 golden 继续通过原有比较。
- 扩展从当前页／发起页提取 hostname。任务弹窗通过已校验的任务引用启动 AwaitLink；宿主核对当前任务状态，只回传会话 ID。这个 ID 保留在 worker 内存，限定在用户启动流程的标签页与来源。已绑定请求缺少 `relink` 能力时结束此次传递。任何同来源但不匹配的候选由 w3 管理器复核。用户停止等待后，扩展清除绑定；daemon 会话的取消或过期由管理器负责。
- 带绑定的 Capture 进入 `Manager::handle(Command::Capture)`；一般带关联号的 Capture 继续走 `capture_checked`。合并时采用 w3 `recovery.rs::handle_await_link` 已实现的会话回复与 `start_bound_relink`，移除 w1 的旧版 helper 和防止传统等待槽接收绑定捕获的临时保护分支。保留 w1 普通捕获的 variant/track 提取及独立的优先级命令。

| ID | 等级 | 精确命令与证据 |
|---|---|---|
| 05/07 wire | V/M | `cargo test --offline -p sluice-cli` 的 `native_await_link_checks_task_ref_and_returns_only_the_session` 与 `native_host_forwards_correlated_track_capture_and_sanitizes_the_receipt`，实际原生宿主和模拟 daemon；`node --test (Get-ChildItem extension/test/*.test.js).FullName` 的 `legacy hosts receive neither site nor relink and cannot consume a bound link` 与 `a capable host receives only the initiating hostname and the bound token` |
| 06 compatibility | M | `cargo test --offline -p sluice-core` 的 `site_and_relink_round_trip_and_remain_optional`、`old_window_can_read_relink_reply_and_rejects_unsolicited_new_tags`；旧形状保留 AwaitingLink 标签，已发布的旧解析器会拒绝新标签。真实新 daemon 的旧操作继续由 `cargo test --offline -p sluice-daemon --test daemon_e2e` 的 `wire_queue_priority_sets_restores_and_keeps_legacy_pause` 和传统 Capture 分支验证 |
| 04 hostile | V/M | `cargo test --offline -p sluice-daemon --test daemon_e2e` 的 `forged_correlation_and_policy_changes_cannot_rebind_an_intent`，128 字节上限、ASCII 字符集和同号异资源拒绝；`cargo test --offline -p sluice-cli` 的 `capture_result_redacts_nested_failure_details`；同上 Node 命令的 `a capture storm keeps at most four hello and replay ports in flight`、`a legacy task sent in place of hello cannot accept an unsent capture` |
| 08 hostile | V/M | `wire_queue_priority_sets_restores_and_keeps_legacy_pause` 验证 10,000 ID 整包拒绝，普通批次保留重复和未知 ID 语义；`cargo test --offline -p sluice-window` 的 `a_focused_editor_keeps_the_priority_shortcut`、`waiting_label_is_only_for_a_queued_priority_task` |

测试先行提交为 `c730517`、`7227cba`、`2e3c2da`。协议丢字段、无 relink 能力仍发捕获、并发重试超限、10,000 ID 被执行、假 hello 被当作接管成功、失败详情泄漏均观察到红测。焦点保护和同号异资源拒绝是复核时已通过的回归基线。

实现提交 `a2ec4cb`。六个包重跑 `cargo fmt -p <pkg> -- --check`、`cargo clippy --offline -p <pkg> --all-targets -- -D warnings`、`cargo test --offline -p <pkg> --quiet`，全部退出 0。core 18、IPC 31、CLI 72、manager 173、window 97、daemon 87，共 478 项通过。Node 266 项通过。 `scripts/package-webstore.py` 和 `git diff f715ce5 --check` 退出 0。 `z3 docs/roadmap/reports/core-wire.smt2` 退出 0，返回 `unsat / unsat / sat`。

**O** 独立分支验证，不包含 w3 管理器合并后的浏览器换链实机验收。 **L** 重启持久化仍归 w2。

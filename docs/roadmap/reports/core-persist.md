# Core persistence · w2

共同快照 37adc7a，分支 roadmap/u2。失败基线 34ee8ac。关联号与优先级复用现有 Manager 入口。新增进程内入口位于 manager/src/persist.rs，分别是 start_relink_session、relink_session_status、submit_relink_candidate。调用者需传入可信浏览器元数据，保存返回的会话引用，并将它附在用户明确选定的候选上。ManagerSink::new_batch 为新提交分配持久批次 ID，旧提交用原 ID 查询。

## 改动路径

- store/src/indexes.rs、lib.rs、tasks.rs 处理三个辅助索引、原子替换及版本一任务文件的可选 queue_priority。档位由 store 编解码，Rust TaskRecord 公共结构沿用原字段，避免跨所有权修改构造器。
- manager/src/actor.rs、persist.rs、identity.rs、priority.rs、batch.rs、recovery.rs 处理启动恢复、写盘、回放、换链身份及提交串行化。
- 共享文件 manager/src/lib.rs 增加进程内 actor 通道接线，batch_sink.rs 将既有适配器委托给 actor 的持久提交。manager 的公开旧签名保持兼容。
- manager/tests/{duplicates,priority,batch_sink,recovery}.rs、store/tests/tasks.rs 和 core-persist.smt2 提供回归证据。

## 验收

命令在独立临时 SLUICE_HOME、唯一 SLUICE_PIPE、SLUICE_NO_AUTOSTART=1、CARGO_BUILD_JOBS=2 下运行。管理器夹具使用假引擎，新增测试输入使用环回地址。

| ID | 标记 | 测试与证据 | 实际命令 | 结果 |
| --- | --- | --- | --- | --- |
| 04 关联号 | V | correlated_save_anyway_survives_restart、manager_04a_concurrent_same_correlation_and_strong_active、removed_correlated_task_is_not_restored，manager/tests/duplicates.rs | cargo test --offline -p sluice-manager --no-fail-fast | 通过。重放保持任务 ID，移除后生成新 ID |
| 04 崩溃边界 | V | capture_write_order_recovers_at_each_crash_boundary，manager/tests/duplicates.rs | cargo test --offline -p sluice-manager --test duplicates capture_write_order_recovers_at_each_crash_boundary | 通过。分别阻断索引替换、阻断任务替换、保留完整提交后重试。alias_receipt_is_not_acknowledged_when_index_write_fails 验证复用写盘失败不会回执成功 |
| 04 模型 | M | core-persist.smt2 | z3 docs/roadmap/reports/core-persist.smt2 | unsat、sat（crash-point 1）、unsat、unsat |
| 05 B 换链会话 | V | relink_session_survives_restart_without_capturing_the_next_download，manager/tests/recovery.rs | cargo test --offline -p sluice-manager --test recovery relink_session_survives_restart_without_capturing_the_next_download | 通过。确认恢复等待、拒绝缺引用的候选、身份变化返回 RestartLost、明确授权的新候选通过验证 |
| 09 B 批次账本 | V | batch_receipt_survives_manager_restart、unknown_row_from_legacy_store_is_unavailable，manager/tests/batch_sink.rs | cargo test --offline -p sluice-manager --test batch_sink | 3 通过。重放保留任务，旧未知行不可用，登记后可新建批次 |
| 08 C 档位 | V | queued_priority_survives_restart_without_reviving_pause；mixed_tiers_are_fifo_with_a_three_start_bound，manager/tests/priority.rs | cargo test --offline -p sluice-manager --no-fail-fast | 两条通过。重启保留档位和人工暂停。调度计数由新的内存调度器初始化 |
| 旧存储 × 新版 | V | queue_priority_documents_are_compatible_in_both_directions；correlation_index_prunes_and_corruption_does_not_lose_tasks，store/tests/tasks.rs | cargo test --offline -p sluice-store | 通过。缺档位按普通档处理，损坏关联索引独立降级 |
| 新存储 × 旧版模型 | M | queue_priority_documents_are_compatible_in_both_directions，模拟版本一旧结构读写，并检查检查点和加密请求 | cargo test --offline -p sluice-store | 通过。旧版模型能重写任务数据，忽略额外档位 |
| 合并后环回、真实客户端、系统断电 | L | 需要合并 w1 与 w2，并使用集成人的隔离重启夹具 | 未执行 | 下一位负责人为集成人 |

## 写入顺序与边界

关联号创建先持久分配任务 ID，再落关联号预留，最后原子写任务。只有任务仍在且请求指纹匹配的预留可回放。预留单独存在时启动会清理，重试可分配新 ID。批次的孤立预留视为 Unavailable，避免在无法确认时重建用户的批次行。换链消耗引用后才启动显式探测，候选提交时检查来源、标签、时限及任务身份，探测完成时复核任务修订及截止时间。失败可由用户新建会话。索引仅接收摘要、数字、任务 ID 与固定枚举。关联号通常保留 600 秒，最多 512 条。排队、检查、运行和合并中的任务保留关联号，恢复为排队的活动任务也受保护。到达上限时按时间和摘要决定可淘汰项，如果全部受保护则拒绝新回执预留。模型假设单 actor、同目录原子替换、任务 ID 永不复用，并限定在窗口、容量和存储完整性内。

复用既有任务的回执在 actor 同一轮写盘，Manager 在验证索引后才向调用者确认。索引写入失败时返回错误，已有任务仍保留。05 的持久入口是显式会话 API，旧 AwaitLink 路径没有迁移。集成人需接入新 API 才能从客户端看到恢复状态。

## 命令结果与待评审

- 两包 cargo fmt -p <crate> -- --check 与 cargo clippy --offline -p <crate> --all-targets -- -D warnings 均通过。git diff --check 通过。
- 首轮 Store 26 通过，Manager 180 通过、1 失败。第二轮 Store 30 通过，Manager 186 通过。
- TEST-DISPUTE 已由集成人接受。cc345a9 将旧的重启清空档位用例替换为 manual_pause_and_tuning_win_and_restart_preserves_priority，保留人工暂停、速度和连接数断言。
- w1 的相关接管应调用 Manager::capture_checked，重复查询应调用 Manager::check_duplicate。没有改 commands.rs 或协议和 UI。回退可让旧 reader 继续处理版本一任务，旧程序重新保存任务时可能去掉优先级。
- 独立评审待进行。

## 第二轮评审回执

以下以每行命令验证，全部使用离线模式、两编译任务和隔离的临时目录及管道。完整包测试为 cargo test --offline -p sluice-store --no-fail-fast 与 cargo test --offline -p sluice-manager --no-fail-fast。两包的 cargo fmt -p <crate> -- --check、cargo clippy --offline -p <crate> --all-targets -- -D warnings 与 git diff --check 通过。

| ID | 标记 | 测试 | 实际命令与结果 |
| --- | --- | --- | --- |
| 2a | V | malformed_and_oversized_indexes_leave_tasks_intact | cargo test --offline -p sluice-store --no-fail-fast，通过。三个索引覆盖损坏、截断、空文件、超 4 MiB 有效文档；批次空结果标记为不可核实 |
| 2b | V | completed_and_failed_correlations_replay_but_new_save_anyway_binds_new_task、removed_correlated_task_is_not_restored | cargo test --offline -p sluice-manager --no-fail-fast，通过。完成或失败记录仍在有效窗口时复用，移除后可重新捕获；另存使用新的关联号，新的回执在重启后仍可回放 |
| 2c | V | correlation_prune_preserves_active_tasks_and_orders_ties、active_task_replays_its_correlation_beyond_ttl_and_restart | 两包完整测试通过。时间相同用摘要排序，已运行任务跨重启保持映射 |
| 2d | V | concurrent_store_instances_publish_complete_index_documents | cargo test --offline -p sluice-store --no-fail-fast，通过。两个独立 Store 并发替换，读到的三个索引都是完整 JSON。短暂共享冲突重试已刷盘的临时文件。该测试验证文件完整性，两个 daemon 同时修改同一索引的读改写仍可能覆盖彼此 |
| 2e | V | removing_prioritized_task_leaves_no_priority_record | cargo test --offline -p sluice-manager --no-fail-fast，通过。移除任务文件同时去除内嵌档位 |
| 2f | V | auxiliary_files_omit_capture_and_relink_secrets、wiring_adapter_restores_only_task_ids_and_removes_markers | cargo test --offline -p sluice-manager --no-fail-fast，通过。扫描三个索引内容，另核对 w3 标记文档只含任务 ID 和截止时间 |
| 2g | V | clock_rollback_does_not_expire_a_correlation_early | cargo test --offline -p sluice-store --no-fail-fast，通过。时钟回拨不提前清除未过期回执，已观察到的过期状态通过原子清理保持 |
| 3 | V/L | wiring_adapter_restores_only_task_ids_and_removes_markers | cargo test --offline -p sluice-manager --no-fail-fast，通过。w3 trait 实际接线待合并 |
| 4 | M | queue_priority_documents_are_compatible_in_both_directions | cargo test --offline -p sluice-store --no-fail-fast，通过。旧版 serde 模型严格列出 version、view、request_enc、probe、variant、checkpoint、wish 七个字段，使用既有类型并忽略未知字段。用此模型完整重写时 queue_priority 丢失，恢复新版后档位回到普通，任务及检查点仍可加载。没有运行实际旧版二进制 |
| Z3 | M | core-persist.smt2 | z3 docs/roadmap/reports/core-persist.smt2，unsat、sat（crash-point 1）、unsat、unsat |

w3 的 SessionPersist trait 在本分支尚不存在。合并时，用 StoreSessionPersist::new(store.clone()) 替换内存实现。trait 三个方法分别直接转发至 StoreSessionPersist::save(self, id, deadline_ms)、StoreSessionPersist::load(self) 和 StoreSessionPersist::remove(self, id)。load 返回全部待清理任务 ID，截止时间留在标记文件中，w3 可按既有重启逻辑关闭等待。显式会话 API 继续使用独立的身份索引。第二轮没有编辑 recovery.rs。
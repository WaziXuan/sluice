# 06 交接回执 · 完整连接诊断

## 任务、快照与入口

第二批任务 06，分支 `roadmap/s06`，共同快照 `94c38d2`（`roadmap/batch1`）。已有提交依次为 `f172abb`（原生回归测试）、`5199661`（原生实现）、`38f1575`（扩展回归测试）、`e23c30e`（扩展实现）。接手后重新对 `e23c30e` 观察到无协议回复误报已连接、未检查误报失败。随后逐项复现缓存握手误用、旧宿主缺少新握手、序号缺失、安装 ID 误判、弹窗回复失序与命名管道忙误报。评审人将第一轮余下工作合入 `61c73c9`。第二轮测试及实现的验证见下方补充。

在扩展弹窗展开连接详情，点“运行完整检查”。结果显示检测时间、实际运行的扩展与桌面版本、自有桥、原生宿主、管道、后台、协议、版本和 NDM 兼容桥。可重新检查。连接失败时按原因查看修复步骤，亦可使用 Chrome 原生下载。桌面更新不会替换已加载的 Chrome 扩展。同协议的版本差异仍显示可用。

| 改动路径 | 入口 |
|---|---|
| `crates/cli/src/native/{diag,io,mod,tests}.rs`、`crates/cli/tests/{diag,host}.rs` | 原生消息 `diag`、既有 `hello` 能力列表、隔离子进程及假后台 |
| `extension/host.js`、`extension/lib/diag.js`、`extension/sw/diag.js`、`extension/background.js` | 原生消息收发、诊断报告投影、同意状态、受信任弹窗路由 |
| `extension/popup/{diag.js,popup.js,popup.html,popup.css}`、`extension/_locales/{en,zh_CN}/messages.json`、`scripts/package-webstore.py` | 弹窗诊断区、本地化、打包清单 |
| `extension/test/{diag.test.js,diag.smt2}` | 回归测试和状态模型 |

## 验收回执

以下证据来自 Node 模拟、Windows 上隔离的宿主子进程和假命名管道。Rust 命令均在 `CARGO_BUILD_JOBS=2`、`SLUICE_NO_AUTOSTART=1`、本次唯一的临时 `SLUICE_HOME` 和 `SLUICE_PIPE` 下运行。

| 验收编号 | 测试名 | 实际命令 | 结果 | 证据位置 |
|---|---|---|---|---|
| 06A | `diag: missing host, forbidden, timeout, daemon stopped and protocol mismatch map to stable codes and repairs`；`diag: a reply without a valid protocol is malformed and never reported as connected`；`diag: an older hello cannot override a failed or incomplete fresh diagnosis`；`service worker: after consent but before any run, diagStatus reports unchecked not a failed daemon`；`host_diag_missing_daemon_and_bad_protocol_return_safe_codes`；`busy_pipe_and_timeout_after_open_have_distinct_reachability` | `node --test extension/test/*.test.js`、`cargo test --offline -p sluice-cli` | 通过。覆盖未授权、无宿主、管道忙、超时、畸形、有无后台。旧宿主只读复检测试覆盖在线 → 离线 → 重连成功 | `extension/test/{diag,connection}.test.js`、`crates/cli/src/native/diag.rs`、`crates/cli/tests/{diag,host}.rs` |
| 06B | `pairing: old ext ignores extra features field from new host hello`；`hello_json_keys_are_exact_superset_and_other_replies_omit_features`；`service worker: an older host is checked with a fresh read-only hello`；`diag: healthy native reply becomes a full safe report with separated bridges` | `node --test extension/test/*.test.js`、`cargo test --offline -p sluice-cli` | 通过。旧扩展继续用 hello，新扩展对旧宿主本次只读复检，版本不同但同协议仍可用 | `extension/test/{connection,diag}.test.js`、`crates/cli/src/native/tests.rs` |
| 06C | `diag: NDM listening or busy is never reported as own bridge connected`；`diag: install source requires browser evidence in addition to the store ID`；`host_diag_reports_healthy_daemon_and_separates_ndm_bridge` | `node --test extension/test/*.test.js`、`cargo test --offline -p sluice-cli` | 通过。注入 NDM 监听状态与自有桥断开组合，分别显示。Chrome 安装类型来自模拟的浏览器元数据，需实机验证。后台不可用时原生宿主只能将 NDM 状态标为未检测到 | `extension/test/diag.test.js`、`crates/cli/tests/diag.rs` |
| 06D | `service worker: diagStatus and diagCheck do nothing before consent and reject non-extension senders`；`service worker: diagCheck launches one diag request, stores report, coalesces concurrent calls and leaves no heartbeat`；`popup diag panel: replaces DOM collections and discards an outstanding reply after revocation`；`locales: diag* keys match across zh_CN and en and cover repairs, states and fallback` | `node --test extension/test/*.test.js` | 通过。无授权原生请求、请求嗅探和下载调用均为零。诊断没有持续定时器。文案语义已人工比对，自动检查覆盖键和值的存在 | `extension/test/diag.test.js`、`extension/_locales/{en,zh_CN}/messages.json` |

实际命令与结果

- `cargo fmt -p sluice-cli -- --check`、`cargo clippy --offline -p sluice-cli --all-targets -- -D warnings` 均通过。 `cargo test --offline -p sluice-cli` 通过 65 项，0 失败、0 忽略。
- `node --test extension/test/*.test.js` 通过 193 项，0 失败、0 跳过。
- `python scripts/package-webstore.py` 通过，ZIP 位于工作树的 `target/`。
- `git diff --check` 和 `git diff --exit-code roadmap/batch1 -- Cargo.toml Cargo.lock crates/core extension/manifest.json` 均通过。

## 握手样例与兼容矩阵

下列样例只列诊断所需字段。宿主返回固定检查代码，扩展将代码映射到本地化操作说明。

```json
{"seq":1,"cmd":"diag","version":1,"ext_version":"0.1.5"}
{"seq":1,"reply":"diag","protocol":1,"own_bridge":"connected","ndm_bridge":"idle","app_version":"0.2.0","ext_version":"0.1.5","capture":"ask","features":["hello","capture","get","show_window","summary","summaries","task_action","diag"],"checks":[{"id":"host_binary","status":"ok","code":"HOST_OK"},{"id":"pipe_reachable","status":"ok","code":"PIPE_OK"},{"id":"daemon_answering","status":"ok","code":"DAEMON_OK"},{"id":"protocol_compat","status":"ok","code":"PROTOCOL_OK"},{"id":"version_compare","status":"ok","code":"VERSION_DIFF_COMPAT"},{"id":"ndm_bridge","status":"ok","code":"NDM_IDLE"}]}
{"seq":2,"cmd":"hello","version":1}
{"seq":2,"reply":"hello","version":1,"app_version":"0.1.9","capture":"ask","capture_min_bytes":2097152,"capture_skip_ext":[]}
```

| 扩展 | 宿主 | 行为 |
|---|---|---|
| 旧 | 新 | hello JSON 字节沿用第一批，diag 能力只在 diag 回复中列出 |
| 新 | 旧 | 收到未知命令错误或 hello 样式回应后，在同次检查另开连接发一条只读 hello。缺失的能力字段按空列表处理 |
| 新 | 新，同协议，版本不同 | 接管开启时为可用，关闭时显示接管已关闭。显示版本兼容说明 |
| 新 | 协议不兼容 | 显示协议错误和更新提示 |
| 新 | 回复缺失、畸形或后台不可用 | 显示对应诊断失败，不继承旧握手。可重新检查或走 Chrome 下载 |

## 失败、竞态、隐私与模型

- `diag` 使用现有同用户 IPC 客户端，对后台发只读 Hello 和 BridgeStatus。不存在后台时不启动桌面。无握手仅显示未检测到或未连接；没有独立端口探测。扩展宿主请求有界，检查同序号。撤回同意取消报告的应用资格，重授后旧回复无法覆盖新报告。
- Worker 内存只保存最近一次报告及检测时间。配置或进程没有共享诊断历史。另一份扩展的提示源于 Chrome 下载事件的已知扩展归属，只在当前浏览器配置的会话存储保留标记，撤回授权清除。没有把监听端口当作扩展在使用的依据。
- `z3 extension/test/diag.smt2` 返回 `unsat, unsat, unsat, sat, sat, sat`。三项反证分别验证连接证据、过期结果和撤回。故意让 NDM 监听推出自有桥已连接得到 `sat`。后两个 `sat` 证明新旧两条握手路径可达。假定 JS 同步转换原子完成、计数不回绕，模型将传输和身份校验作为输入。配对测试为 `diag tracker: rejects stale reply, revoke/regrant race, and requires consent`、`diag: NDM listening or busy is never reported as own bridge connected`、`service worker: diagnosis ignores frames without the outstanding sequence` 与旧宿主只读复检测试。
- 同一 Z3 程序运行 `extension/test/reload.smt2`、`extension/test/connection.smt2`、`scripts/check-navigation.smt2`、`scripts/check-release.smt2`，输出均符合预期，含故意保留的反例。

## 合并、回退与未验证项

- 集成人可按上述四个历史提交和本轮未提交差异合并。回退可移除弹窗诊断入口、相关消息路由和宿主 diag 能力。无持久任务结构迁移。
- **Later batch**：桌面“设置 → 浏览器”和按桌面配置展示最后一次成功握手。可选端到端测试下载未实现，本轮诊断只发只读消息、不创建下载文件。
- **Needs real machine**：Chrome 实际安装类型、两种发行渠道及多配置并存、真实弹窗键盘和深色模式、Chrome 到已注册宿主及用户守护进程、真实 NDM 环境。模拟的 NDM 活动状态不可作为实机证据。
- **结构申请 / 测试争议**：无。独立评审待定。

## 第二轮评审回执

基于 `61c73c9`。先跑新增测试，观察到旧 hello 字节多出能力项、未知命令与 hello 样式响应都缺少复检、撤回后端口和定时器仍存活、诊断透传形似能力名的管道名和形似版本的用户名，以及后台自由文本误触发协议错误。端口监听与来源隔离测试补强已有保护，监听夹具在修复前已通过。Git 暂存再次因工作树 `index.lock` 权限失败，第二轮测试和实现留在工作树。Rust 新增的 hello 样本位于 `crates/cli/tests/fixtures/batch1-hello.json`。

**TEST-DISPUTE（已由第二轮要求解决）**。第一轮测试要求 hello 广告 `diag`，与第二轮要求 hello 字节保持第一批一致相冲突。测试保留精确比较并恢复第一批的预期值。对 `diag` 能力的断言放在原生 `diag` 回复测试里。

| 评审项 | 测试名 | 实际命令 | 结果 |
|---|---|---|---|
| 1 · NDM 与自有桥 | `host_diag_external_listener_cannot_establish_either_bridge`、`host_diag_reports_healthy_daemon_and_separates_ndm_bridge`、`diag: NDM browser activity without a daemon handshake says detected, never not installed` | `cargo test --offline -p sluice-cli`、`node --test extension/test/*.test.js` | 通过。隔离 TCP 监听夹具未收到连接，原生回复为自有桥断开与 NDM 未检测到。IPC 返回 NDM 浏览器握手数时才会显示 NDM 已连接。浏览器另外有扩展活动证据时只加活动提示 |
| 2 · 泄漏扫描 | `host_diag_failure_frames_exclude_environment_and_daemon_canaries`、`diag: failure reports exclude path, pipe, username and URL-query canaries` | `cargo test --offline -p sluice-cli`、`node --test extension/test/*.test.js` | 通过。Rust 扫描实际响应 JSON，涵盖管道忙、后台超时、畸形和后台停止。宿主缺失时 Chrome 收不到原生 JSON，由 Node 对扩展生成的报告覆盖。Node 五类都检查路径、管道、用户名和查询串 |
| 3 · 端口与心跳 | `service worker: full-check ports close on reply, timeout and consent revoke without a heartbeat`、`popup diag panel: run button shows busy state, ignores stale replies and handles unauthorized report` | `node --test extension/test/*.test.js` | 通过。并发只开一个端口，每个端口只关闭一次，成功、超时和撤回后活动超时数归零，模拟弹窗停止请求后无 interval 或 alarm |
| 4 · 字节与兼容 | `host_hello_matches_batch1_bytes`、`service worker and popup: both legacy diag responses show unsupported and require a fresh hello` | `cargo test --offline -p sluice-cli`、`node --test extension/test/*.test.js` | 通过。比较第一批 JSON 样本的确切字节，验证两类旧宿主回应显示兼容提示，拒收缺序号和旧序号的握手 |
| 5 · 调用来源与同意 | `service worker: diagStatus and diagCheck do nothing before consent and reject non-extension senders`、`service worker: revoking consent clears the diag report and late diag replies are ignored` | `node --test extension/test/*.test.js` | 通过。覆盖内容脚本、无扩展 ID 的网页、ID 或 URL 单独伪匹配、撤回及迟到响应 |

第二轮实际运行 `cargo fmt -p sluice-cli -- --check`、`cargo clippy --offline -p sluice-cli --all-targets -- -D warnings` 和 `cargo test --offline -p sluice-cli`，通过 68 项 Rust 测试。 `node --test extension/test/*.test.js` 通过 197 项，0 跳过。 `z3 extension/test/diag.smt2` 得到 3 个 `unsat` 和 3 个 `sat`。打包、差异空白检查及冻结文件检查通过。真实 Chrome、真实 NDM 和安装类型仍待实机验证。

下列样例分别展示第一批兼容的 hello、新宿主在后台停止时的诊断，以及触发旧宿主降级的两种回应。扩展会在新的 hello 请求取得匹配序号的回复后才显示基本连接状态。

```json
{"seq":1,"cmd":"hello","version":1}
{"app_version":"0.2.0","capture":"ask","capture_min_bytes":2097152,"capture_skip_ext":["txt"],"features":["hello","capture","get","show_window","summary","summaries","task_action"],"reply":"hello","seq":1,"version":1}
{"seq":2,"cmd":"diag","version":1,"ext_version":"0.1.5"}
{"seq":2,"reply":"diag","protocol":1,"own_bridge":"disconnected","ndm_bridge":"unknown","app_version":null,"ext_version":"0.1.5","capture":null,"features":["hello","capture","get","show_window","summary","summaries","task_action","diag"],"checks":[{"id":"host_binary","status":"ok","code":"HOST_OK"},{"id":"pipe_reachable","status":"fail","code":"PIPE_NOT_FOUND"},{"id":"daemon_answering","status":"fail","code":"DAEMON_NOT_RUNNING"},{"id":"protocol_compat","status":"ok","code":"PROTOCOL_OK"},{"id":"version_compare","status":"unknown","code":"APP_VERSION_UNKNOWN"},{"id":"ndm_bridge","status":"unknown","code":"NDM_UNKNOWN"}]}
{"seq":2,"reply":"error","error":{"kind":"invalid_input","message":"Unknown command: diag"}}
{"seq":2,"reply":"hello","version":1,"app_version":"0.1.9","capture":"ask"}
```

| 组合 | 第二轮核对结果 |
|---|---|
| 第一批扩展 + 新宿主 | 同一 Hello 夹具的 JSON 字节与第一批一致 |
| 新扩展 + 旧宿主（未知命令） | 显示宿主不支持完整诊断，独立 hello 成功后显示基本连接状态 |
| 新扩展 + 旧宿主（hello 样式） | 同样进入降级流程。独立 hello 失败时显示未连接，忽略诊断请求的旧 hello |

| 状态 | zh_CN | en |
|---|---|---|
| `diagHostUnsupported` | 此宿主不支持完整诊断 | Diagnosis not supported by this host |
| `diagNdmUnknown` | 未检测到 | Not detected |
| `diagNdmDetected` | 曾在此浏览器中检测到 Neat Download Manager 扩展活动。 | Neat Download Manager extension activity was detected in this browser. |
| `diagOwnDisconnected` | 未连接 | Not connected |

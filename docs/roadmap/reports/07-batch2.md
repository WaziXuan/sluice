# 07 交接回执 · 按网站接管（第二批）

> **状态：扩展侧规则、暂停与两条接管路径已接线并通过自动化；直接／询问覆盖的核心决策已实现但「不生效」——需要后端支持（见 STRUCTURE-REQUEST 与 INTEGRATOR-NOTE）；管理器接入为后续批次（集成人）；真机 Chrome 未验证。**

## 1. 任务号 / 模块 / 共同快照

- **任务号 / 模块**：07 · 让接管方式记住网站（扩展规则层、弹窗、两条接管路径的统一判断；管理器侧纯策略模块）
- **分支 / 共同快照**：`roadmap/s07`，基线 `roadmap/batch1`（`cc58fef`）
- **提交记录**（`git log --oneline roadmap/batch1..HEAD`）：
  - `19bb444` `Add failing tests for site rules`
  - `35c0b16` `Implement site rules store, shared capture decision and manager site policy`
  - `3500267` `Add popup site rules section, locale keys and package whitelist entries`
  - `f3f5ad7` `Apply self-review fixes: CDN tab fallback, unsupported overrides disabled, consent race, remove dead code`
  - `634a2ac` `Defer global mode and filters to the manager; extend Z3 model and truth-table tests`
  - `599b58e` `Format site_policy, make module public for reuse, satisfy clippy`

## 2. 改动路径与入口

| 路径 | 说明 |
|---|---|
| `extension/lib/sites.js`（新增，287 行） | 纯规则库（无 `chrome.*`）：`normalizeHost`、`hostOfUrl`、`initiatingSite`、`normalizeRules`/`normalizePolicy`/`sanitizePause`、`pauseRemaining`/`evaluatePause`、`unknownOriginRestricted`、`updateRule`/`deleteRule`、`buildSiteDecision`（SiteDecision 真值表）、`createSiteStore`（`chrome.storage.local` 上串行读写，读取时每次校验暂停）。常量 `PAUSE_MS = 15 min`、`PAUSE_CLOCK_SKEW_MS = 5 s`、`RULE_MODES`、`EFFECTIVE_MODES`、`DEFAULT_POLICY`。 |
| `extension/sw/sites.js`（新增，151 行） | Service Worker 服务：读策略 + `connTracker.current()` 的全局模式 + 授权，生成 `captureContext`；`viewFor(host)` 给弹窗/页内面板；`setRuleForTab`/`deleteRuleForTab`/`pause`/`resume`/`clearPreferences`（只接受 tabId，主机名由后台从 tab URL 得出，弹窗不能指定任意主机）。`SITE_OVERRIDE_FEATURE = 'site_override'`。 |
| `extension/lib/capture.js`（+43 行） | 新增 `autoDecision(ctx)`：两条自动接管路径共用的唯一判断（Alt → 授权 → 暂停 → 本站拒绝 → 来源不明受限 → 其余交给管理器终判）。既有 `decideCapture`/`runCapture` 未改。 |
| `extension/background.js`（+57/−4 行） | `createSiteService(...)` 接线；`handleDownload`（onCreated 路径）与 `directClick`（直链提前路径）都调用 `sites.captureContext` + `autoDecision`；`getState`/`popupState` 返回 `site` 视图；新增仅限自有弹窗页面、且在授权门禁之后的 5 个消息：`siteSetRule`、`siteDeleteRule`、`sitePause`、`siteResume`、`siteClearPreferences`。 |
| `extension/popup/sites.js`（新增，218 行） | 弹窗“本站”区块：显示主机、有效方式与原因；选择跟随全局／直接接管／每次询问／留给 Chrome；暂停 15 分钟与立即恢复（本地秒级倒计时，仅 `setTimeout` 链，弹窗关闭即停）；删除本站偏好。后端不支持覆盖时 `direct`/`ask` 选项禁用并标注“暂未生效”。 |
| `extension/popup/popup.html`、`popup.js`、`popup.css`（+22/+22/+60 行） | `#siteSection` 独立区块（位于 `#foot` 之前，与悬浮按钮开关互不影响）；`fillSiteLabels` + `initSiteSection` 接线；`connectionCheck` 之后刷新一次站点视图（全局模式来自 hello）；平表面、1 px 描边、`:focus-visible`、`overflow-wrap: anywhere`、无蓝紫、无渐变、沿用全局 reduced-motion。 |
| `extension/_locales/{en,zh_CN}/messages.json`（各 +23 key） | 仅新增 `site*` 前缀 key，两语言 key 集合相等，无感叹号。 |
| `scripts/package-webstore.py`（+3/−3 行） | 白名单加入 `lib/sites.js`、`sw/sites.js`、`popup/sites.js`。 |
| `extension/test/sites.test.js`（新增，522 行，13 项） | 主机的规范化/反例、发起站点（CDN 不作站点、tab 已是文件主机时回退 referer、未知来源）、策略清洗、规则增删、决策真值表与单调性穷举、暂停到期/回拨/损坏、存储与服务线程重启/时钟变化、授权撤回与清除数据区分偏好/记录、`autoDecision` 顺序与破坏变体捕获。 |
| `extension/test/sites-bg.test.js`（新增，545 行，10 项） | 后台集成（`background.js` + 模拟 `chrome.*`，独立子进程）：07A/07B/07C/07D 场景、伪造消息拒绝、无不支持覆盖、CDN tab 回退。 |
| `extension/test/sites-ui.test.js`（新增，216 行，5 项） | 弹窗区块行为、禁用未支持选项、倒计时格式、双语 key、CSS 规则与 `#siteSection` 不在 `#foot` 内。 |
| `extension/test/site-rules.smt2`（新增，189 行） | Z3 模型：5 条不变量（unsat）+ 2 个破坏变体（sat）+ 1 个原有破坏变体（sat）。 |
| `crates/manager/src/site_policy.rs`（新增，737 行，10 个测试） | 纯策略模块：`SiteRule`、`RuleSource`、`EffectiveMode`、`BypassReason`、`SiteDecision`（含 `as_str` 线名）、`Pause`、`SitePolicyInput`、`normalize_host`、`pause_active`、`decide`。**未接入 `capture.rs`**（04 所有）。 |
| `crates/manager/src/lib.rs`（+1 行） | `pub mod site_policy;`（模块需被 `pub` 以便集成人/09 复用；仅此一行）。 |

未改动：`crates/core`、根 `Cargo.toml`、`Cargo.lock`、`extension/manifest.json`、`crates/manager/src/{commands,actor,capture}.rs`、其他模块文件。无新依赖、无新 Chrome 权限。

## 3. 用户现在从哪一步进入，看到什么，下一步做什么

- 打开弹窗（有授权、当前标签是 `http(s)` 页面）：在页面列表下方看到“本站”区块：当前主机（仅主机名）、有效方式 · 来源（如“留给 Chrome · 本站规则”）、原因（如“本站的下载留给 Chrome”）。
- “本站接管方式”下拉选择：跟随全局 / 直接接管 / 每次询问 / 留给 Chrome。当前后端未宣告 `site_override`：直接接管与每次询问显示为禁用并标注“暂未生效”，规则仍会保存但不生效；“留给 Chrome”和“跟随全局”立即可用。
- 按钮：“暂停自动接管 15 分钟”（全局、临时，立即对所有网站生效，不影响正在下载的任务），暂停中显示“剩余 mm:ss”与“立即恢复”；有本站规则时显示“删除本站偏好”。悬浮按钮开关仍在页脚，独立于本站规则。
- 下一步：在“设置 → 接管方式”里切到关闭后再重新打开弹窗，可看到本站视图变为“关闭 · 全局设置”并给出原因；暂停到期后本站规则自动恢复（弹窗重新打开或倒计时结束时重读存储）。

## 4. 验收编号 → 测试名 → 实际命令 → 结果 → 证据位置

所有命令均在 `.` 下执行；全量扩展测试 `node --test extension/test/*.test.js` → **195/195 通过（0 fail, 0 skipped, 0 todo）**，其中本任务新增 28 项（`sites.test.js` 13、`sites-bg.test.js` 10、`sites-ui.test.js` 5）；基线为 168。Rust：`cargo test --offline -p sluice-manager` → 43 + 22 + 27 + 7 全部通过，其中 `site_policy` 10 项。

| 验收编号 | 测试名 | 实际命令 | 结果 | 证据位置 |
|---|---|---|---|---|
| 07A A 站留给浏览器、B 站仍默认、共用 CDN 按发起站点、多标签不串、跳转、同名子域不扩大 | `07A: A leaves to Chrome, B still taken, shared CDN follows the initiating site, multi tabs do not cross`; `07A: redirects keep the initiating site; a download with no tab uses the observed request tab`; `07A: unknown origin goes to Chrome when it would bypass an explicit site deny`; `07 initiating site: top-level page, never the CDN; unknown stays unknown`; `07 initiating site: a tab already showing the file host (a CDN) falls back to the page that linked it`; `07: a download whose tab already shows the file host still uses the page that linked it` | `node --test extension/test/sites.test.js extension/test/sites-bg.test.js` | pass | `extension/test/sites.test.js:L52,L485`; `extension/test/sites-bg.test.js:L137,L192,L220,L500` |
| 07B 全局关闭、Alt、POST、无痕、扩展发起、未知大小、小文件：不被站点规则抬高权限、不出现两份 | `07B: global off, Alt, POST, incognito, extension-initiated, unknown size, small files are never raised by a site rule`; `07B: without the site_override host feature, ask/direct rules are stored but never applied`; `decision truth table: autoDecision order (Alt -> consent -> pause -> site deny -> defer) for both takeover paths`; `07D: the direct-link early path and onCreated share the same decision (no double takeover after a bypass)`（含 global off 直链回退仅一份） | `node --test extension/test/sites.test.js extension/test/sites-bg.test.js` | pass | `extension/test/sites-bg.test.js:L233,L465`; `extension/test/sites.test.js:L388`; `L370`(bg) |
| 07C 暂停前后、手动恢复、重启、系统时钟变化；显示剩余时间；恢复原规则；不改正在下载的任务；暂停 15 分钟；损坏/超 15 分钟/大回拨不永久或负数 | `07C: pause 15 minutes, remaining time, expiry, manual resume, corrupt/rollback pauses, running tasks untouched`; `07 pause: absolute expiry, validated on every read; never permanent or negative`; `07 store: pause and resume, service-worker restart and clock change`; `07 popup: active pause shows remaining time, a Resume button, and no Pause button`; Rust `pause_is_bounded_validated_and_never_negative`, `active_pause_is_global_and_expiry_restores_rules` | `node --test extension/test/sites-bg.test.js extension/test/sites.test.js extension/test/sites-ui.test.js`; `cargo test --offline -p sluice-manager site_policy` | pass | `extension/test/sites-bg.test.js:L301`; `extension/test/sites.test.js:L249,L289`; `extension/test/sites-ui.test.js:L144`; `crates/manager/src/site_policy.rs` tests |
| 07D 关闭本站按钮后接管仍可用、关闭自动接管仍能主动选视频；提交覆盖两条接管路径的策略真值表 | `07D: hiding the floating video button is independent from takeover; global off still allows a manual video pick`; `07D: the direct-link early path and onCreated share the same decision (no double takeover after a bypass)`; `decision truth table: monotonicity`; `decision truth table: autoDecision order ...`; `decision truth table: the same enumeration catches the broken variant (site direct beats global off)`; Rust `site_policy_truth_table_is_monotone`, `site_direct_and_ask_never_beat_global_off`, `unknown_origin_follows_global_or_leaves_to_browser_when_restricted` | `node --test extension/test/sites*.test.js`; `cargo test --offline -p sluice-manager site_policy` | pass | `extension/test/sites-bg.test.js:L432,L370`; `extension/test/sites.test.js:L136,L388,L459`; `crates/manager/src/site_policy.rs` |
| 弹窗：当前主机、有效方式、原因；跟随/直接/询问/留给 Chrome；暂停/恢复/删除；偏好与悬浮按钮独立；键盘、深色、reduced motion、无蓝紫 | `07 popup: shows the current host, effective mode and reason in plain text`; `07 popup: choosing a mode sends siteSetRule; pause, resume and delete send their messages`; `07 popup: labels and all site* locale keys exist in both languages, no exclamation, no jargon`; `07 popup: site CSS is flat, keyboard focusable, wraps long hosts and respects reduced motion` | `node --test extension/test/sites-ui.test.js` | pass | `extension/test/sites-ui.test.js:L71,L112,L170,L196` |
| 规则只存主机+枚举、暂停只存绝对到期、授权撤回不执行、清除数据区分偏好与访问记录、伪造消息拒绝 | `07 rules store only host + enum; delete removes the site only`; `07 store: revoking consent stops applying rules; clearing data separates preferences from records`; `07: forged site messages from a content script or without consent are rejected`; `07 policy normalization: only exact-host keys and known modes survive` | `node --test extension/test/sites.test.js extension/test/sites-bg.test.js` | pass | `extension/test/sites.test.js:L84,L112,L340`; `extension/test/sites-bg.test.js:L515` |
| 形式化模型（单调性、暂停到期/回拨、site browser 拒绝、无不支持覆盖、未知来源受限；两个破坏变体必须被捕获） | `inv1_monotonicity`、`inv2_pause_expiry_and_skew`、`inv3_site_browser_declines`、`inv4_unsupported_override_no_effect`、`inv5_unknown_origin_restricted_goes_to_browser`（unsat）；`broken_expired_pause_still_applies`、`broken_site_direct_beats_global_off`（sat） | `z3 extension/test/site-rules.smt2` | exit 0，5×unsat + 2×sat | `extension/test/site-rules.smt2` |
| 既有 Z3 模型未被破坏 | reload / connection / navigation / release 四份逐条比对原预期 | `z3.exe extension/test/reload.smt2 extension/test/connection.smt2 scripts/check-navigation.smt2 scripts/check-release.smt2`（逐个运行） | 输出与基线一致（reload 2×sat+6×unsat；connection 4×unsat+4×sat+2×unsat；navigation 3×unsat；release 1×sat+3×unsat） | 上述文件 |
| 打包白名单与双语包 | zip 含 `lib/sites.js`、`sw/sites.js`、`popup/sites.js`，共 35 条目；manifest 校验权限集未变 | `python scripts/package-webstore.py` | 生成 `target/sluice-chrome-store-0.1.5.zip`，exit 0 | `scripts/package-webstore.py` |
| Rust 交付检查 | `cargo fmt -p sluice-manager -- --check`；`cargo clippy --offline -p sluice-manager --all-targets -- -D warnings`；`cargo test --offline -p sluice-manager`（`CARGO_BUILD_JOBS=2 SLUICE_NO_AUTOSTART=1`） | 同左 | fmt exit 0；clippy exit 0；test 43+22+27+7 全过 | — |
| 空白检查 | `git diff --check roadmap/batch1..HEAD` | 同左 | 空输出，exit 0 | — |

### Z3 模型假设与对照表

- **模型假设**：
  1. 单次原子快照 `(consent, safety, alt, global_mode, pause, host, rule)`；并发读写由 JS 存储的串行化（`createSiteStore`）保证，不在 SMT 内展开；
  2. 主机已规范化、精确匹配（不扩大到子域）；`restrict_unknown` 对应“策略中至少存在一条 browser 规则”；
  3. `now_ms` 为正整数毫秒；暂停看门狗 `PAUSE_CLOCK_SKEW_MS = 5000`；
  4. 显式手动操作（右键发送、弹窗选视频）不在模型内；模型覆盖 `directClick` 与 `onCreated` 两条自动路径；
  5. 全局模式与大小/类型过滤是管理器终判（扩展将非本地阻断的捕获以 `explicit:false` 上送），模型中的 `take`/`decide_mode` 描述的是合并后语义，实现上扩展只做其中的本地子集（见第 5 节）。

| Z3 检查（结果） | 对应实现 | 对应测试 |
|---|---|---|
| inv1 单调性（unsat） | `lib/sites.js:buildSiteDecision`（L159）、`lib/capture.js:autoDecision`（L67）、`site_policy.rs:decide`（L186） | JS `decision truth table: monotonicity`、`decision truth table: autoDecision order ...`；Rust `site_policy_truth_table_is_monotone` |
| inv2 暂停到期/损坏/大回拨（unsat） | `lib/sites.js:pauseRemaining`（L123）、`site_policy.rs:pause_active`（L159） | JS `07 pause: absolute expiry...`、`07 store: pause and resume...`；Rust `pause_is_bounded_validated_and_never_negative` |
| inv3 site browser 必拒绝（unsat） | `buildSiteDecision`、`decide` | JS `07A: ...`；Rust `site_rule_browser_always_leaves_to_browser` |
| inv4 无不支持覆盖（unsat） | `buildSiteDecision` 的 `override-unsupported` 分支、`sw/sites.js:SITE_OVERRIDE_FEATURE` | JS `07B: without the site_override host feature...`；Rust `site_ask_and_direct_only_apply_with_backend_support` |
| inv5 未知来源+本站拒绝→Chrome（unsat） | `lib/sites.js:unknownOriginRestricted`（L139）、`buildSiteDecision`、`decide` | JS `07A: unknown origin goes to Chrome...`、`07A`（bg） |
| broken_expired_pause（sat） | 故意破坏 `pauseRemaining`/`pause_active`（不做到期检查） | JS `07 pause: absolute expiry...`（到期=0） |
| broken_site_direct_beats_global_off（sat） | 故意破坏 `buildSiteDecision`/`decide`（site direct 先于 global off） | JS `decision truth table: the same enumeration catches the broken variant (site direct beats global off)`；Rust `site_direct_and_ask_never_beat_global_off` |

## 5. 失败与竞态场景 / 权限和隐私检查

自审（换角度重读 diff）发现并先写失败测试再修复的问题：

1. **tab 已显示文件主机（CDN 直连/下载页）时把 CDN 当站点**：`initiatingSite` 增加了 `fileUrl`，当 tab URL 与文件主机相同且 referer 指回真实页面时取 referer（`sites.test.js:L485`、`sites-bg.test.js:L500`）。无 referer 时仍取 tab 主机（用户就在那个页面点下载）。
2. **无后端支持时弹窗把 `direct/ask` 当可用选项**：改为禁用并标注“暂未生效”（`sites-ui.test.js` 断言 `option.disabled`）。
3. **`directClick` 读取票据期间授权被撤回**：之前会继续走 `downloads.download` 回退；现在直接返回 `{}`，让内容脚本重放原始链接点击（与 `handleDownload` 的授权撤回行为一致）。
4. **缓存 hello 的全局模式可能过期**（桌面端切回接管后仍被本地拦截）：最终设计为全局模式与大小/类型过滤都交给管理器终判，扩展只在本地执行它自己知道的事实（授权、Alt、暂停、本站拒绝、未知来源受限），因此不存在“过期全局模式”这一状态；`site_override` 特性名只在后端真正能执行时才会宣告。对应测试 `07B: global off...`（declared → 0 取消，浏览器保留下载）与 `07D` 穷举（`globalMode` 改变不影响本地是否上送）。
5. **弹窗设置规则后站点视图未随连接检查刷新**：`init` 在首次 `connectionCheck` 后补一次 `refresh()`。
6. **`setInterval` 违反既有 03D 测试**：倒计时改为 `setTimeout` 链，到期自停（恢复 `03D: no setInterval in shipped extension JS` 通过，未改测试）。
7. **`siteSummaryFor` 重复实现**（与 `sw/sites.js:viewFor` 重叠）：删除死代码。

其余已覆盖的失败/竞态场景：
- **服务线程休眠/重启**：暂停与规则只存于 `chrome.storage.local`（`sitePolicy`），每次读取都重新校验；重启后新 `createSiteStore` 仍得到同一绝对到期（`07 store: pause and resume...`）。到期时间过 15 分钟或 `setAt` 在未来超过 5 秒的“回拨”都被判为无效暂停（不永久、不负数）。
- **计时器与弹窗关闭**：倒计时仅存在于弹窗页面，`pagehide`/`stop()` 清理；后台不轮询（保持 03D 无轮询约束）。
- **伪造消息**：`site*` 消息仅接受 `ownPage`（扩展自有页面的 `sender.url` 以 `chrome.runtime.getURL('')` 开头），且位于授权门禁之后；弹窗只传 `tabId` 与枚举，主机名由后台从 `chrome.tabs.get(tabId).url` 得出；内容脚本的 `siteSetRule`/`sitePause`/`siteClearPreferences` 一律 `{ ok:false }`（`sites-bg.test.js:L515`）。
- **存储内容**：`sitePolicy` 只含 `{version, rules:{host: enum}, pause:{until, setAt}}`；测试断言存储 JSON 不含 `http` 和路径（`sites-bg.test.js` 末段）。
- **隐私**：不记录 URL/查询串/路径/Cookie；`getState`/`popupState` 的 `site` 视图只有主机名、枚举、计数；`sites-bg.test.js` 复用了既有的 `sites.test.js` 无泄露断言（`JSON.stringify(stateScript).includes('https://') === false`）。

权限与隐私检查：
- `manifest.json` 未改；无新 Chrome 权限、无新依赖、无网络请求、无遥测。
- 站点规则不降低保护要求：`browser` 只在合并语义下更严格；`direct/ask` 在无后端支持时不生效；全局关闭优先于一切站点规则；Alt 一次性绕过优先于站点规则（`autoDecision` 先判 `altHeld`）。
- 清除数据区分：`siteClearPreferences` 只删 `sitePolicy`（规则+暂停），不碰 `hiddenSites`（悬浮按钮偏好）、`floating`、任务或 session；测试断言其他偏好保留。

## 6. 兼容旧端与回退方法

- **旧端（未宣告 `site_override` 的 sluice-host/manager）**：规则与暂停照常保存和展示；`browser` 拒绝立即生效；`direct/ask` 规则保存但不生效（弹窗禁用并标注），自动捕获仍按全局模式执行。`features` 缺字段按不支持处理（`hasFeature`）。
- **旧数据**：`chrome.storage.local` 无 `sitePolicy` 时按 `DEFAULT_POLICY` 处理；`normalizePolicy` 丢弃未知枚举、非主机键、无名暂停，不修复为猜测值（`07 policy normalization...`）。
- **回退**：删除 `sitePolicy` 键即可清除所有站点规则与暂停；或回退分支提交。无持久化格式迁移、不触碰任务/检查点。`manifest.json` 未变，旧版扩展与新版本共存无冲突。
- **未发起任何 git push、分支切换、rebase 或 reset。**

## 7. 未验证项 / 依赖的结构申请 / 下一位负责人

### 未验证项（需后续批次或隔离实机）
- **真机 Chrome / Windows**：真实弹窗渲染、悬浮按钮与本站区块的前后关系、键盘 Tab 顺序、NVDA 播报、系统深色、`prefers-reduced-motion`、真实 `chrome.downloads` 与 `directClick` 行为均未在实机验证（Node 模拟只证明逻辑分支）。需要实机环境按 07A–07D 与 J01/J02/J08 实测。
- **管理器接入站点策略**：`site_policy.rs` 是纯模块，**未接入 `capture.rs`**（04 所有），因此“管理器复核最终策略、按站点模式改写 Decision”为后续批次。已覆盖的只是模块本身的真值表与单调性。
- **direct/ask 覆盖生效**：需要后端（manager + protocol）支持，见下 STRUCTURE-REQUEST；在此之前按 07 卡片要求只上线可靠的「留给 Chrome」+ 暂停，`direct/ask` 位于弹窗但禁用。
- **采集到的全局模式**：`connectionCheck` 尚未在每次下载前刷新；本设计不依赖它（全局模式由管理器终判），但弹窗中“有效方式”的全局部分可能滞后于桌面端刚刚切换的模式（重新检查连接或重开弹窗后更新）。标记为已知限制。
- **清除数据入口**：项目目前没有统一“清除浏览数据”入口；`siteClearPreferences` 消息与 `store.clearPreferences()` 已实现并有测试，接入窗口/欢迎页的清除入口属于后续批次（非本卡要求）。
- **Rust 全量工作区**：按要求只跑 `-p sluice-manager`（`--offline`，`CARGO_BUILD_JOBS=2`，`SLUICE_NO_AUTOSTART=1`），未跑整个 workspace；扩展改动未触及 Rust 其他包。

### INTEGRATOR-NOTE：`capture.rs` 钩子（04 所有，未编辑）
在 `crates/manager/src/commands.rs:395` 的 `capture_task` 内、`capture::decide(&facts, &self.settings)` 之后需要一个站点策略复核（扩展目前发送的 `Capture` 没有站点字段，见下；若暂不扩展协议，可先只做“管理器不采信任何站点提示”，即无需改动，等协议支持后再接）：

```rust
// commands.rs: capture_task, right after `let facts = ...;`
// 1. The extension does not yet send a site hint; when the protocol carries
//    `Capture.origin_site` (Option<String>) + `Capture.site_rule` (Option<SiteRule>)
//    + `Capture.site_override` (bool), build:
let site = sluice_manager::site_policy::SitePolicyInput {
    origin_site: cap.origin_site.clone(),
    consent: true,                       // host only receives captures from a consented extension
    global_mode: self.settings.capture,
    rule: cap.site_rule.unwrap_or_default(), // validated enum from the wire
    origin_known: cap.origin_site.is_some(),
    has_site_deny: <any stored rule == Browser>, // true only once per-site rules are stored manager-side
    pause: <Pause state if persisted manager-side>, // extension-side pause is not visible here
    now_ms: <unix ms>,
    override_supported: cap.site_override,
};
let decision = sluice_manager::site_policy::decide(&site);
if decision.effective_mode == EffectiveMode::Browser || decision.effective_mode == EffectiveMode::Off && !cap.explicit && decision.rule_source == RuleSource::Global && decision.bypass_reason == Some(BypassReason::GlobalOff) {
    return Ok(Reply::Declined);
}
// Site Direct/Ask only change the Decision (Ask -> AwaitingConfirm, Direct -> Queued)
// when override_supported is true; a site rule never turns Declined into Ask/Direct.
```

确切位置：`crates/manager/src/commands.rs:395-401`（在 `capture::decide` 的结果匹配前插入；`Decision::Decline => return Ok(Reply::Declined)` 保持不变）。模块已 `pub mod site_policy;`（`crates/manager/src/lib.rs:23`），可直接 `use crate::site_policy::{decide, SitePolicyInput, EffectiveMode, BypassReason, RuleSource, SiteRule};`。

### STRUCTURE-REQUEST：`Capture` 携带发起站点与规则（关联 contracts.md STRUCTURE-REQUEST A）
- **原因**：07 卡片要求“管理器复核最终策略”，且 `direct/ask` 覆盖只有在后端能执行时才能开放（当前 `Capture` 仅有 `explicit: bool` 与大小/类型过滤，不含站点）。扩展侧决策与 `site_override` 特性均已就绪，只差协议与 `capture.rs` 接线。
- **最小协议草案（向后兼容，全部 `#[serde(default)]`，旧端忽略未知字段；`crates/core/src/protocol.rs:25-38` 的 `Capture`）**：
  ```rust
  #[serde(default)]
  pub origin_site: Option<String>,   // normalized exact host of the top-level page
  #[serde(default)]
  pub site_rule: Option<String>,     // "follow" | "direct" | "ask" | "browser" (validated on read)
  #[serde(default)]
  pub site_override: bool,           // true only when this capture carries a backend-honorable override
  ```
- **能力协商**：`Reply::Hello` 的 `features` 增加 `"site_override"`（`crates/cli/src/native/io.rs:21` 的 `HOST_FEATURES`）；扩展用 `hasFeature(state, 'site_override')` 决定是否启用弹窗中的 `direct/ask` 选项（当前未宣告 → 禁用）。旧端不宣告时旧行为不变。
- **旧端降级**：旧端忽略新字段；扩展端在 `features` 不含 `site_override` 时按本文档第 6 节降级。
- **回退**：移除 `HOST_FEATURES` 中的 `"site_override"` 即可让扩展退回“留给 Chrome + 暂停”，无需迁移存储。
- **所需测试（合并后）**：`Capture` 新字段旧读缺省为 `None/false`；`capture.rs` 对新字段的单调性/不覆盖 global off 的表驱动测试（可直接复用 `site_policy.rs` 的 `SitePolicyInput`）；扩展 `sites-bg.test.js` 的 `07B: without the site_override host feature...` 改为宣告后断言 `direct` 生效。

### 下一位负责人
- **集成人**：按上节在 `capture.rs`/`protocol.rs` 接线并审批 STRUCTURE-REQUEST；在 `onCreated` 前的连接检查（06）完成后，可把本次 hello 的 `features` 注入 `createSiteService`（当前已通过 `connTracker.current()` 自动读取）。
- **独立评审人**：按第 4 节逐项复核；重点看 `autoDecision` 与 `buildSiteDecision` 的分工（本地阻断 vs 管理器终判）和全局模式不缓存这一设计取舍。

## 8. 独立评审人及结论

- 待独立评审人复核（本回执仅含开发者自审与自动化证据，不含外部评审结论）。

## 9. 第二轮复核修正

测试先行提交为 `e751fd2`、`3c1ad32`。先观察到非普通锚点被拦截、已观察到的 POST 被重放、扩展自己发出的回退请求带查询串写入请求缓存、读策略期间撤回授权仍回退、IPv6 规则不匹配、异常暂停仍出现在读取结果中，以及撤回后弹窗残留规则内容。

| 验收 | 测试与证据 |
|---|---|
| 07B/07D 直链回退与请求属性 | `sites-bg.test.js` 的 “one ticket, stays private and is never recaptured” 模拟同一票据重用、一次 Chrome 下载、另一个站点收到带扩展标记的 onCreated、回退请求观察以及含原地址的下载错误。“preserves POST and non-HTTP requests” 与 `consent.test.js` 的真实内容脚本夹具覆盖已观察 POST、表单、声明 POST 的链接、blob、data、跨源空 download 属性。 |
| 07A/07C 主机与暂停 | `sites-contract.test.js` 的 “shared exact-host contract and tampered stored rules” 和 “tampered pause expiry is dropped on every stored read”，以及 Rust `shared_ascii_host_contract`。扩展把 IDNA 转为 punycode，Rust 继续只接受 ASCII 主机键。IPv6 使用同一无括号规范键。 |
| 07B/07D 共享真值表 | `extension/test/fixtures/site-policy-table.json` 的 53 行由 Node “shared policy contract” 和 Rust `shared_site_policy_contract` 读取并核对四个输出字段。纯站点策略之外的浏览器门禁和管理器大小过滤按各自入口组合。临时反转第一行的 `take` 后，Node exit 1、Cargo exit 101，均在 `global-ask` 失败。随后恢复夹具。 |
| 授权与清除偏好 | `sites-bg.test.js` 的 “revoked consent hides saved rules and pause”、“revocation during the direct policy read” 和 “clear site preferences preserves access records”。清除站点偏好只删规则和暂停。Chrome 下载历史、扩展会话的访问记录、桌面任务记录及独立的悬浮按钮偏好保留。 `sites-ui.test.js` 验证撤回后清空规则显示，`PRIVACY.md` 记录规则主机名仅存本地。 |
| 弹窗键盘、深色与减少动画 | `sites-ui.test.js` 的 “locale-named native controls and flat theme tokens in both modes” 检查真实 button/select、标签关联、双语非空可访问名称、深浅色青绿、焦点、减少动画以及站点 CSS 禁用渐变、模糊和阴影。 |

改动入口为 `extension/content/content.js`、`extension/background.js`、`extension/lib/sites.js`、`extension/sw/sites.js`、`extension/popup/{popup,sites}.js`、`extension/PRIVACY.md` 与 `crates/manager/src/site_policy.rs`，另有 `extension/test/` 的回归、夹具与模型。普通 GET 锚点仍用一次性票据。已知有特殊请求语义的链接由网页自行处理。未改冻结文件或公开签名。

实际命令与结果（Rust 使用 `CARGO_BUILD_JOBS=3`、`SLUICE_NO_AUTOSTART=1`、独立临时 `SLUICE_HOME` 与唯一 `SLUICE_PIPE`）：

- `node --test (Get-ChildItem extension/test/*.test.js).FullName` → 206/206。
- `cargo fmt -p sluice-manager -- --check` → exit 0。 `cargo clippy --offline -p sluice-manager --all-targets -- -D warnings` → exit 0。 `cargo test --offline -p sluice-manager` → 45 + 22 + 27 + 7，全部通过。
- `z3.exe extension/test/site-rules.smt2` → 6 个不变量 unsat、3 个故障变体 sat。新增模型假定两次票据查询串行、Chrome 为 API 发起的下载提供扩展标记。反例删除该标记，对应 Node 中切换到无规则站点后仍跳过带标记的下载。reload、connection、navigation、release 模型输出与第一轮一致。
- `python scripts/package-webstore.py` → exit 0。 `git diff --check` → exit 0。

J01/J02/J08 的 Chrome 实机、真实键盘与系统主题行为仍需实机验证，任意网页委托脚本的行为也无法从普通锚点本身推断。管理器接线、站点询问／直接覆盖仍由集成人处理。

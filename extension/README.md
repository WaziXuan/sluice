# Sluice 扩展（Chrome MV3）

把浏览器下载和网页里的视频、音频交给 Sluice。纯 JS + HTML + CSS，没有构建步骤，
没有第三方代码，没有远程代码，没有统计。

整体设计见 `docs/DESIGN.md`。

## 目录

```
manifest.json            MV3 清单
background.js            service worker：接管下载、嗅探、角标、右键菜单、原生消息
host.js                  sluice-host 的 connectNative 封装（hello / capture / get）
lib/                     没有 chrome.* 的纯逻辑，node --test 直接测
  capture.js             接管判定、Capture 载荷、原生回复判定、取消流程
  sniff.js               按 Content-Type / 扩展名识别 m3u8、视频、音频，过滤
  entries.js             每页列表：去重、上限 50、受保护标记、对外字段
  m3u8.js                master playlist 清晰度与加密检测
  cookies.js             哪些分区 Cookie 该随文件一起交出
  format.js              大小、主机名、类型文案
sw/tabstate.js           chrome.storage.session 里的每页状态与角标
sw/requests.js           webRequest 观察到的请求方法 / Referer / UA / 大小（短时缓存）
content/content.js       页面脚本：EME 监听、Alt 点击、播放时播放器上的按钮（closed shadow DOM）
popup/                   工具栏弹出页：当前网页、下载任务、选项
_locales/zh_CN, en        中英文文案
icons/                   16/32/48/128 PNG
test/*.test.js           node --test：识别、去重、上限、接管决定的每个分支
```

## 扩展 ID

`manifest.json` 的 `key` 对应的扩展 ID：

```
lbccoeajhedfilhindjbnkmnjecnhfhl
```

Chrome 应用店里的扩展 ID 是 `mjgnbhdfpodkooapecjkbahcgipidmpf`。两个 ID 都在
`crates/core/src/lib.rs` 的 `EXTENSION_IDS` 里。`key` 是 RSA-2048 公开密钥（DER/SPKI 的
base64，Chrome 的清单格式）。加载未打包目录时，Chrome 直接由 `key` 算出扩展 ID，不需要
私钥。私钥只用于把目录签名打包成 `.crx` 的少见场景，**不在仓库中**，也不得提交。

手动验证：`chrome://extensions` 打开开发者模式 → “加载已解压的扩展程序” 选择本目录
（用安装包装好的在 `%LOCALAPPDATA%\Programs\Sluice\extension`），
详情页显示的 ID 应为上面的值。

## 权限与理由

| 权限 | 用途 |
|---|---|
| `downloads` | 监听 `chrome.downloads.onCreated` 接管下载；在后台确认后取消浏览器下载；用户点“下载”而后台不可用时回退到浏览器下载 |
| `cookies` | 读取目标 URL 的 Cookie（含 Chrome 按顶层网站分开保存的，只取当前网站那一份），放进 `RequestSpec::headers` 的 `Cookie` 头交给后台；只在内存里拼接，不写存储、不写日志 |
| `webRequest` | 只观察（不阻塞、不改写）`onBeforeRequest` / `onBeforeSendHeaders` / `onHeadersReceived`：嗅探媒体响应，记录下载前的请求方法、Referer、UA、大小 |
| `nativeMessaging` | 通过 `com.wazixuan.sluice`（`sluice-host`）发送 `Hello`、`Capture`、`Get` |
| `storage` | `storage.session` 存每页嗅探列表、受保护标记、Alt 点击、最近错误；`storage.local` 存每个网站是否隐藏页面按钮 |
| `contextMenus` | 右键菜单“用 Sluice 下载”（链接、图片、视频、音频） |
| `downloads.ui` | 网页跳转到附件时短暂隐藏下载提示，减少交接时闪现的“已取消”。Chrome 的开关影响该配置的全部窗口，每批最多请求隐藏 1.2 秒 |
| `<all_urls>` | 嗅探与 Cookie 读取需要覆盖任意站点；只访问页面已经发出的请求与目标 URL |

## 行为要点

### 首次使用

安装后打开 `welcome/welcome.html`，说明会用到的数据。用户同意之前不观察请求、不读 Cookie、
不接管下载。之后可以从弹窗的“隐私与停用”关掉，同时清除记录。

### 接管下载

- 点击链接不会被拦截，一律先由 Chrome 自己请求。这样网站能收到原来的来源页（Referer），只能用一次的链接也先到 Chrome 手里。检测到附件响应时临时隐藏提示，交接结束或到期时恢复。浏览器可能抢先显示气泡。同一配置的其他窗口也可能短暂看不到提示。仅在桌面端确认接收并取消浏览器任务后，移除该 ID 对应的用户取消记录。
- 手动检查时可分别测试普通 ISO 链接、自动跳转、Alt 点击、桌面端关闭接管和同时点击两个链接。确认成功时只有桌面任务，拒绝时只有 Chrome 下载，之后其他下载的提示正常。

- 只处理 `http`/`https` 的 `chrome.downloads` 条目；`blob:`、`data:`、其他协议不接管。
- 不接管：扩展触发的下载（`byExtensionId`，包括本扩展回退时发起的）、无痕窗口、
  `POST`（`DownloadItem.method` 不是 `GET`，或 `webRequest` 观察到该 URL 的请求不是 `GET`）、
  按住 Alt 点击（内容脚本上报，1.5 s 内生效）、已完成/中断的条目。
- 对已创建的 Chrome 下载，顺序固定：先判定 → 补全上下文（Cookie、Referer、UA、大小、POST 标记）→ 再判定 →
  `connectNative` 发送 `Command::Capture` → **只有回复 `ok` 或 `task` 才调用
  `chrome.downloads.cancel`**。
- 文件名确定前（`onDeterminingFilename`）Chrome 会等交接有结果，最多 8 秒，所以很快下完的小文件不会出现两份。
  扩展不改文件名；后台没运行、超时或 worker 退出时照常放行。
- 同时交接最多 4 个，其余排队（最多 64 个）；轮到时 Chrome 已经下完的就不再交接。
- 桌面端可以先看一眼文件再回答。回复 `not-fetchable`（它自己取不到）时由 Chrome 继续下载。
- 3 秒超时（从桌面端收到请求算起）、`connectNative` 抛错、端口断开、`declined`、`error`、无效消息：都不取消，
  浏览器继续下载。判定逻辑在 `lib/capture.js` 的 `runCapture`，测试覆盖每个分支。
- 后台 probe 失败时（例如 `Capture` 回复 `error`），浏览器下载没有被取消，照常完成；
  popup/页面里点“下载”而失败时用 `chrome.downloads.download` 让浏览器重新下载。

### 嗅探

- `webRequest.onHeadersReceived` 只观察，不改请求。按 Content-Type 和扩展名识别：
  - m3u8：`application/vnd.apple.mpegurl`、`application/x-mpegurl`、`application/mpegurl`、
    `audio/mpegurl`、`audio/x-mpegurl`，或扩展名 `.m3u8`、`.m3u8.txt`；
  - 视频：`video/*` 或常见视频扩展名；音频：`audio/*` 或常见音频扩展名。
- 忽略分片：`.ts`、`.m4s`、`.m2ts`、`.m4f` 与 `video/mp2t`、`video/iso.segment` 等类型。
- 小于 512 KB 的媒体忽略（`content-length`；206 用 `content-range` 的总长）。
- 每页列表存在 `chrome.storage.session`（key `tabs:<tabId>`），按 URL 去重，最多 50 条，
  新的在前。打开新页面或刷新、关闭（`tabs.onRemoved`）、替换
  （`tabs.onReplaced`）时清除；浏览器启动时清掉已不存在的标签页。
- 网页只改自己的地址（`history.pushState`、`#`）时列表保留；路径变了，之前发现的排到后面，不计入角标。
  Chrome 对两种情况发同样的 `loading`，所以用“有没有 main_frame 请求”和页面脚本的 `documentId` 区分。
- 列表满时先去掉旧文件，播放列表最后才去掉。页面有播放列表时，同一目录下只有编号不同的小文件（32 MB 以下）从第三个起不再列出。
- 工具栏角标显示当前标签页的条目数。弹窗“选项”里的连接状态显示扩展和桌面版本。
- 按完整 URL 去重，保留同页不同清晰度或不同资源参数。页面切换会隔离播放列表缓存，并忽略已跟踪的旧页面子请求。请求归属只在当前工作线程内有效。
- 运行 `z3 extension/test/reload.smt2` 检查事件模型，预期两个 sat（旧行为反例）和七个 unsat。模型假定收到导航事件、能关联请求并且存储操作成功。实际 JS 的异步交错由 `test/consent.test.js` 测试。
- m3u8 额外抓取一次（`credentials: 'include'`，内存中只去重不落盘）解析可选清晰度。默认“自动”发送主列表，手选时按条目 ID 和选项 ID 查找同源子列表。独立音轨保留主列表以免丢失声音；发现 DRM / 非 identity KEYFORMAT / 非 AES-128 加密时标记受保护。

### 受保护（EME）

- 内容脚本监听媒体元素的 `encrypted` 事件并上报 service worker；该标签页内的所有条目
  标记为 `protected: true`，之后新增的条目也保持受保护。
- 受保护条目在弹出页和页面面板里显示“受保护”，不提供下载按钮（禁用），并且
  service worker 拒绝该条目的 `downloadEntry` / `popupDownload`（即使页面伪造 id）。

### 页面内按钮

- 首次设置可选择是否显示悬浮下载按钮，默认关闭。在扩展弹窗的“选项”里可随时更改，不影响下载接管或媒体列表。
- 开启后，有 `<video>` 正在播放且列表含可下载视频或 HLS 时，播放器上显示小按钮；closed shadow DOM，样式与页面隔离，
  深浅色跟随 `prefers-color-scheme`。
- 按钮默认在左上角，避开播放器自己的控件（间隔 6 px）和底部 72 px：依次试右上角和其他空位，窄播放器只显示图标，
  没有空位就不显示。控件按标签、`role` 和鼠标指针样式识别，后来出现的也算；没有轮询。
  `proofs/page_button.py`（Z3）证明位置规则，`test/place.test.js` 用实际代码逐一验证。
- 按钮跟随可见面积最大的播放中视频，滚动离开视口时隐藏。面板展开时固定到所选播放器，按 Esc 或点击外部收起。列表仍按标签页组织。
- 播放器在 shadow DOM 里时，发现媒体而找不到播放器才去查找，至少间隔 2 秒。
- 不论按钮是否开启，页面脚本都把正在播放（或刚暂停）的视频告诉 service worker，弹出页据此标出“当前播放器”。
- 点开显示与弹出页相同的列表（来自 service worker 的同一份每页数据）。
- “在本站隐藏”只影响当前站点，存入 `chrome.storage.local`（键 `hiddenSites`），
  该站点后续不再显示；弹出页“选项”里的“在本站显示按钮”可以恢复。
- 媒体面板只能发送条目和选项的 ID（`downloadEntry`），URL 永远由 service worker 从自己记录
  的列表里取；返回给页面的数据不含 URL 和查询串。
- 标题、名称、清晰度等动态文本一律 `textContent`，不用 `innerHTML`。

### 右键菜单

- “用 Sluice 下载”，出现在链接、图片、视频、音频上；以 `explicit: true` 发送。
  后台不可用或拒绝时回退为浏览器下载，并在角标上闪 `!` 3 秒。

## 手动测试清单

前置：`sluice-host` 已按 `crates/cli` 的说明注册为 `com.wazixuan.sluice`，且扩展以
本目录加载（未打包），扩展 ID 为 `lbccoeajhedfilhindjbnkmnjecnhfhl`。

1. **加载**：`chrome://extensions` 显示无错误；service worker 控制台无未捕获异常；
   工具栏有图标；语言切换（中文 / English）后菜单、弹出页文案跟随。
2. **接管：先确认**：后台 `capture = ask`，普通 http(s) 文件点击下载 → Sluice 弹出确认；
   浏览器“下载”里该项显示“已取消”。确认前关闭 `sluice-host` 再试：浏览器自己完成下载，
   文件在。
3. **接管：直接开始**：`capture = direct`，下载直接排队并完成，浏览器无残留条目。
4. **不接管**：`capture = off` → 浏览器自己下载，Sluice 无任务，嗅探仍可用。
5. **后台没运行**：结束 `sluice` / 让 `connectNative` 失败，点下载 → 3 秒内浏览器继续
   下载并完成，无错误弹窗。
6. **超时 / 断连**：在 host 里人工延迟 >3 s 或中途退出 → 浏览器继续下载。
7. **`Declined`**：把 `capture_min_bytes` 调大（如 100 MB）后下载小文件 → 回复
   `declined`，浏览器继续下载。
8. **blob: / data:**：页面用 `URL.createObjectURL` 生成下载，或 `data:` 链接 → 不被接管，
   浏览器完成下载。
9. **POST 下载**：表单 POST 返回 `Content-Disposition: attachment` → 不被接管；若是
   `webRequest` 能观察到的 POST，也不接管（`method` 分支）。
10. **扩展自己的下载**：在弹出页点“下载”而后台不可用 → 回退的浏览器下载不会被再次
    接管（`byExtensionId`）。
11. **Alt 点击**：按住 Alt 点击下载链接 → 浏览器自己下载；松开后再点 → 正常接管。
12. **无痕窗口**：无痕窗口里下载 → 不接管。清单里写了 `"incognito": "not_allowed"`，
    Chrome 不让扩展在无痕窗口里运行，也就不会把普通窗口的 Cookie 用到那里。
13. **嗅探识别**：打开含 `<video src="....mp4">` 的页面（>512 KB）→ 角标显示 1，弹出页
    列出名称、类型“视频”、大小；音频页面同理；`.m3u8` 页面显示“HLS”和清晰度（如
    `1080p, 720p`）——可用本地测试服务器或 `crates/testserver` 提供。
14. **过滤**：只有 `.ts` / `.m4s` 分片的 HLS 页面（媒体本身是 master 时只列 master）；
    小于 512 KB 的 mp4 不出现。
15. **去重与上限**：同一 URL 重复请求只占一条；循环请求 60 个不同媒体 URL，列表停在
    50 条且最新的在最上面（检查 `chrome.storage.session` 或角标 50）。
16. **保存位置**：刷新/跳转后列表清空、角标清空；关闭标签页后 `chrome.storage.session`
    里没有 `tabs:<id>` 残留；重启浏览器后旧标签页数据被清理。
17. **弹出页下载**：点“下载”→ 发送 `Capture{explicit: true}`；测试 `capture = off`
    时仍会询问/下载（`explicit: true` 按 `ask` 处理，由 manager 决定）。
18. **页面按钮**：首次设置选“否”时不出现；在弹窗打开总开关，播放有可下载资源的视频 → 播放器左上角出现小按钮；点开列表与弹出页一致；点“下载”
    成功；选择 720p，核对交给桌面端的地址；点“在本站隐藏”→ 该站点不再出现；刷新后仍隐藏；弹出页底部“在本站显示”恢复。
19. **EME**：打开 DRM 视频（如 Widevine 测试页）→ 列表条目显示“受保护”，下载按钮禁用，
    直接向 service worker 发 `downloadEntry` 也无法下载。
20. **右键菜单**：在链接、图片、视频、音频上右键 → “用 Sluice 下载”；后台不可用时
    浏览器下载并闪烁 `!` 角标 3 秒。
21. **安全**：构造页面标题含 `<img onerror=...>`、`<script>`、超长文本 → 列表只显示
    纯文本；在控制台伪造 `{type:'downloadEntry', id:'任意'}` 只会被忽略或拒绝。
22. **界面**：清空列表后显示“此页面没有发现可下载的媒体”；按钮文案为“下载”（2 字），
    无感叹号，报错以“无法……”开头；浅色 `#1F6F63`、深色 `#7CC4B5`，无渐变和发光。

## 本地运行测试

```
node --test extension/test/*.test.js
```

测试不依赖 Chrome，也不访问网络。所有 `chrome.*` 调用只出现在 `background.js`、
`host.js`、`sw/*.js`、`content/content.js`、`popup/popup.js` 中；`lib/*.js` 是纯函数。

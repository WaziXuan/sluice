# 插件 / Plugins

## 中文

插件把一个页面链接变成可以下载的文件。格式和 Gopeed 的扩展相同：一个 `manifest.json` 和它指向的 JavaScript 文件。可以直接改 [示例](../examples/github-release)。

**安装**：插件 → 添加插件，填 GitHub 仓库地址（子文件夹写成 `仓库地址#文件夹`），或选择本机上的文件夹。改完本机上的脚本，点“重新读取”再确认一次，新内容才会生效。

**权限**
- 安装时允许两类网站：`match.urls` 里的，和 `permissions.sites` 里的（后者是 Sluice 增加的，Gopeed 会忽略）。
- 要访问其他网站时，Sluice 会停下来问你。可以随时在插件页收回。
- `*` 不包括本机和局域网，这些地址必须逐个写明。域名解析到这些地址时同样会停下来问你；经过代理时由代理解析域名，这一项不起作用。
- 脚本在单独的进程里运行：不能读写文件、不能启动程序、最多用 256 MB 内存和 60 秒。
- 登录信息和插件保存的数据用 Windows 账户加密，窗口、命令行和 MCP 都读不到登录信息。

**已支持**：`onResolve`、`gopeed.settings`、`gopeed.storage`、`gopeed.logger`、`gopeed.info`、`MessageError`、`fetch`、`XMLHttpRequest`、`FormData`、`Blob`、`URL`、`URLSearchParams`、`AbortController`、定时器、`TextEncoder`、`TextDecoder`（仅 UTF-8）、`atob`、`btoa`。

**还没有**：`onStart`、`onError`、`onDone`、`gopeed.runtime.webview`、`gopeed.runtime.ffmpeg`、磁力链接。用到这些的插件，安装前会提示。模仿浏览器 TLS 指纹的设置会被忽略，所以检查指纹的网站可能拒绝访问。

**调试**：`cargo run -p sluice-plugin --bin try-plugin -- <文件夹> <链接> [--site 网站] [--set 名称=值]` 会打印日志和结果。日志里可能有登录信息。

## English

A plugin turns the link of a page into files that can be downloaded. The format is that of Gopeed extensions: a `manifest.json` and the JavaScript files it names. Start from the [example](../examples/github-release).

**Installing**: Plugins → Add plugin, then enter a GitHub repository (`address#folder` for a folder in it) or choose a folder on this computer. After changing a local script, use "Read again" and confirm; only then does the new content run.

**Permissions**
- Installing allows the sites in `match.urls` and those in `permissions.sites` (the latter is Sluice's own addition; Gopeed ignores it).
- For any other site Sluice stops and asks. You can take that back on the plugin page.
- `*` does not include this computer or the home network; those addresses have to be named one by one. A public name that leads to such an address is stopped and asked about as well; through a proxy, the proxy looks names up and this check does not apply.
- Scripts run in a process of their own: no files, no programs, at most 256 MB of memory and 60 seconds.
- Sign-ins and whatever a plugin stores are encrypted for your Windows account. The window, the command line and MCP cannot read sign-ins.

**Supported**: `onResolve`, `gopeed.settings`, `gopeed.storage`, `gopeed.logger`, `gopeed.info`, `MessageError`, `fetch`, `XMLHttpRequest`, `FormData`, `Blob`, `URL`, `URLSearchParams`, `AbortController`, timers, `TextEncoder`, `TextDecoder` (UTF-8 only), `atob`, `btoa`.

**Not yet**: `onStart`, `onError`, `onDone`, `gopeed.runtime.webview`, `gopeed.runtime.ffmpeg`, magnet links. A plugin that uses them says so before it is installed. Requests to imitate a browser's TLS fingerprint are ignored, so a site that checks it may refuse.

**Trying one out**: `cargo run -p sluice-plugin --bin try-plugin -- <folder> <link> [--site host] [--set name=value]` prints its log and result. The log can contain sign-ins.

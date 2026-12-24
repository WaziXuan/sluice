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

**写 `onResolve`**：结果放进 `ctx.res`，函数的返回值不看。

```js
gopeed.events.onResolve(async (ctx) => {
  // ctx.req = { url, rawUrl, labels, extra }
  ctx.res = {
    name: "文件夹或标题",
    files: [
      {
        name: "a.zip",
        path: "sub",
        size: 1024,
        req: {
          url: "https://example.com/a.zip",
          extra: { method: "GET", header: { Referer: "https://example.com/" }, body: "" },
        },
      },
    ],
  };
});
```

- `ctx.req.url` 是用户填的链接，`rawUrl` 相同；`labels` 开始是空的，`extra` 是 `null`。
- `files` 至少一个、最多 5000 个，全部链接和请求头合计不超过 2 MB。只有 `req` 是必要的：不写 `name` 就用链接里的文件名，不写 `size` 表示不知道大小，不写 `req.url` 就用原来的链接。
- `path` 是下载文件夹里的子文件夹，也可以写在 `name` 里（`sub/a.zip`）；`..` 会被去掉。
- `req.url` 只能是 http、https 或 ftp。`method` 只能是 GET 或 POST，`body` 只用于 POST。
- 不设置 `ctx.res` 表示不处理，Sluice 按普通链接下载。要告诉用户原因，就 `throw new MessageError("原因")`。

Gopeed 的说明：[扩展开发](https://gopeed.com/docs/dev-extension)，[类型定义](https://github.com/GopeedLab/gopeed-js)。那里写的功能，这里只有下面列出的。

**已支持**：`onResolve`、`gopeed.settings`、`gopeed.storage`、`gopeed.logger`、`gopeed.info`、`MessageError`、`fetch`、`XMLHttpRequest`、`FormData`、`Blob`、`URL`、`URLSearchParams`、`AbortController`、定时器、`TextEncoder`、`TextDecoder`（仅 UTF-8）、`atob`、`btoa`。

**还没有**：`onStart`、`onError`、`onDone`、`gopeed.runtime.webview`、`gopeed.runtime.ffmpeg`、磁力链接。用到这些的插件，安装前会提示。模仿浏览器 TLS 指纹的设置会被忽略，所以检查指纹的网站可能拒绝访问。

**调试**：`cargo run -p sluice-plugin --bin try-plugin -- <文件夹> <链接> [--site 网站] [--set 名称=值]` 会打印日志和结果。默认用 Windows 设置的代理；要用别的，先设置环境变量 `TRY_PROXY`，例如 `http://127.0.0.1:8080`。日志里可能有登录信息。

## English

A plugin turns the link of a page into files that can be downloaded. The format is that of Gopeed extensions: a `manifest.json` and the JavaScript files it names. Start from the [example](../examples/github-release).

**Installing**: Plugins → Add plugin, then enter a GitHub repository (`address#folder` for a folder in it) or choose a folder on this computer. After changing a local script, use "Read again" and confirm; only then does the new content run.

**Permissions**
- Installing allows the sites in `match.urls` and those in `permissions.sites` (the latter is Sluice's own addition; Gopeed ignores it).
- For any other site Sluice stops and asks. You can take that back on the plugin page.
- `*` does not include this computer or the home network; those addresses have to be named one by one. A public name that leads to such an address is stopped and asked about as well; through a proxy, the proxy looks names up and this check does not apply.
- Scripts run in a process of their own: no files, no programs, at most 256 MB of memory and 60 seconds.
- Sign-ins and whatever a plugin stores are encrypted for your Windows account. The window, the command line and MCP cannot read sign-ins.

**Writing `onResolve`**: put the result into `ctx.res`. What the function returns is not looked at.

```js
gopeed.events.onResolve(async (ctx) => {
  // ctx.req = { url, rawUrl, labels, extra }
  ctx.res = {
    name: "Folder or title",
    files: [
      {
        name: "a.zip",
        path: "sub",
        size: 1024,
        req: {
          url: "https://example.com/a.zip",
          extra: { method: "GET", header: { Referer: "https://example.com/" }, body: "" },
        },
      },
    ],
  };
});
```

- `ctx.req.url` is the link the user entered, and `rawUrl` is the same; `labels` starts empty and `extra` is `null`.
- `files` holds 1 to 5000 files, with at most 2 MB of links and headers together. Only `req` is needed: without `name` the name comes from the link, without `size` the size is unknown, and without `req.url` the original link is used.
- `path` is a folder below the download folder. It can also be part of `name` (`sub/a.zip`). `..` is dropped.
- `req.url` has to be http, https or ftp. `method` is GET or POST; `body` is only used with POST.
- Leaving `ctx.res` unset means "not mine", and Sluice downloads the link as usual. To tell the user what went wrong, `throw new MessageError("reason")`.

Gopeed's own pages: [extension development](https://gopeed.com/docs/dev-extension) and [the types](https://github.com/GopeedLab/gopeed-js). Of what they describe, only the following works here.

**Supported**: `onResolve`, `gopeed.settings`, `gopeed.storage`, `gopeed.logger`, `gopeed.info`, `MessageError`, `fetch`, `XMLHttpRequest`, `FormData`, `Blob`, `URL`, `URLSearchParams`, `AbortController`, timers, `TextEncoder`, `TextDecoder` (UTF-8 only), `atob`, `btoa`.

**Not yet**: `onStart`, `onError`, `onDone`, `gopeed.runtime.webview`, `gopeed.runtime.ffmpeg`, magnet links. A plugin that uses them says so before it is installed. Requests to imitate a browser's TLS fingerprint are ignored, so a site that checks it may refuse.

**Trying one out**: `cargo run -p sluice-plugin --bin try-plugin -- <folder> <link> [--site host] [--set name=value]` prints its log and result. It uses the proxy set in Windows; for another one, set the environment variable `TRY_PROXY` first, for example to `http://127.0.0.1:8080`. The log can contain sign-ins.

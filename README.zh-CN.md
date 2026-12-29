# Sluice

[English](README.md) | 简体中文

Windows 下载管理器，用 Rust 写成。多连接下载，断了接着下，也能下载网页里的 m3u8 视频。

![主窗口](docs/images/main-zh.png)

- **多连接下载**：HTTP、HTTPS 和 FTP，每个任务最多 32 个连接。续传前核对文件有没有变，没下完的文件只叫 `.part`，从不覆盖已有文件。
- **m3u8 视频**：选清晰度，下载并合成一个文件；装了 ffmpeg 时转成 MP4。支持普通 AES-128 加密，不支持 DRM。
- **声音**：画面和声音分开的视频可以合成一个文件，也可以只保存声音。需要 ffmpeg。
- **接管浏览器下载**：可以先询问、直接下载，或不接管。能直接使用 Neat Download Manager 的 Chrome 扩展，也带有自己的扩展。
- **链接过期也能接着下**：更换链接，或在浏览器里重新点一次下载，已经下好的部分会保留。
- **一次处理多个任务**：按住鼠标拖一个框就能多选，也支持 Ctrl、Shift 点击和 Shift+方向键，然后一起暂停、继续或移除。
- **拖入与拖出**：下好的文件可以直接从图标、详情栏或完成小窗拖到聊天窗口、资源管理器和其他程序（只复制，不移走原文件）；也可以把 `.url` 快捷方式、链接文本或设置与规则 `.json` 直接拖进主窗口。
- **下载完成后**：可以本次设为全部下完后自动睡眠或关机；全屏玩游戏或看片时会先暂缓，触发前有 60 秒可以取消。
- **代理**：不使用、跟随系统或手动设置。本机代理没开时可以直连，也可以设成绝不直连。
- **限速**：在设置里填写，也可以在托盘菜单或主窗口左下角速率卡片右键随时开关。
- **设置迁移**：在「设置 → 常规」里导出或导入设置和网站规则（不含代理密码），也支持 `sluicectl settings export/import`。
- **不打扰**：全屏玩游戏或看片时什么都不弹，这段时间下完的，退出全屏后合成一条通知告诉你。
- **轻**：后台和窗口是两个程序，关掉窗口就不占显存。
- **自动更新**：每次启动时检查新版本，可以选择自动安装，或由你决定何时安装。更新必须带有作者的签名；新版本启动不了时会自动换回旧版本。

界面有简体中文和英文。

## 安装

需要 64 位 Windows 10 或 11。

1. 在[发布页](https://github.com/WaziXuan/sluice/releases/latest)下载 `Sluice-<版本>-windows-x64.zip` ，全部解压。
2. 打开解压出的文件夹里的 `Install.cmd`。

程序装到 `%LOCALAPPDATA%\Programs\Sluice`，不需要管理员权限，并在开始菜单放一个快捷方式。第一次安装时会设置开机启动，以后再装保持原样。之后可以在“设置 → 常规”里更改，也可以在安装时决定：在终端里运行 `.\Install.cmd -NoAutostart` 或 `.\Install.cmd -Autostart`。卸载：在 Windows 的“已安装的应用”里找到 Sluice。

**Windows 提示或拦截时**：程序没有代码签名。
- SmartScreen 可能提示“Windows 已保护你的电脑”。信任这个下载的话，点“更多信息”，再点“仍要运行”。
- 部分 Windows 11 电脑开着“智能应用控制”，它可能完全拦截没有签名的程序，也不能单独放行某个程序。它开着时 Sluice 就无法运行。位置：Windows 安全中心 →“应用和浏览器控制”。

**ffmpeg** 可以不装。把 m3u8 视频转成 MP4、合并或只保存声音时需要它。安装：`winget install Gyan.FFmpeg`。没有找到它时，设置里会提示。

## 连接浏览器

- **用 Neat Download Manager 的扩展**：装好扩展即可，不用设置。Neat Download Manager 本身不能同时运行，因为两者使用同一个端口。
- **用 Sluice 自己的扩展**：打开 `chrome://extensions`，开启“开发者模式”，点“加载已解压的扩展程序”，选择 `%LOCALAPPDATA%\Programs\Sluice\extension`（可以粘贴到选择文件夹窗口的地址栏）。安装脚本把扩展放在这里，位置一直不变。两个扩展用一个就够。

Sluice 没有运行时，在浏览器里点下载会自动启动它。如果是你自己退出了 Sluice，下载就留给浏览器，直到你再次打开它；扩展里有“打开 Sluice”按钮。

从 0.3.5 开始，Sluice 更新后会把这个文件夹里的扩展也换成新的，扩展在你切换到别的程序时自己重新加载。已经打开的网页要刷新一次。0.3.4 和更早的扩展还不会自己重新加载，第一次要在 `chrome://extensions` 点它的重新加载按钮。以前从别的文件夹加载过扩展的，先移除，再从这里加载一次。

## 插件

「插件 → 添加插件」可以从 GitHub 仓库或本机文件夹安装 Gopeed 格式的插件。安装前会列出插件能访问的网站，插件要访问其他网站时会再问你。支持的功能和编写方法见 [docs/PLUGINS.md](docs/PLUGINS.md)。

## 链接规则与 MCP

点击左下角「插件 → 发现」，在 Sluice 卡片上点击「查看权限」，核对地址后授权安装。打开「新建下载」，粘贴 `https://github.com/WaziXuan/sluice/blob/master/README.md`，点击应用可改用原始文件地址。原地址仍会按常规自动探测。规则只在单个新下载中提供建议。

每条 JSON 规则使用 id、from、to 三个字段。两个前缀均为以 / 结尾的 HTTPS 地址，路径段只支持英文字母、数字、点、下划线和短横线，不支持编码字符和相对路径。匹配最长的已启用前缀。应用会把剩余路径交给目标站点，移除查询参数、片段、登录信息和来源页。同名替换要重新授权，停用状态会保留。

在「插件 → MCP」或「设置 → MCP」复制配置，合并到支持 mcpServers 的客户端。客户端按需启动本地 sluicectl mcp 进程。只连接可信客户端，它可以读取和管理任务，包括删除下载文件。它只能保存到下载文件夹和里面的子文件夹。

## 命令行

`sluicectl.exe` 在 `%LOCALAPPDATA%\Programs\Sluice` 里。这个文件夹不在 PATH 中，要写完整路径。在 PowerShell 里：

```powershell
$sluicectl = "$env:LOCALAPPDATA\Programs\Sluice\sluicectl.exe"
& $sluicectl add <链接>      # 添加下载
& $sluicectl list            # 查看任务
& $sluicectl --help          # 全部命令
```

中文 Windows 上显示中文，其他语言的 Windows 上显示英文；也可以用环境变量 `SLUICE_LANG` 指定 `zh` 或 `en`。`sluicectl mcp` 作为 MCP 服务器运行（stdio）。

## 从源码构建

需要 Rust 1.94 或更新的 MSVC 工具链。

```powershell
cargo build --release
powershell -ExecutionPolicy Bypass -File .\scripts\install.ps1
```

设计和规则见 [docs/DESIGN.md](docs/DESIGN.md)。

## 许可

[MIT](LICENSE)。使用的第三方组件见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。

Neat Download Manager 是其作者的产品，与本项目无关；Sluice 不包含它的代码和素材。

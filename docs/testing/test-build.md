# Windows x64 本地测试构建

源码基线 `e776470`（`roadmap/v2`，工作树 `.`）。桌面版本 `0.2.0`，Chrome 扩展版本 `0.1.5`。发布脚本 `scripts/release.ps1` 从根 Cargo.toml 读取纯数字版本，唯一参数是 `-Publish`；桌面程序把 Cargo 包版本编译进二进制，公共 brief 又冻结了根 Cargo.toml 和 Cargo.lock。因此保留真实版本，在 ZIP 名称中附加 `local-test`，不改版本文件。根清单、扩展清单、锁文件、产品代码和发布脚本均无改动。

Windows ZIP 按 `scripts/release.ps1` 的文件布局制作：四个可执行文件、安装和卸载脚本、许可证、带原始开发版 ID 的扩展；省略扩展测试及自动更新产物 `latest.json`。本地打包脚本是 `scripts/build-local-test.ps1`，参数 `-OutputDirectory`（默认 `target/local-test/artifacts`）和 `-OutputName`（默认 `Sluice-<ver>-local-test-windows-x64.zip`，由 `sluice.exe --version` 读出 `<ver>`；自定义名称须匹配 `^[A-Za-z0-9][A-Za-z0-9._-]*\.zip$`）。脚本只用当前工作树的已跟踪扩展文件，目标目录放在工作树内的 `target/local-test`，不写冻结文件、不联网、不发布。

## 在另一分支 tip 上重复构建（rebuild）

前提：Windows x64、PowerShell 7、Rust 1.94 工具链（含 `x86_64-pc-windows-msvc` 目标）、Node（仅扩展测试）、可用的 `git.exe`。在目标分支的工作树根目录执行；`-OutputDirectory` 必须是不存在的 ZIP 目标或空目录（脚本拒绝覆盖已有 ZIP）。

```powershell
# 0. 在目标分支 tip 上，先提交或在干净状态确认工作树
git status --porcelain

# 1. 用一行命令重建 ZIP（版本号取自 sluice.exe --version，默认输出名 Sluice-0.2.0-local-test-windows-x64.zip）
pwsh -NoProfile -File scripts/build-local-test.ps1

# 2. 指定输出目录和输出名（例如改名或并存）
pwsh -NoProfile -File scripts/build-local-test.ps1 -OutputDirectory target/local-test/rebuild-check -OutputName Sluice-0.2.0-local-test-windows-x64.zip
```

脚本内部实际执行的步骤（与手动命令等价）：

```powershell
$env:CARGO_BUILD_JOBS='2'
$env:SLUICE_NO_AUTOSTART='1'
$env:CARGO_TARGET_DIR=Join-Path $PWD 'target/local-test'
$env:RUSTFLAGS="--remap-path-prefix=$env:USERPROFILE=~ --remap-path-prefix=$PWD=sluice"
cargo build --offline --locked --release --target x86_64-pc-windows-msvc -p sluice-daemon -p sluice-window -p sluice-cli
# 读取 sluice.exe --version -> <ver>，校验 4 个 exe 不含构建用户目录，
# 复制安装/卸载脚本、README、LICENSE、THIRD_PARTY_NOTICES 和 GoogleSans-OFL.txt，
# 复制 git ls-files -- extension 中除 extension/test/ 外的文件，
# Compress-Archive 到 <OutputDirectory>/<OutputName>（已存在则报错）。
```

验证脚本本身与扩展测试：

```powershell
pwsh -NoProfile -File scripts/check-syntax.ps1   # install/uninstall/release.ps1 解析通过
# build-local-test.ps1 解析检查（与 check-syntax.ps1 同一 Parser 方式）
pwsh -NoProfile -Command '$e=$null;$t=$null;[System.Management.Automation.Language.Parser]::ParseFile((Resolve-Path scripts/build-local-test.ps1).Path,[ref]$t,[ref]$e)|Out-Null; if($e.Count){exit 1}; "build-local-test.ps1: parse ok"'
$testId=[guid]::NewGuid().ToString('N')
$env:SLUICE_HOME=Join-Path ([IO.Path]::GetTempPath()) "sluice-w2-$testId"
$env:SLUICE_PIPE="sluice-w2-$testId"
node --test extension/test/*.test.js
```

宿主注意：某些环境里 PATH 中的 ucrt64 `git.exe` 会以“拒绝访问”失败，所以在 PowerShell 里运行脚本前把系统 Git 的 `cmd` 目录放到 PATH 最前，例如 `$env:PATH = "C:\Program Files\Git\cmd;" + $env:PATH`。这是本机环境问题，不写进脚本。

本轮复验记录（2026-12-21，工作树 `roadmap/v2`）：

| 命令 | 结果 |
| --- | --- |
| `scripts/build-local-test.ps1 -OutputDirectory target/local-test/rebuild-check`（默认输出名） | 退出 0，输出 `target/local-test/rebuild-check/Sluice-0.2.0-local-test-windows-x64.zip`，15632484 字节，SHA-256 `5a53e1dd405862cef216c051009420357f8340c130ad7088d172f96c0e9fddf8` |
| 同上加 `-OutputName Sluice-0.2.0-custom-name.zip` | 退出 0，输出 `target/local-test/rebuild-check/Sluice-0.2.0-custom-name.zip`，15632484 字节，SHA-256 `7d9262b3719bb7966749c8e943c9b4c3b305142d29641cd7249eb28643f9d244`；解压后 55 个文件，`sluice.exe --version` 为 `0.2.0` |
| 同上再加一个已存在的输出名 | 脚本拒绝并报 `ZIP already exists`，不覆盖 |
| `-OutputName "bad/../name.zip"` | 参数校验拒绝 |
| `node --test extension/test/*.test.js` | 266 通过、0 失败 |
| `scripts/check-syntax.ps1` 及 build-local-test.ps1 解析 | 均 parse ok |

两次重建的文件大小相同但 SHA-256 不同（ZIP 内嵌时间戳不同），与首轮写入 `dist` 的 ZIP（15632718 字节）也不同（本轮重新编译的 exe 字节略有差异，哈希见上）。发布给测试者的仍是首轮已验证的 `dist` 包；重建只用于在别的分支 tip 上复现流程，输出名和哈希以当次运行打印为准。

## 首轮实际执行的构建与验证命令

在 `.` 使用 PowerShell。

```powershell
$env:CARGO_BUILD_JOBS='2'
$env:SLUICE_NO_AUTOSTART='1'
$env:CARGO_TARGET_DIR=Join-Path $PWD 'target/local-test'
$env:RUSTFLAGS="--remap-path-prefix=$env:USERPROFILE=~ --remap-path-prefix=$($PWD.Path)=sluice"
cargo build --offline --release --locked -p sluice-daemon -p sluice-window -p sluice-cli

cargo fmt -p sluice-daemon -p sluice-window -p sluice-cli -- --check

$testId=[guid]::NewGuid().ToString('N')
$env:SLUICE_HOME=Join-Path ([IO.Path]::GetTempPath()) "sluice-w2-$testId"
$env:SLUICE_PIPE="sluice-w2-$testId"
node --test (Get-ChildItem extension/test/*.test.js).FullName | Select-Object -Last 12
cargo clippy --offline --release --locked -p sluice-daemon -p sluice-window -p sluice-cli --all-targets -- -D warnings

python scripts/package-webstore.py
git diff --check
```

扩展测试 **266 通过、0 失败**。格式检查、三个桌面包的所有目标 Clippy 检查及 Web Store ZIP 白名单验证均退出 0。实机检查仍为 O（待测），按[实机验收清单](real-machine-checklist.md)操作。

## 清单入口核对

主步骤和附录的文字都取自分支代码；界面里只有翻译、没有入口或未接通的功能列在清单开头的「本分支已有但受限或未接通的功能」。

| 清单步骤 | 分支证据 |
| --- | --- |
| 1 升级 | `scripts/install.ps1`（`-NoAutostart -NoStart`、开始菜单快捷方式、`%LOCALAPPDATA%\Programs\Sluice`）、`crates/store/src/{lib,tasks}.rs` |
| 2 扩展重载、握手与诊断 | `extension/popup/{connection,diag}.js`、`extension/sw/{consent,diag}.js`、`extension/welcome/welcome.js`、`crates/cli/src/native/{io,diag}.rs`（`HOST_FEATURES`、`CAPTURE_FEATURES`） |
| 3 任务面板 | `extension/popup/{tasks,popup}.js`、`extension/sw/tasks.js`、`crates/cli/src/native/summary.rs`、`crates/daemon/src/launcher.rs`、`crates/window/src/small.rs` |
| 4 连点与重试 | `extension/lib/capture.js`、`extension/background.js`（`CLICK_DEDUPE_MS`、`sendCaptureWithRetry`）、`crates/manager/src/{identity,commands}.rs`、`crates/window/src/{views,model}.rs`（详情区「重试」仅对可恢复状态） |
| 5 站点规则 | `extension/{popup,sw}/sites.js`、`extension/lib/sites.js`。本站覆盖受 `site_override` 限制，当前 hello 未声明，下拉框中「直接接管」「每次询问」标「暂未生效」 |
| 6 桌面优先级 | `crates/window/src/{app,backend,views,priority_ui}.rs`、`crates/manager/src/{priority,actor}.rs`、`crates/store/src/tasks.rs`（`queue_priority` 字段） |
| 7 批量预览 | `crates/window/src/batch.rs`、`crates/window/src/batch/dialog.rs`、`crates/window/src/{dialogs,text}.rs`。无提交按钮，无探测，状态只有无效/重复/需登录/大小未知 |
| 8 重启生存 | `crates/manager/src/{actor,lifecycle,state,priority}.rs`、`crates/daemon/src/daemon.rs`、`crates/store/src/indexes.rs` |
| A 换链 | `extension/popup/{tasks,recovery}.js`、`extension/sw/{tasks,recovery}.js`、`extension/host.js`、`crates/cli/src/native/summary.rs`（`await_link` 仅在 `relink` 能力存在时注册）、`crates/manager/src/{recovery,relink}.rs`、`crates/window/src/dialogs.rs` |
| B HLS 分组与选轨 | `extension/lib/{groups,tracks,m3u8}.js`、`extension/content/media.js`、`extension/background.js`（`attachTrackOptions` 依赖 hello `track`）、`crates/hls/src/{run,tracks,join}.rs`、`crates/daemon/src/tools.rs`（ffmpeg 查找） |
| C 反馈卡与全屏 | `extension/content/feedback.js` 支持挂载到全屏容器。`extension/background.js` 的唯一 `recordCapture` 调用传空文档 ID，`extension/sw/feedback.js` 因此走非卡片路径；页面悬浮按钮挂在 `documentElement`，不含全屏元素 |

扩展文字取自 `extension/_locales/{zh_CN,en}/messages.json`。桌面文字取自 `crates/window/src/text.rs`、`crates/window/src/priority_ui.rs`、`crates/window/src/model.rs` 和托盘实现 `crates/daemon/src/tray_win.rs`。

## 已核验的产物

| 文件 | 字节数 | SHA-256 |
| --- | ---: | --- |
| `dist\Sluice-0.2.0-local-test-windows-x64.zip` | 15632718 | `f7e7aa53671851b9c3f49debaae6f1ebf868d4d272687bb1ee65c6aeba399776` |

首轮离线 release 构建退出 0，用时 6 分 36 秒。隐藏窗口运行 `sluice.exe --version` 输出 `0.2.0`。ZIP 解压后逐项核对全部 55 个文件，复制到 dist 后的 SHA-256 与工作树内原包一致。只运行了版本查询，未安装、发布、打标签、推送或上传。

首轮的暂存、封包与复制命令（按当时实际执行记录保留）：

```powershell
$ErrorActionPreference = 'Stop'
$out = 'target/local-test/artifacts'
$folder = Join-Path $out 'Sluice-0.2.0-local-test'
New-Item -ItemType Directory -Path "$folder/extension" | Out-Null
Copy-Item scripts/install.ps1, scripts/uninstall.ps1, README.md, README.zh-CN.md, LICENSE, THIRD_PARTY_NOTICES.md, crates/window/fonts/GoogleSans-OFL.txt $folder
foreach ($path in (git ls-files extension | Where-Object { $_ -notlike 'extension/test/*' })) {
    $destination = Join-Path $folder $path
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $destination) | Out-Null
    Copy-Item -LiteralPath $path -Destination $destination
}
(Get-ChildItem -LiteralPath $folder -File -Recurse).Count
```

```powershell
$ErrorActionPreference = 'Stop'
$env:SLUICE_NO_AUTOSTART = '1'
$testId = [guid]::NewGuid().ToString('N')
$env:SLUICE_HOME = Join-Path ([IO.Path]::GetTempPath()) "sluice-w2-$testId"
$env:SLUICE_PIPE = "sluice-w2-$testId"
$built = 'target/local-test/release'
$out = 'target/local-test/artifacts'
$folder = Join-Path $out 'Sluice-0.2.0-local-test'
$zip = "$folder-windows-x64.zip"
$programs = 'sluice.exe', 'sluice-window.exe', 'sluicectl.exe', 'sluice-host.exe'
foreach ($name in $programs) {
    $binary = Get-Item -LiteralPath (Join-Path $built $name)
    $bytes = [IO.File]::ReadAllBytes($binary.FullName)
    if ([Text.Encoding]::Latin1.GetString($bytes).Contains($env:USERPROFILE, [StringComparison]::OrdinalIgnoreCase) -or
        [Text.Encoding]::Unicode.GetString($bytes).Contains($env:USERPROFILE, [StringComparison]::OrdinalIgnoreCase)) {
        throw "$name contains the build user's profile path"
    }
    Copy-Item -LiteralPath $binary.FullName -Destination $folder
}
$versionOutput = Join-Path $out 'version.txt'
$versionCheck = Start-Process -FilePath (Resolve-Path "$folder/sluice.exe") -ArgumentList '--version' -Wait -PassThru -WindowStyle Hidden -RedirectStandardOutput $versionOutput
if ($versionCheck.ExitCode -ne 0 -or (Get-Content -LiteralPath $versionOutput -Raw).Trim() -ne '0.2.0') {
    throw 'Unexpected sluice.exe --version output'
}
Compress-Archive -LiteralPath $folder -DestinationPath $zip -CompressionLevel Optimal
$verified = Join-Path $out 'verified'
Expand-Archive -LiteralPath $zip -DestinationPath $verified
$unpacked = Join-Path $verified (Split-Path -Leaf $folder)
$expectedFiles = Get-ChildItem -File -Recurse -LiteralPath $folder
$actualFiles = Get-ChildItem -File -Recurse -LiteralPath $unpacked
if ($expectedFiles.Count -ne $actualFiles.Count) { throw 'Unexpected ZIP file count' }
$folderRoot = (Resolve-Path $folder).Path
foreach ($file in $expectedFiles) {
    $relative = [IO.Path]::GetRelativePath($folderRoot, $file.FullName)
    $extracted = Join-Path $unpacked $relative
    if ((Get-FileHash -LiteralPath $file.FullName).Hash -ne (Get-FileHash -LiteralPath $extracted).Hash) {
        throw "ZIP file differs: $relative"
    }
}
Get-Item -LiteralPath $zip | Select-Object FullName, Length
Get-FileHash -LiteralPath $zip -Algorithm SHA256
```

```powershell
$ErrorActionPreference = 'Stop'
$source = '.\target\local-test\artifacts\Sluice-0.2.0-local-test-windows-x64.zip'
$destination = 'dist\Sluice-0.2.0-local-test-windows-x64.zip'
if (Test-Path -LiteralPath $destination) { throw 'The destination ZIP already exists' }
Copy-Item -LiteralPath $source -Destination $destination
$item = Get-Item -LiteralPath $destination
$hash = (Get-FileHash -LiteralPath $destination -Algorithm SHA256).Hash
if ($hash -ne (Get-FileHash -LiteralPath $source -Algorithm SHA256).Hash) { throw 'Copied ZIP differs' }
[pscustomobject]@{Path=$item.FullName; Bytes=$item.Length; SHA256=$hash} | Format-List
```

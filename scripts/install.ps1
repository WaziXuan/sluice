# Sluice 安装脚本 / Installs Sluice
#
# 必须在真正的终端里运行（PowerShell 窗口、Windows Terminal 或 cmd 里启动的
# powershell.exe / pwsh.exe）。不要从 PowerShell ISE、Visual Studio 的任务窗口
# 或其它非交互宿主里运行，那样文件和注册表写入的路径可能与预期不同。
#
# 用法（在解压后的发布包里，或在源码仓库的 scripts 目录里）：
#   powershell -ExecutionPolicy Bypass -File install.ps1     安装、设置开机启动并启动
#   ... install.ps1 -NoAutostart    不设置开机启动，已经设置的也取消
#   ... install.ps1 -Autostart      设置开机启动
#   两个都不写：第一次安装时设置；已经装过的保持原样
#   ... install.ps1 -NoStart        安装后不启动
#   ... install.ps1 -WhatIf         只显示会做什么，不改动系统
#   ... install.ps1 -BuildDir D:\path\to\target\release
#
# 做的事：
#   1. 如果装过的 Sluice 正在运行，让它保存进度并退出
#   2. 把 sluice.exe、sluice-window.exe、sluicectl.exe、sluice-host.exe 和
#      uninstall.ps1 复制到 %LOCALAPPDATA%\Programs\Sluice，浏览器扩展放在
#      它里面的 extension 文件夹，以后更新也在同一个位置
#   3. 写入 Chrome Native Messaging 主机清单 com.wazixuan.sluice.json，并在
#      HKCU 注册（只影响当前用户，不需要管理员权限）
#   4. 在开始菜单放快捷方式，并在“已安装的应用”里登记
#   5. 在 HKCU 的 Run 键写入开机启动（sluice.exe --background），见上
#   6. 在后台启动 Sluice，除非 -NoStart
#
# 只写当前用户（HKCU 和用户目录），不需要管理员权限，不触碰系统目录。

[CmdletBinding(SupportsShouldProcess = $true, ConfirmImpact = 'Medium')]
param(
    [switch]$NoAutostart,
    [switch]$Autostart,
    [switch]$NoStart,
    [string]$BuildDir = '',
    # 只给测试用：用这个文件夹和一个不相干的注册表项代替真正的位置。
    [string]$TestRoot = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$HostName = 'com.wazixuan.sluice'
# 本地加载的扩展（对应 extension/manifest.json 的 key）和 Chrome 应用店里的扩展。
# 与 crates/core/src/lib.rs 的 EXTENSION_IDS 一致。
$ExtensionIds = @('lbccoeajhedfilhindjbnkmnjecnhfhl', 'mjgnbhdfpodkooapecjkbahcgipidmpf')
$Local = $env:LOCALAPPDATA
$StartMenu = [Environment]::GetFolderPath('Programs')
$Software = 'HKCU:\Software'
if ($TestRoot) {
    $Local = $TestRoot
    $StartMenu = $TestRoot
    $Software = "HKCU:\Software\Sluice-test\$(Split-Path -Leaf $TestRoot)"
}
$InstallDir = Join-Path $Local 'Programs\Sluice'
$RegHostsKeys = @(
    "$Software\Google\Chrome\NativeMessagingHosts\$HostName",
    "$Software\Microsoft\Edge\NativeMessagingHosts\$HostName"
)
$RunKey = "$Software\Microsoft\Windows\CurrentVersion\Run"
$RunValueName = 'Sluice'
$UninstallKey = "$Software\Microsoft\Windows\CurrentVersion\Uninstall\Sluice"
$Shortcut = Join-Path $StartMenu 'Sluice.lnk'
$Binaries = @('sluice.exe', 'sluice-window.exe', 'sluicectl.exe', 'sluice-host.exe')

$Language = if ($env:SLUICE_LANG) { $env:SLUICE_LANG } else { (Get-UICulture).Name }
function Say([string]$Chinese, [string]$English) {
    if ($Language -like 'zh*') { $Chinese } else { $English }
}

if ($Autostart -and $NoAutostart) {
    throw (Say '-Autostart 和 -NoAutostart 只能用一个。' 'Use only one of -Autostart and -NoAutostart.')
}

if ([string]::IsNullOrWhiteSpace($BuildDir)) {
    if (Test-Path -LiteralPath (Join-Path $PSScriptRoot 'sluice.exe') -PathType Leaf) {
        # 发布包：程序就在脚本旁边。
        $BuildDir = $PSScriptRoot
    } else {
        $BuildDir = Join-Path (Split-Path -Parent $PSScriptRoot) 'target\release'
    }
}

function Write-Step([string]$Message) {
    Write-Host $Message
}

if (-not (Test-Path -LiteralPath $BuildDir -PathType Container)) {
    throw (Say "找不到构建目录 $BuildDir。先在仓库根目录运行 cargo build --release，或用 -BuildDir 指定目录。" "There is no folder $BuildDir. Run cargo build --release in the repository first, or name the folder with -BuildDir.")
}

$missing = @()
foreach ($name in $Binaries) {
    if (-not (Test-Path -LiteralPath (Join-Path $BuildDir $name) -PathType Leaf)) {
        $missing += $name
    }
}
# 发布包里扩展在脚本旁边，源码仓库里在上一级。
$ExtensionSource = Join-Path $PSScriptRoot 'extension'
if (-not (Test-Path -LiteralPath $ExtensionSource -PathType Container)) {
    $ExtensionSource = Join-Path (Split-Path -Parent $PSScriptRoot) 'extension'
}
if (-not (Test-Path -LiteralPath (Join-Path $ExtensionSource 'manifest.json') -PathType Leaf)) {
    $missing += 'extension'
}
if ($missing.Count -gt 0) {
    throw (Say "目录 $BuildDir 里缺少：$($missing -join ', ')。请重新下载发布包，或先运行 cargo build --release。" "$BuildDir lacks $($missing -join ', '). Download the release again, or run cargo build --release first.")
}

$exePath = Join-Path $InstallDir 'sluice.exe'
$hostPath = Join-Path $InstallDir 'sluice-host.exe'
$manifestPath = Join-Path $InstallDir "$HostName.json"
# 只有第一次安装才自己决定开机启动。
$upgrade = Test-Path -LiteralPath $exePath -PathType Leaf

function Get-Installed([string]$Name) {
    $path = Join-Path $InstallDir "$Name.exe"
    Get-Process -Name $Name -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $path }
}

# 1. 让正在运行的旧版本自己退出，它会先保存下载进度
if (@(Get-Installed 'sluice').Count -gt 0) {
    if ($PSCmdlet.ShouldProcess($exePath, (Say '让正在运行的 Sluice 退出' 'Ask the running Sluice to quit'))) {
        $env:SLUICE_NO_AUTOSTART = '1'
        & (Join-Path $InstallDir 'sluicectl.exe') quit | Out-Null
        Remove-Item Env:\SLUICE_NO_AUTOSTART
        $until = (Get-Date).AddSeconds(15)
        while (@(Get-Installed 'sluice').Count -gt 0) {
            if ((Get-Date) -gt $until) {
                throw (Say 'Sluice 没有退出。请在托盘图标的菜单里选“退出”，然后重新运行。' 'Sluice did not quit. Choose Quit (退出) in the menu of its tray icon, then run this again.')
            }
            Start-Sleep -Milliseconds 200
        }
        Write-Step (Say '已让正在运行的 Sluice 退出' 'Sluice has quit')
    }
}

# 2. 复制程序文件
if ($PSCmdlet.ShouldProcess($InstallDir, (Say "创建目录并复制 $($Binaries -join ', ')" "Create the folder and copy $($Binaries -join ', ')"))) {
    New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
    # 上一次自动更新留下的记录，对手动安装的版本没有意义。
    Remove-Item -LiteralPath (Join-Path $InstallDir 'update.json') -Force -ErrorAction SilentlyContinue
    foreach ($name in $Binaries) {
        $place = Join-Path $InstallDir $name
        if (Test-Path -LiteralPath $place -PathType Leaf) {
            # 正在运行的程序不能覆盖，但可以改名。旧文件由 Sluice 下次启动时清理。
            $old = '{0}.old-{1}.exe' -f [IO.Path]::GetFileNameWithoutExtension($name), (Get-Date).Ticks
            Rename-Item -LiteralPath $place -NewName $old
            Copy-Item -LiteralPath (Join-Path $BuildDir $name) -Destination $place
            Remove-Item -LiteralPath (Join-Path $InstallDir $old) -Force -ErrorAction SilentlyContinue
        } else {
            Copy-Item -LiteralPath (Join-Path $BuildDir $name) -Destination $place
        }
    }
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'uninstall.ps1') -Destination $InstallDir -Force
    Write-Step (Say "已复制程序到 $InstallDir" "Copied the programs to $InstallDir")
}

# 扩展整个换掉：先放到旁边再改名，中途失败时旧的还在。
$extensionPath = Join-Path $InstallDir 'extension'
if ($PSCmdlet.ShouldProcess($extensionPath, (Say '放入浏览器扩展' 'Put the browser extension there'))) {
    $new = "$extensionPath.new"
    $old = "$extensionPath.old"
    try {
        foreach ($path in $new, $old) {
            if (Test-Path -LiteralPath $path) { Remove-Item -LiteralPath $path -Recurse -Force }
        }
        New-Item -ItemType Directory -Path $new | Out-Null
        Get-ChildItem -LiteralPath $ExtensionSource | Where-Object { $_.Name -ne 'test' } |
            Copy-Item -Destination $new -Recurse
        if (Test-Path -LiteralPath $extensionPath) { Rename-Item -LiteralPath $extensionPath -NewName 'extension.old' }
        Rename-Item -LiteralPath $new -NewName 'extension'
        Write-Step (Say "浏览器扩展在 $extensionPath" "The browser extension is in $extensionPath")
    } catch {
        if (-not (Test-Path -LiteralPath $extensionPath) -and (Test-Path -LiteralPath $old)) {
            Rename-Item -LiteralPath $old -NewName 'extension'
        }
        Write-Warning (Say "没能更新浏览器扩展：$_ 关掉打开着这个文件夹的程序，然后重新运行。" "The browser extension was not updated: $_ Close whatever has this folder open, then run this again.")
    }
    foreach ($path in $new, $old) {
        Remove-Item -LiteralPath $path -Recurse -Force -ErrorAction SilentlyContinue
    }
}

# 3. Native Messaging 主机清单与注册
$manifest = [ordered]@{
    name            = $HostName
    description     = 'Sluice native messaging host'
    path            = $hostPath
    type            = 'stdio'
    allowed_origins = @($ExtensionIds | ForEach-Object { "chrome-extension://$_/" })
}
$manifestJson = $manifest | ConvertTo-Json -Depth 4

if ($PSCmdlet.ShouldProcess($manifestPath, (Say '写入 Native Messaging 主机清单' 'Write the native messaging manifest'))) {
    # UTF-8 不带 BOM，Chrome 读清单时要求纯 JSON。
    [System.IO.File]::WriteAllText($manifestPath, $manifestJson, (New-Object System.Text.UTF8Encoding($false)))
    Write-Step (Say "已写入 $manifestPath" "Wrote $manifestPath")
}

foreach ($regKey in $RegHostsKeys) {
    if ($PSCmdlet.ShouldProcess($regKey, (Say "注册 Native Messaging 主机，默认值 = $manifestPath" "Register the native messaging host as $manifestPath"))) {
        if (-not (Test-Path -LiteralPath $regKey)) {
            New-Item -Path $regKey -Force | Out-Null
        }
        Set-ItemProperty -LiteralPath $regKey -Name '(default)' -Value $manifestPath
        Write-Step (Say "已注册 $regKey" "Registered $regKey")
    }
}

# 4. 开始菜单与“已安装的应用”
if ($PSCmdlet.ShouldProcess($Shortcut, (Say '创建开始菜单快捷方式' 'Create the Start menu shortcut'))) {
    $link = (New-Object -ComObject WScript.Shell).CreateShortcut($Shortcut)
    $link.TargetPath = $exePath
    $link.WorkingDirectory = $InstallDir
    $link.Description = 'Sluice'
    $link.Save()
    Write-Step (Say "已创建 $Shortcut" "Created $Shortcut")
}

if ($PSCmdlet.ShouldProcess($UninstallKey, (Say '登记到“已安装的应用”' 'Add Sluice to Installed apps'))) {
    if (-not (Test-Path -LiteralPath $UninstallKey)) {
        New-Item -Path $UninstallKey -Force | Out-Null
    }
    $shell = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
    $uninstall = "`"$shell`" -NoProfile -ExecutionPolicy Bypass -File `"$(Join-Path $InstallDir 'uninstall.ps1')`" -Pause"
    # 不写版本号：Sluice 自己更新之后它就不对了。
    $entry = @{
        DisplayName     = 'Sluice'
        DisplayIcon     = $exePath
        InstallLocation = $InstallDir
        Publisher       = 'WaziXuan'
        URLInfoAbout    = 'https://github.com/WaziXuan/sluice'
        UninstallString = $uninstall
    }
    foreach ($name in $entry.Keys) {
        Set-ItemProperty -LiteralPath $UninstallKey -Name $name -Value $entry[$name]
    }
    foreach ($name in 'NoModify', 'NoRepair') {
        Set-ItemProperty -LiteralPath $UninstallKey -Name $name -Value 1 -Type DWord
    }
    Write-Step (Say '已登记到“已安装的应用”' 'Added Sluice to Installed apps')
}

# 5. 开机启动
$current = $null
if (Test-Path -LiteralPath $RunKey) {
    $current = Get-ItemProperty -LiteralPath $RunKey -Name $RunValueName -ErrorAction SilentlyContinue
}
# 升级时保持原样：关掉的不会又打开，开着的顺便修好路径。
$wanted = $Autostart -or (-not $NoAutostart -and (-not $upgrade -or $null -ne $current))
if ($wanted) {
    $runCommand = "`"$exePath`" --background"
    if ($PSCmdlet.ShouldProcess($RunKey, (Say "设置开机启动 $RunValueName = $runCommand" "Start $RunValueName at sign-in: $runCommand"))) {
        if (-not (Test-Path -LiteralPath $RunKey)) {
            New-Item -Path $RunKey -Force | Out-Null
        }
        Set-ItemProperty -LiteralPath $RunKey -Name $RunValueName -Value $runCommand
        Write-Step (Say "已设置开机启动：$runCommand" "Sluice starts at sign-in: $runCommand")
    }
} elseif ($null -ne $current) {
    if ($PSCmdlet.ShouldProcess($RunKey, (Say "取消开机启动 $RunValueName" "No longer start $RunValueName at sign-in"))) {
        Remove-ItemProperty -LiteralPath $RunKey -Name $RunValueName -Force
        Write-Step (Say '已取消开机启动' 'Sluice no longer starts at sign-in')
    }
} else {
    Write-Step (Say '没有设置开机启动。需要时加 -Autostart。' 'Sluice does not start at sign-in. Add -Autostart if you want that.')
}

# 6. 启动（可选）
if (-not $NoStart) {
    if ($PSCmdlet.ShouldProcess($exePath, (Say '在后台启动' 'Start in the background'))) {
        Start-Process -FilePath $exePath -ArgumentList '--background' -WorkingDirectory $InstallDir
        Write-Step (Say '已在后台启动，图标在托盘里' 'Started in the background; the icon is in the tray')
    }
}

if ($WhatIfPreference) {
    Write-Step (Say '这是 -WhatIf 试运行，没有改动任何文件或注册表。' 'This was a trial run with -WhatIf. Nothing was changed.')
} else {
    Write-Step (Say '安装完成。从开始菜单打开 Sluice 即可使用。' 'Done. Open Sluice from the Start menu.')
    Write-Step (Say "用 Sluice 自己的扩展：在 chrome://extensions 里加载 $extensionPath；已经从这里加载过的，点一下它的重新加载按钮。" "For Sluice's own extension, load $extensionPath at chrome://extensions. If it is already loaded from there, press its reload button.")
}

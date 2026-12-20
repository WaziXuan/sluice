# Sluice 安装脚本
#
# 必须在真正的终端里运行（PowerShell 窗口、Windows Terminal 或 cmd 里启动的
# powershell.exe / pwsh.exe）。不要从 PowerShell ISE、Visual Studio 的任务窗口
# 或其它非交互宿主里运行，那样文件和注册表写入的路径可能与预期不同。
#
# 用法（在解压后的发布包里，或在源码仓库的 scripts 目录里）：
#   powershell -ExecutionPolicy Bypass -File install.ps1     安装、设置开机启动并启动
#   ... install.ps1 -NoAutostart    不设置开机启动
#   ... install.ps1 -NoStart        安装后不启动
#   ... install.ps1 -WhatIf         只显示会做什么，不改动系统
#   ... install.ps1 -BuildDir D:\path\to\target\release
#
# 做的事：
#   1. 如果装过的 Sluice 正在运行，让它保存进度并退出
#   2. 把 sluice.exe、sluice-window.exe、sluicectl.exe、sluice-host.exe 和
#      uninstall.ps1 复制到 %LOCALAPPDATA%\Programs\Sluice
#   3. 写入 Chrome Native Messaging 主机清单 com.wazixuan.sluice.json，并在
#      HKCU 注册（只影响当前用户，不需要管理员权限）
#   4. 在开始菜单放快捷方式，并在“已安装的应用”里登记
#   5. 在 HKCU 的 Run 键写入开机启动（sluice.exe --background），除非 -NoAutostart
#   6. 在后台启动 Sluice，除非 -NoStart
#
# 只写当前用户（HKCU 和用户目录），不需要管理员权限，不触碰系统目录。

[CmdletBinding(SupportsShouldProcess = $true, ConfirmImpact = 'Medium')]
param(
    [switch]$NoAutostart,
    [switch]$NoStart,
    [string]$BuildDir = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$HostName = 'com.wazixuan.sluice'
# 本地加载的扩展（对应 extension/manifest.json 的 key）和 Chrome 应用店里的扩展。
# 与 crates/core/src/lib.rs 的 EXTENSION_IDS 一致。
$ExtensionIds = @('lbccoeajhedfilhindjbnkmnjecnhfhl', 'mjgnbhdfpodkooapecjkbahcgipidmpf')
$InstallDir = Join-Path $env:LOCALAPPDATA 'Programs\Sluice'
$RegHostsKey = "HKCU:\Software\Google\Chrome\NativeMessagingHosts\$HostName"
$RunKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$RunValueName = 'Sluice'
$UninstallKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Sluice'
$Shortcut = Join-Path ([Environment]::GetFolderPath('Programs')) 'Sluice.lnk'
$Binaries = @('sluice.exe', 'sluice-window.exe', 'sluicectl.exe', 'sluice-host.exe')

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
    throw "找不到构建目录 $BuildDir。先在仓库根目录运行 cargo build --release，或用 -BuildDir 指定目录。"
}

$missing = @()
foreach ($name in $Binaries) {
    if (-not (Test-Path -LiteralPath (Join-Path $BuildDir $name) -PathType Leaf)) {
        $missing += $name
    }
}
if ($missing.Count -gt 0) {
    throw "目录 $BuildDir 里缺少：$($missing -join ', ')。请重新下载发布包，或先运行 cargo build --release。"
}

$exePath = Join-Path $InstallDir 'sluice.exe'
$hostPath = Join-Path $InstallDir 'sluice-host.exe'
$manifestPath = Join-Path $InstallDir "$HostName.json"

function Get-Installed([string]$Name) {
    $path = Join-Path $InstallDir "$Name.exe"
    Get-Process -Name $Name -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $path }
}

# 1. 让正在运行的旧版本自己退出，它会先保存下载进度
if (@(Get-Installed 'sluice').Count -gt 0) {
    if ($PSCmdlet.ShouldProcess($exePath, '让正在运行的 Sluice 退出')) {
        $env:SLUICE_NO_AUTOSTART = '1'
        & (Join-Path $InstallDir 'sluicectl.exe') quit | Out-Null
        Remove-Item Env:\SLUICE_NO_AUTOSTART
        $until = (Get-Date).AddSeconds(15)
        while (@(Get-Installed 'sluice').Count -gt 0) {
            if ((Get-Date) -gt $until) {
                throw 'Sluice 没有退出。请在托盘图标的菜单里选“退出”，然后重新运行。'
            }
            Start-Sleep -Milliseconds 200
        }
        Write-Step '已让正在运行的 Sluice 退出'
    }
}

# 2. 复制程序文件
if ($PSCmdlet.ShouldProcess($InstallDir, "创建目录并复制 $($Binaries -join ', ')")) {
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
    Write-Step "已复制程序到 $InstallDir"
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

if ($PSCmdlet.ShouldProcess($manifestPath, '写入 Native Messaging 主机清单')) {
    # UTF-8 不带 BOM，Chrome 读清单时要求纯 JSON。
    [System.IO.File]::WriteAllText($manifestPath, $manifestJson, (New-Object System.Text.UTF8Encoding($false)))
    Write-Step "已写入 $manifestPath"
}

if ($PSCmdlet.ShouldProcess($RegHostsKey, "注册 Native Messaging 主机，默认值 = $manifestPath")) {
    if (-not (Test-Path -LiteralPath $RegHostsKey)) {
        New-Item -Path $RegHostsKey -Force | Out-Null
    }
    Set-ItemProperty -LiteralPath $RegHostsKey -Name '(default)' -Value $manifestPath
    Write-Step "已注册 $RegHostsKey"
}

# 4. 开始菜单与“已安装的应用”
if ($PSCmdlet.ShouldProcess($Shortcut, '创建开始菜单快捷方式')) {
    $link = (New-Object -ComObject WScript.Shell).CreateShortcut($Shortcut)
    $link.TargetPath = $exePath
    $link.WorkingDirectory = $InstallDir
    $link.Description = 'Sluice'
    $link.Save()
    Write-Step "已创建 $Shortcut"
}

if ($PSCmdlet.ShouldProcess($UninstallKey, '登记到“已安装的应用”')) {
    if (-not (Test-Path -LiteralPath $UninstallKey)) {
        New-Item -Path $UninstallKey -Force | Out-Null
    }
    $uninstall = "powershell.exe -NoProfile -ExecutionPolicy Bypass -File `"$(Join-Path $InstallDir 'uninstall.ps1')`""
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
    Write-Step '已登记到“已安装的应用”'
}

# 5. 开机启动（可选）
if ($NoAutostart) {
    Write-Step '按 -NoAutostart 跳过开机启动。'
} else {
    $runCommand = "`"$exePath`" --background"
    if ($PSCmdlet.ShouldProcess($RunKey, "设置开机启动 $RunValueName = $runCommand")) {
        if (-not (Test-Path -LiteralPath $RunKey)) {
            New-Item -Path $RunKey -Force | Out-Null
        }
        Set-ItemProperty -LiteralPath $RunKey -Name $RunValueName -Value $runCommand
        Write-Step "已设置开机启动：$runCommand"
    }
}

# 6. 启动（可选）
if (-not $NoStart) {
    if ($PSCmdlet.ShouldProcess($exePath, '在后台启动')) {
        Start-Process -FilePath $exePath -ArgumentList '--background' -WorkingDirectory $InstallDir
        Write-Step '已在后台启动，图标在托盘里'
    }
}

if ($WhatIfPreference) {
    Write-Step '这是 -WhatIf 试运行，没有改动任何文件或注册表。'
} else {
    Write-Step '安装完成。从开始菜单打开 Sluice 即可使用。'
}

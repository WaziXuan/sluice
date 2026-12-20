# Sluice 卸载脚本
#
# 必须在真正的终端里运行（PowerShell 窗口、Windows Terminal 或 cmd 里启动的
# powershell.exe / pwsh.exe）。不要从 PowerShell ISE 或其它非交互宿主里运行。
#
# 用法：
#   pwsh -File scripts\uninstall.ps1              撤销安装，保留数据和已下载的文件
#   pwsh -File scripts\uninstall.ps1 -Purge       同时删除数据目录 %LOCALAPPDATA%\Sluice
#   pwsh -File scripts\uninstall.ps1 -WhatIf      只显示会做什么，不改动系统
#
# 做的事：
#   1. 让正在运行的 Sluice 保存进度并退出
#   2. 删除 HKCU 的 Native Messaging 主机注册和清单文件
#   3. 删除 HKCU 的开机启动项、开始菜单快捷方式和“已安装的应用”里的登记
#   4. 删除 %LOCALAPPDATA%\Programs\Sluice 里的程序文件
#   5. 只有加了 -Purge 才删除 %LOCALAPPDATA%\Sluice（任务记录、设置、日志）。
#      下载好的文件在“下载”文件夹里，脚本从不删除它们。
#
# 只动当前用户（HKCU 和 %LOCALAPPDATA%），不需要管理员权限。

[CmdletBinding(SupportsShouldProcess = $true, ConfirmImpact = 'Medium')]
param(
    [switch]$Purge
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$HostName = 'com.wazixuan.sluice'
$InstallDir = Join-Path $env:LOCALAPPDATA 'Programs\Sluice'
$DataDir = Join-Path $env:LOCALAPPDATA 'Sluice'
$RegHostsKey = "HKCU:\Software\Google\Chrome\NativeMessagingHosts\$HostName"
$RunKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$RunValueName = 'Sluice'
$UninstallKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Sluice'
$Shortcut = Join-Path ([Environment]::GetFolderPath('Programs')) 'Sluice.lnk'
$InstalledFiles = @(
    'sluice.exe',
    'sluice-window.exe',
    'sluicectl.exe',
    'sluice-host.exe',
    "$HostName.json",
    'update.json',
    'uninstall.ps1'
)

function Write-Step([string]$Message) {
    Write-Host $Message
}

# 1. 让正在运行的 Sluice 自己退出
$exePath = Join-Path $InstallDir 'sluice.exe'
function Test-Running {
    @(Get-Process -Name 'sluice' -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $exePath }).Count -gt 0
}
if (Test-Running) {
    if ($PSCmdlet.ShouldProcess($exePath, '让正在运行的 Sluice 退出')) {
        $env:SLUICE_NO_AUTOSTART = '1'
        & (Join-Path $InstallDir 'sluicectl.exe') quit | Out-Null
        Remove-Item Env:\SLUICE_NO_AUTOSTART
        $until = (Get-Date).AddSeconds(15)
        while (Test-Running) {
            if ((Get-Date) -gt $until) {
                throw 'Sluice 没有退出。请在托盘图标的菜单里选“退出”，然后重新运行。'
            }
            Start-Sleep -Milliseconds 200
        }
        Write-Step '已让正在运行的 Sluice 退出'
    }
}

# 2. Native Messaging 注册与清单
if (Test-Path -LiteralPath $RegHostsKey) {
    if ($PSCmdlet.ShouldProcess($RegHostsKey, '删除 Native Messaging 主机注册')) {
        Remove-Item -LiteralPath $RegHostsKey -Recurse -Force
        Write-Step "已删除注册表项 $RegHostsKey"
    }
} else {
    Write-Step "注册表里没有 $RegHostsKey，跳过。"
}

# 3. 开机启动、开始菜单和“已安装的应用”
if (Test-Path -LiteralPath $RunKey) {
    $existing = Get-ItemProperty -LiteralPath $RunKey -Name $RunValueName -ErrorAction SilentlyContinue
    if ($null -ne $existing) {
        if ($PSCmdlet.ShouldProcess($RunKey, "删除开机启动项 $RunValueName")) {
            Remove-ItemProperty -LiteralPath $RunKey -Name $RunValueName -Force
            Write-Step "已删除开机启动项 $RunValueName"
        }
    } else {
        Write-Step "开机启动项 $RunValueName 不存在，跳过。"
    }
}

if (Test-Path -LiteralPath $Shortcut -PathType Leaf) {
    if ($PSCmdlet.ShouldProcess($Shortcut, '删除开始菜单快捷方式')) {
        Remove-Item -LiteralPath $Shortcut -Force
        Write-Step "已删除 $Shortcut"
    }
}
if (Test-Path -LiteralPath $UninstallKey) {
    if ($PSCmdlet.ShouldProcess($UninstallKey, '删除“已安装的应用”里的登记')) {
        Remove-Item -LiteralPath $UninstallKey -Recurse -Force
        Write-Step '已删除“已安装的应用”里的登记'
    }
}

# 4. 程序文件，连同更新时留下的旧版本
$removedAny = $false
$stage = Join-Path $InstallDir 'update'
if (Test-Path -LiteralPath $stage -PathType Container) {
    if ($PSCmdlet.ShouldProcess($stage, '删除下载好的更新')) {
        Remove-Item -LiteralPath $stage -Recurse -Force
    }
}
if (Test-Path -LiteralPath $InstallDir -PathType Container) {
    $InstalledFiles += @(Get-ChildItem -LiteralPath $InstallDir -File |
        Where-Object { $_.Name -match '^sluice(ctl|-host|-window)?\.old-\d+\.exe$' } |
        ForEach-Object { $_.Name })
}
foreach ($name in $InstalledFiles) {
    $path = Join-Path $InstallDir $name
    if (Test-Path -LiteralPath $path -PathType Leaf) {
        if ($PSCmdlet.ShouldProcess($path, '删除程序文件')) {
            Remove-Item -LiteralPath $path -Force
            Write-Step "已删除 $path"
        }
        $removedAny = $true
    }
}
if (Test-Path -LiteralPath $InstallDir -PathType Container) {
    $left = @(Get-ChildItem -LiteralPath $InstallDir -Force -ErrorAction SilentlyContinue)
    if ($left.Count -eq 0) {
        if ($PSCmdlet.ShouldProcess($InstallDir, '删除空目录')) {
            Remove-Item -LiteralPath $InstallDir -Force
            Write-Step "已删除空目录 $InstallDir"
        }
    } else {
        Write-Step "目录 $InstallDir 里还有其它文件，保留不动。"
    }
}
if (-not $removedAny) {
    Write-Step "安装目录 $InstallDir 里没有找到要删除的程序文件。"
}

# 5. 数据目录（只有 -Purge 才删）
if ($Purge) {
    if (Test-Path -LiteralPath $DataDir -PathType Container) {
        if ($PSCmdlet.ShouldProcess($DataDir, '删除设置、任务记录和日志（-Purge）')) {
            Remove-Item -LiteralPath $DataDir -Recurse -Force
            Write-Step "已删除数据目录 $DataDir"
        }
    } else {
        Write-Step "数据目录 $DataDir 不存在，跳过。"
    }
} else {
    Write-Step "保留数据目录 $DataDir（加 -Purge 才会删除）。下载好的文件不受影响。"
}

if ($WhatIfPreference) {
    Write-Step '这是 -WhatIf 试运行，没有改动任何文件或注册表。'
} else {
    Write-Step '卸载完成。Chrome 扩展需要在 chrome://extensions 里手动移除。'
}

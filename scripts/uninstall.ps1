# Sluice 卸载脚本 / Uninstalls Sluice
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
#   2. 删除 HKCU 的 Native Messaging 主机注册、开机启动项和开始菜单快捷方式
#   3. 结束从安装目录里运行的窗口、命令行和浏览器连接程序，删除程序文件
#   4. 只有加了 -Purge 才删除 %LOCALAPPDATA%\Sluice（任务记录、设置、日志）。
#      下载好的文件在“下载”文件夹里，脚本从不删除它们。
#   5. 最后才删除“已安装的应用”里的登记。有文件删不掉时保留登记，可以再卸载一次。
#
# 只动当前用户（HKCU 和 %LOCALAPPDATA%），不需要管理员权限。

[CmdletBinding(SupportsShouldProcess = $true, ConfirmImpact = 'Medium')]
param(
    [switch]$Purge,
    # 没能卸载时等一下再关窗口，好让人看到原因。“已安装的应用”里的登记带着它。
    [switch]$Pause,
    # 只给测试用：用这个文件夹和一个不相干的注册表项代替真正的位置。
    [string]$TestRoot = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Wait-Reader {
    if ($Pause) { [void](Read-Host (Say '按回车键关闭' 'Press Enter to close')) }
}
trap {
    Write-Host $_
    Wait-Reader
    exit 1
}

$HostName = 'com.wazixuan.sluice'
$Local = $env:LOCALAPPDATA
$StartMenu = [Environment]::GetFolderPath('Programs')
$Software = 'HKCU:\Software'
if ($TestRoot) {
    $Local = $TestRoot
    $StartMenu = $TestRoot
    $Software = "HKCU:\Software\Sluice-test\$(Split-Path -Leaf $TestRoot)"
}
$InstallDir = Join-Path $Local 'Programs\Sluice'
$DataDir = Join-Path $Local 'Sluice'
$RegHostsKeys = @(
    "$Software\Google\Chrome\NativeMessagingHosts\$HostName",
    "$Software\Microsoft\Edge\NativeMessagingHosts\$HostName"
)
$RunKey = "$Software\Microsoft\Windows\CurrentVersion\Run"
$RunValueName = 'Sluice'
$UninstallKey = "$Software\Microsoft\Windows\CurrentVersion\Uninstall\Sluice"
$Shortcut = Join-Path $StartMenu 'Sluice.lnk'
$Programs = @('sluice.exe', 'sluice-window.exe', 'sluicectl.exe', 'sluice-host.exe')

$Language = if ($env:SLUICE_LANG) { $env:SLUICE_LANG } else { (Get-UICulture).Name }
function Say([string]$Chinese, [string]$English) {
    if ($Language -like 'zh*') { $Chinese } else { $English }
}

function Write-Step([string]$Message) {
    Write-Host $Message
}

function Get-Installed([string]$Name) {
    $path = Join-Path $InstallDir $Name
    Get-Process -Name ([IO.Path]::GetFileNameWithoutExtension($Name)) -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $path }
}

# 1. 让正在运行的 Sluice 自己退出
$exePath = Join-Path $InstallDir 'sluice.exe'
$ctlPath = Join-Path $InstallDir 'sluicectl.exe'
if (@(Get-Installed 'sluice.exe').Count -gt 0 -and (Test-Path -LiteralPath $ctlPath -PathType Leaf)) {
    if ($PSCmdlet.ShouldProcess($exePath, (Say '让正在运行的 Sluice 退出' 'Ask the running Sluice to quit'))) {
        $env:SLUICE_NO_AUTOSTART = '1'
        & $ctlPath quit | Out-Null
        Remove-Item Env:\SLUICE_NO_AUTOSTART
        $until = (Get-Date).AddSeconds(15)
        while (@(Get-Installed 'sluice.exe').Count -gt 0) {
            if ((Get-Date) -gt $until) {
                throw (Say 'Sluice 没有退出。请在托盘图标的菜单里选“退出”，然后重新运行。' 'Sluice did not quit. Choose Quit (退出) in the menu of its tray icon, then run this again.')
            }
            Start-Sleep -Milliseconds 200
        }
        Write-Step (Say '已让正在运行的 Sluice 退出' 'Sluice has quit')
    }
}

# 2. Native Messaging 注册（先删，浏览器就不会再启动 sluice-host.exe）、开机启动、开始菜单
foreach ($regKey in $RegHostsKeys) {
    if (Test-Path -LiteralPath $regKey) {
        if ($PSCmdlet.ShouldProcess($regKey, (Say '删除 Native Messaging 主机注册' 'Remove the native messaging host'))) {
            Remove-Item -LiteralPath $regKey -Recurse -Force
            Write-Step (Say "已删除注册表项 $regKey" "Removed the registry key $regKey")
        }
    }
}

if (Test-Path -LiteralPath $RunKey) {
    $existing = Get-ItemProperty -LiteralPath $RunKey -Name $RunValueName -ErrorAction SilentlyContinue
    if ($null -ne $existing) {
        if ($PSCmdlet.ShouldProcess($RunKey, (Say "删除开机启动项 $RunValueName" "Remove $RunValueName from the programs that start at sign-in"))) {
            Remove-ItemProperty -LiteralPath $RunKey -Name $RunValueName -Force
            Write-Step (Say "已删除开机启动项 $RunValueName" 'Sluice no longer starts at sign-in')
        }
    }
}

if (Test-Path -LiteralPath $Shortcut -PathType Leaf) {
    if ($PSCmdlet.ShouldProcess($Shortcut, (Say '删除开始菜单快捷方式' 'Remove the Start menu shortcut'))) {
        Remove-Item -LiteralPath $Shortcut -Force
        Write-Step (Say "已删除 $Shortcut" "Removed $Shortcut")
    }
}

# 3. 程序文件，连同更新时留下的旧版本
$kept = @()
$removedAny = $false

# 只结束从安装目录里运行的程序。它们不保存下载进度，后台已经存好了。
function Stop-Installed {
    foreach ($name in $Programs) {
        foreach ($process in @(Get-Installed $name)) {
            try {
                $process | Stop-Process -Force
                [void]$process.WaitForExit(3000)
            } catch {
                # 结束不了的由下面改名处理。
            }
        }
    }
}

function Remove-Program([string]$Path) {
    for ($try = 1; $try -le 5; $try++) {
        try {
            Remove-Item -LiteralPath $Path -Recurse -Force
            return $true
        } catch {
            Stop-Installed
            Start-Sleep -Milliseconds 200
        }
    }
    # 仍在运行的程序删不掉，但可以改名：挪到临时文件夹，不挡住卸载。
    try {
        $aside = 'sluice-old-{0}{1}' -f [guid]::NewGuid().ToString('N'), [IO.Path]::GetExtension($Path)
        Move-Item -LiteralPath $Path -Destination (Join-Path ([IO.Path]::GetTempPath()) $aside)
        return $true
    } catch {
        return $false
    }
}

if (Test-Path -LiteralPath $InstallDir -PathType Container) {
    $names = $Programs + "$HostName.json", 'update.json', 'update', 'extension', 'extension.old', 'extension.new'
    $names += @(Get-ChildItem -LiteralPath $InstallDir -File |
        Where-Object { $_.Name -match '^sluice(ctl|-host|-window)?\.old-\d+\.exe$' } |
        ForEach-Object { $_.Name })
    if ($PSCmdlet.ShouldProcess($InstallDir, (Say '结束从这里运行的程序' 'End the programs that run from here'))) {
        Stop-Installed
    }
    foreach ($name in $names) {
        $path = Join-Path $InstallDir $name
        if (-not (Test-Path -LiteralPath $path)) { continue }
        $removedAny = $true
        if ($PSCmdlet.ShouldProcess($path, (Say '删除程序文件' 'Remove a program file'))) {
            if (Remove-Program $path) {
                Write-Step (Say "已删除 $path" "Removed $path")
            } else {
                $kept += $path
            }
        }
    }
}
if (-not $removedAny) {
    Write-Step (Say "安装目录 $InstallDir 里没有找到要删除的程序文件。" "There are no program files in $InstallDir.")
}

# 4. 数据目录（只有 -Purge 才删）
if ($Purge) {
    if (Test-Path -LiteralPath $DataDir -PathType Container) {
        if ($PSCmdlet.ShouldProcess($DataDir, (Say '删除设置、任务记录和日志（-Purge）' 'Remove settings, tasks and logs (-Purge)'))) {
            try {
                Remove-Item -LiteralPath $DataDir -Recurse -Force
                Write-Step (Say "已删除数据目录 $DataDir" "Removed the data folder $DataDir")
            } catch {
                $kept += $DataDir
            }
        }
    }
} else {
    Write-Step (Say "保留数据目录 $DataDir（加 -Purge 才会删除）。下载好的文件不受影响。" "Kept the data folder $DataDir (add -Purge to remove it). Downloaded files are not touched.")
}

if ($kept.Count -gt 0) {
    Write-Step (Say '这些没能删除，可能有程序正在使用：' 'These could not be removed; a program may be using them:')
    $kept | ForEach-Object { Write-Step "  $_" }
    Write-Step (Say '其余的已经删除。请关闭使用它们的程序，再卸载一次。' 'Everything else is gone. Close the program that uses them and uninstall again.')
    Wait-Reader
    exit 1
}

# 5. 卸载脚本自己、“已安装的应用”里的登记和空目录
$self = Join-Path $InstallDir 'uninstall.ps1'
if (Test-Path -LiteralPath $self -PathType Leaf) {
    if ($PSCmdlet.ShouldProcess($self, (Say '删除程序文件' 'Remove a program file'))) {
        Remove-Item -LiteralPath $self -Force
    }
}
if (Test-Path -LiteralPath $UninstallKey) {
    if ($PSCmdlet.ShouldProcess($UninstallKey, (Say '删除“已安装的应用”里的登记' 'Remove the entry in Installed apps'))) {
        Remove-Item -LiteralPath $UninstallKey -Recurse -Force
        Write-Step (Say '已删除“已安装的应用”里的登记' 'Removed the entry in Installed apps')
    }
}
if (Test-Path -LiteralPath $InstallDir -PathType Container) {
    if (@(Get-ChildItem -LiteralPath $InstallDir -Force).Count -eq 0) {
        if ($PSCmdlet.ShouldProcess($InstallDir, (Say '删除空目录' 'Remove the empty folder'))) {
            # 有终端正停在这个目录里时删不掉，空目录留着也无妨。
            Remove-Item -LiteralPath $InstallDir -Force -ErrorAction SilentlyContinue
        }
    } else {
        Write-Step (Say "目录 $InstallDir 里还有其它文件，保留不动。" "Kept $InstallDir because it holds other files.")
    }
}

if ($WhatIfPreference) {
    Write-Step (Say '这是 -WhatIf 试运行，没有改动任何文件或注册表。' 'This was a trial run with -WhatIf. Nothing was changed.')
} else {
    Write-Step (Say '卸载完成。Chrome 扩展需要在 chrome://extensions 里手动移除。' 'Sluice is uninstalled. Remove the Chrome extension yourself at chrome://extensions.')
}

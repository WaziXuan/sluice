# 构建发布用的四个 exe，检查后放进一个文件夹。GitHub 的构建和 release.ps1 -Local 用它。
#
#   pwsh scripts\build.ps1 -Out <文件夹>

param([Parameter(Mandatory)][string]$Out)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$Out = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Out)
Set-Location (Join-Path $PSScriptRoot '..')

$programs = 'sluice.exe', 'sluice-window.exe', 'sluicectl.exe', 'sluice-host.exe'
$version = [regex]::Match((Get-Content Cargo.toml -Raw), '(?m)^version = "(\d+\.\d+\.\d+)"').Groups[1].Value
if (-not $version) { throw '版本号要写成 1.2.3' }

# 单独的目录；程序里不留下这台电脑的路径。
$env:RUSTFLAGS = "--remap-path-prefix=$env:USERPROFILE=~ --remap-path-prefix=$((Get-Location).Path)=sluice"
cargo build --release --locked --target-dir target/publish -p sluice-daemon -p sluice-cli
if ($LASTEXITCODE) { throw '构建失败' }
$built = 'target\publish\release'
# 窗口用自己的设置构建，小四分之一。
cargo build --profile window --locked --target-dir target/publish -p sluice-window
if ($LASTEXITCODE) { throw '构建失败' }
Copy-Item target\publish\window\sluice-window.exe $built

New-Item -ItemType Directory -Force $Out | Out-Null
foreach ($name in $programs) {
    $bytes = [IO.File]::ReadAllBytes((Resolve-Path "$built\$name"))
    if ([Text.Encoding]::Latin1.GetString($bytes).Contains($env:USERPROFILE)) {
        throw "$name 里有这台电脑的用户目录"
    }
    Copy-Item "$built\$name" $Out
}
$says = New-TemporaryFile
Start-Process -Wait -NoNewWindow "$Out\sluice.exe" '--version' -RedirectStandardOutput $says
$said = "$(Get-Content $says -Raw)".Trim()
Remove-Item $says
if ($said -ne $version) { throw "sluice.exe 说自己是 '$said'，不是 $version" }

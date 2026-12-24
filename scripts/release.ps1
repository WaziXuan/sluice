# 把 Cargo.toml 里的版本发布成 GitHub Release；装好的 Sluice 会把它当作更新。
#
#   pwsh scripts\release.ps1             只构建、打包和检查
#   pwsh scripts\release.ps1 -Publish    并上传（公开，所有电脑都会收到这个更新）
#
# 更新内容写在 docs\releases\<版本>.md，分成“## 中文”和“## English”两段，
# 程序按界面语言显示其中一段。
#
# 发布的文件：
#   Sluice-<版本>-windows-x64.zip    给人下载，带安装脚本和扩展
#   四个 exe、latest.json 和它的签名  给已经装好的 Sluice 更新用
#
# 签名用的私钥不在仓库里，也不能放到 GitHub 上。没有它，装好的 Sluice 不接受新版本，
# 所以要另外备份。位置：$env:SLUICE_SIGN_KEY，没有设置时是 ~\.sluice-release\signing-key.pem。

param([switch]$Publish)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..')

$repo = 'WaziXuan/sluice'
$programs = 'sluice.exe', 'sluice-window.exe', 'sluicectl.exe', 'sluice-host.exe'
$version = [regex]::Match((Get-Content Cargo.toml -Raw), '(?m)^version = "(\d+\.\d+\.\d+)"').Groups[1].Value
if (-not $version) { throw '版本号要写成 1.2.3' }
$notes = "docs\releases\$version.md"
$text = (Get-Content $notes -Raw -Encoding utf8) -replace "`r", ''
$parts = [regex]::Match($text, '(?s)^\s*## 中文\n(.*)\n## English\n(.*)$')
if (-not $parts.Success) { throw "$notes 里要先有 '## 中文'，再有 '## English'" }
if (git status --porcelain) { throw '先提交改动' }
$key = $env:SLUICE_SIGN_KEY ? $env:SLUICE_SIGN_KEY : "$env:USERPROFILE\.sluice-release\signing-key.pem"
if (-not (Test-Path $key)) { throw "没有找到签名用的私钥：$key" }
$openssl = Join-Path (git --exec-path) '..\..\..\usr\bin\openssl.exe'
if (-not (Test-Path $openssl)) { throw '没有找到 Git 自带的 openssl.exe' }

# 单独的目录；程序里不留下这台电脑的路径。
$env:RUSTFLAGS = "--remap-path-prefix=$env:USERPROFILE=~ --remap-path-prefix=$((Get-Location).Path)=sluice"
cargo build --release --locked --target-dir target/publish -p sluice-daemon -p sluice-cli
if ($LASTEXITCODE) { throw '构建失败' }
$built = 'target\publish\release'
# 窗口用自己的设置构建，小四分之一。
cargo build --profile window --locked --target-dir target/publish -p sluice-window
if ($LASTEXITCODE) { throw '构建失败' }
Copy-Item target\publish\window\sluice-window.exe $built

$out = "target\publish\v$version"
if (Test-Path $out) { Remove-Item $out -Recurse -Force }
$folder = "$out\Sluice-$version"
New-Item -ItemType Directory -Force $folder | Out-Null
$user = [Text.Encoding]::ASCII.GetBytes($env:USERPROFILE)
foreach ($name in $programs) {
    Copy-Item "$built\$name" $folder
    Copy-Item "$built\$name" $out
    $bytes = [IO.File]::ReadAllBytes((Resolve-Path "$built\$name"))
    if ([Text.Encoding]::Latin1.GetString($bytes).Contains([Text.Encoding]::Latin1.GetString($user))) {
        throw "$name 里有这台电脑的用户目录"
    }
}
$says = New-TemporaryFile
Start-Process -Wait -NoNewWindow (Resolve-Path "$out\sluice.exe") '--version' -RedirectStandardOutput $says
$said = "$(Get-Content $says -Raw)".Trim()
Remove-Item $says
if ($said -ne $version) { throw "sluice.exe 说自己是 '$said'，不是 $version" }

Copy-Item scripts\install.ps1, scripts\uninstall.ps1, README.md, README.zh-CN.md, LICENSE, THIRD_PARTY_NOTICES.md, crates\window\fonts\GoogleSans-OFL.txt $folder
Copy-Item extension "$folder\extension" -Recurse
Remove-Item "$folder\extension\test" -Recurse -Force
Compress-Archive $folder "$out\Sluice-$version-windows-x64.zip" -CompressionLevel Optimal

$list = [ordered]@{
    version = $version
    notes   = [ordered]@{ zh = $parts.Groups[1].Value.Trim(); en = $parts.Groups[2].Value.Trim() }
    files   = @(foreach ($name in $programs) {
            [ordered]@{
                name   = $name
                size   = (Get-Item "$out\$name").Length
                sha256 = (Get-FileHash "$out\$name" -Algorithm SHA256).Hash.ToLower()
            }
        })
}
[IO.File]::WriteAllText((Join-Path (Get-Location) "$out\latest.json"), ($list | ConvertTo-Json -Depth 4))

$public = New-TemporaryFile
& $openssl pkeyutl -sign -rawin -inkey $key -in "$out\latest.json" -out "$out\latest.json.sig"
if ($LASTEXITCODE) { throw '签名失败' }
& $openssl pkey -in $key -pubout -outform DER -out $public
if ($LASTEXITCODE) { throw '读不了私钥' }
$half = [Convert]::ToHexString([IO.File]::ReadAllBytes($public)[-32..-1]).ToLower()
& $openssl pkeyutl -verify -rawin -pubin -keyform DER -inkey $public -in "$out\latest.json" -sigfile "$out\latest.json.sig" | Out-Null
$verified = $LASTEXITCODE -eq 0
Remove-Item $public
if (-not $verified) { throw '签名没有通过检查' }
if (-not (Get-Content crates\daemon\src\release.rs -Raw).Contains("`"$half`"")) { throw '这把私钥和程序里的公钥不是一对' }

$files = Get-ChildItem $out -File
$files | ForEach-Object { '{0,12:N0}  {1}  {2}' -f $_.Length, (Get-FileHash $_.FullName).Hash.ToLower(), $_.Name }
if (-not $Publish) { return '已构建并检查，没有上传' }

git fetch -q origin
if ((git rev-parse HEAD) -ne (git rev-parse '@{u}')) { throw '先 push：发布的程序要和公开的源码一致' }
# 草稿在文件传齐之后才公开，这样不会有人拿到缺文件的版本。
gh release create "v$version" @($files.FullName) -R $repo --draft --title "Sluice $version" --notes-file $notes --target (git rev-parse HEAD)
if ($LASTEXITCODE) { throw '上传失败' }
gh release edit "v$version" -R $repo --draft=false --latest
if ($LASTEXITCODE) { throw '公开失败' }

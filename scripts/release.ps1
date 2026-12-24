# 把 Cargo.toml 里的版本发布成 GitHub Release；装好的 Sluice 会把它当作更新。
#
#   pwsh scripts\release.ps1             取 GitHub 构建的程序，打包和检查
#   pwsh scripts\release.ps1 -Publish    并上传（公开，所有电脑都会收到这个更新）
#   pwsh scripts\release.ps1 -Local      改用在这台电脑上构建的程序，只能试，不能上传
#
# 四个 exe 由 .github\workflows\build.yml 从公开的源码构建。所以要先 push，等那次构建全部通过。
# 这里核对 GitHub 的证明：每个 exe 都来自这次提交，构建后没有改过。打包和更新用的签名在这台电脑上做。
#
# 更新内容写在 docs\releases\<版本>.md，分成“## 中文”和“## English”两段，
# 程序按界面语言显示其中一段。
#
# 发布的文件：
#   Sluice-<版本>-windows-x64.zip    给人下载，带安装脚本和扩展
#   四个 exe、压缩的 .gz、latest.json 和它的签名  给已经装好的 Sluice 更新用
#   extension.bundle  程序更新后，用它换掉安装文件夹里的扩展
#   （exe 本身给 0.3.1 和更早的版本，见 package-update.ps1）
#
# 签名用的私钥不在仓库里，也不能放到 GitHub 上。没有它，装好的 Sluice 不接受新版本，
# 所以要另外备份。位置：$env:SLUICE_SIGN_KEY，没有设置时是 ~\.sluice-release\signing-key.pem。

param([switch]$Publish, [switch]$Local)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..')

if ($Publish -and $Local) { throw '在这台电脑上构建的程序不能发布' }
$repo = 'WaziXuan/sluice'
$workflow = 'build.yml'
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

$out = "target\publish\v$version"
if (Test-Path $out) { Remove-Item $out -Recurse -Force }
$folder = "$out\Sluice-$version"
New-Item -ItemType Directory -Force $folder | Out-Null
if ($Local) {
    & scripts\build.ps1 -Out $out
} else {
    git fetch -q origin
    $commit = git rev-parse HEAD
    if ($commit -ne (git rev-parse origin/master)) { throw '先 push 到 master：发布的程序要和公开的源码一致' }
    $run = gh run list -R $repo --workflow $workflow --commit $commit --branch master --event push --status success --limit 1 --json databaseId --jq '.[].databaseId'
    if ($LASTEXITCODE) { throw '查不到 GitHub 上的构建' }
    if (-not $run) { throw "GitHub 上这次提交还没有通过的构建：https://github.com/$repo/actions" }
    gh run download $run -R $repo --name programs --dir $out
    if ($LASTEXITCODE) { throw '下载构建好的程序失败' }
    foreach ($name in $programs) {
        gh attestation verify "$out\$name" --repo $repo --signer-workflow "$repo/.github/workflows/$workflow" `
            --source-digest $commit --source-ref refs/heads/master --deny-self-hosted-runners | Out-Null
        if ($LASTEXITCODE) { throw "$name 没有通过 GitHub 的来源证明" }
    }
}
foreach ($name in $programs) { Copy-Item "$out\$name" $folder }

Copy-Item scripts\Install.cmd, scripts\install.ps1, scripts\uninstall.ps1, README.md, README.zh-CN.md, LICENSE, THIRD_PARTY_NOTICES.md, crates\window\fonts\GoogleSans-OFL.txt $folder
Copy-Item extension "$folder\extension" -Recurse
Remove-Item "$folder\extension\test", "$folder\extension\store" -Recurse -Force
Compress-Archive $folder "$out\Sluice-$version-windows-x64.zip" -CompressionLevel Optimal

$half = & scripts\package-update.ps1 -Folder $out -Version $version -Key $key -Extension "$folder\extension" `
    -NotesZh $parts.Groups[1].Value.Trim() -NotesEn $parts.Groups[2].Value.Trim()
if (-not (Get-Content crates\daemon\src\release.rs -Raw).Contains("`"$half`"")) { throw '这把私钥和程序里的公钥不是一对' }

$files = Get-ChildItem $out -File
$files | ForEach-Object { '{0,12:N0}  {1}  {2}' -f $_.Length, (Get-FileHash $_.FullName).Hash.ToLower(), $_.Name }
if (-not $Publish) { return '已构建并检查，没有上传' }

# 草稿在文件传齐之后才公开，这样不会有人拿到缺文件的版本。
gh release create "v$version" @($files.FullName) -R $repo --draft --title "Sluice $version" --notes-file $notes --target $commit
if ($LASTEXITCODE) { throw '上传失败' }
gh release edit "v$version" -R $repo --draft=false --latest
if ($LASTEXITCODE) { throw '公开失败' }

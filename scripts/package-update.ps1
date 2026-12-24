# 给一个文件夹里的四个程序写出更新用的文件：压缩的 .gz、latest.json 和它的签名。
# release.ps1 用它；也可以拿一把临时的私钥单独试。
#
#   pwsh scripts\package-update.ps1 -Folder <文件夹> -Version 1.2.3 -Key <私钥.pem>
#
# 给了 -Extension <扩展文件夹> 时，还写出 extension.bundle：一行 JSON（文件名和大小），
# 后面依次是各个文件的内容。
#
# 输出签名用的公钥（十六进制）。
#
# 程序本身也要一起发布：0.3.1 和更早的版本只认识它们，新版本在 .gz 不能用时也会改下它们。

param(
    [Parameter(Mandatory)][string]$Folder,
    [Parameter(Mandatory)][ValidatePattern('^\d+\.\d+\.\d+$')][string]$Version,
    [Parameter(Mandatory)][string]$Key,
    [string]$Extension = '',
    [string]$NotesZh = '',
    [string]$NotesEn = ''
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$programs = 'sluice.exe', 'sluice-window.exe', 'sluicectl.exe', 'sluice-host.exe'
$Folder = (Resolve-Path -LiteralPath $Folder).Path
if (-not (Test-Path -LiteralPath $Key)) { throw "没有找到签名用的私钥：$Key" }
$openssl = Join-Path (git --exec-path) '..\..\..\usr\bin\openssl.exe'
if (-not (Test-Path $openssl)) { throw '没有找到 Git 自带的 openssl.exe' }

function Compress-Program([string]$Path) {
    $from = [IO.File]::OpenRead($Path)
    $to = [IO.File]::Create("$Path.gz")
    $gzip = [IO.Compression.GZipStream]::new($to, [IO.Compression.CompressionLevel]::SmallestSize)
    try { $from.CopyTo($gzip) } finally { $gzip.Dispose(); $to.Dispose(); $from.Dispose() }

    # 解开的要和原来一样，否则每台电脑都会白下载一次。
    $packed = [IO.File]::OpenRead("$Path.gz")
    $gzip = [IO.Compression.GZipStream]::new($packed, [IO.Compression.CompressionMode]::Decompress)
    try { $sum = (Get-FileHash -InputStream $gzip -Algorithm SHA256).Hash } finally { $gzip.Dispose(); $packed.Dispose() }
    if ($sum -ne (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash) { throw "$Path.gz 解不出原来的程序" }
    (Get-Item -LiteralPath "$Path.gz").Length
}

function Write-Bundle([string]$From, [string]$To) {
    $From = (Resolve-Path -LiteralPath $From).Path
    $files = @(Get-ChildItem -LiteralPath $From -Recurse -File | Sort-Object FullName)
    $names = @($files | ForEach-Object {
            [ordered]@{ name = $_.FullName.Substring($From.Length + 1).Replace('\', '/'); size = $_.Length }
        })
    $out = [IO.File]::Create($To)
    try {
        $out.Write([Text.Encoding]::UTF8.GetBytes((ConvertTo-Json $names -Compress) + "`n"))
        foreach ($file in $files) { $out.Write([IO.File]::ReadAllBytes($file.FullName)) }
    } finally { $out.Dispose() }
}

$list = [ordered]@{
    version = $Version
    notes   = [ordered]@{ zh = $NotesZh; en = $NotesEn }
    files   = @(foreach ($name in $programs) {
            $path = Join-Path $Folder $name
            [ordered]@{
                name   = $name
                size   = (Get-Item -LiteralPath $path).Length
                sha256 = (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLower()
                packed = Compress-Program $path
            }
        })
}
if ($Extension) {
    $path = Join-Path $Folder 'extension.bundle'
    Write-Bundle $Extension $path
    $list.files += [ordered]@{
        name   = 'extension.bundle'
        size   = (Get-Item -LiteralPath $path).Length
        sha256 = (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLower()
    }
}
$json = Join-Path $Folder 'latest.json'
[IO.File]::WriteAllText($json, ($list | ConvertTo-Json -Depth 4))

$public = New-TemporaryFile
try {
    & $openssl pkeyutl -sign -rawin -inkey $Key -in $json -out "$json.sig"
    if ($LASTEXITCODE) { throw '签名失败' }
    & $openssl pkey -in $Key -pubout -outform DER -out $public
    if ($LASTEXITCODE) { throw '读不了私钥' }
    & $openssl pkeyutl -verify -rawin -pubin -keyform DER -inkey $public -in $json -sigfile "$json.sig" | Out-Null
    if ($LASTEXITCODE) { throw '签名没有通过检查' }
    [Convert]::ToHexString([IO.File]::ReadAllBytes($public)[-32..-1]).ToLower()
} finally {
    Remove-Item $public
}

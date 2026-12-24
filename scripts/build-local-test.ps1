#Requires -Version 7.0
[CmdletBinding()]
param(
    [string]$OutputDirectory = 'target/local-test/artifacts',
    [ValidatePattern('^[A-Za-z0-9][A-Za-z0-9._-]*\.zip$')]
    [string]$OutputName
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
Push-Location -LiteralPath $repo
try {
    $target = 'x86_64-pc-windows-msvc'
    $env:CARGO_BUILD_JOBS = '2'
    $env:CARGO_TARGET_DIR = Join-Path $repo 'target/local-test'
    $env:SLUICE_NO_AUTOSTART = '1'
    $testId = [guid]::NewGuid().ToString('N')
    $env:SLUICE_HOME = Join-Path ([IO.Path]::GetTempPath()) "sluice-local-$testId"
    $env:SLUICE_PIPE = "sluice-local-$testId"
    $env:RUSTFLAGS = "--remap-path-prefix=$env:USERPROFILE=~ --remap-path-prefix=$repo=sluice"
    cargo build --offline --locked --release --target $target -p sluice-daemon -p sluice-window -p sluice-cli
    if ($LASTEXITCODE -ne 0) { throw "Offline cargo build exited with code $LASTEXITCODE" }

    $built = Join-Path $env:CARGO_TARGET_DIR "$target/release"
    $stage = New-Item -ItemType Directory -Path (Join-Path $env:CARGO_TARGET_DIR "package-$testId")
    try {
        $versionFile = Join-Path $stage.FullName 'version.txt'
        $exe = Join-Path $built 'sluice.exe'
        $process = Start-Process -FilePath $exe -ArgumentList '--version' -Wait -PassThru -WindowStyle Hidden -RedirectStandardOutput $versionFile
        $version = (Get-Content -LiteralPath $versionFile -Raw).Trim()
        if ($process.ExitCode -ne 0 -or $version -notmatch '^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$') {
            throw 'Could not read a valid version from sluice.exe --version'
        }
        if (-not $OutputName) { $OutputName = "Sluice-$version-local-test-windows-x64.zip" }
        $outDir = New-Item -ItemType Directory -Force -Path ([IO.Path]::GetFullPath($OutputDirectory, $repo))
        $destination = Join-Path $outDir.FullName $OutputName
        if (Test-Path -LiteralPath $destination) { throw "ZIP already exists: $destination" }

        $folder = New-Item -ItemType Directory -Path (Join-Path $stage.FullName "Sluice-$version-local-test")
        foreach ($name in 'sluice.exe', 'sluice-window.exe', 'sluicectl.exe', 'sluice-host.exe') {
            $binary = Join-Path $built $name
            $bytes = [IO.File]::ReadAllBytes($binary)
            foreach ($encoding in [Text.Encoding]::Latin1, [Text.Encoding]::Unicode) {
                if ($encoding.GetString($bytes).Contains($env:USERPROFILE, [StringComparison]::OrdinalIgnoreCase)) {
                    throw "$name contains the build user's profile path"
                }
            }
            Copy-Item -LiteralPath $binary -Destination $folder.FullName
        }
        Copy-Item scripts/Install.cmd, scripts/install.ps1, scripts/uninstall.ps1, README.md, README.zh-CN.md, LICENSE, THIRD_PARTY_NOTICES.md, crates/window/fonts/GoogleSans-OFL.txt $folder.FullName
        $extensionFiles = @(git ls-files -- extension | Where-Object { $_ -notlike 'extension/test/*' -and $_ -notlike 'extension/store/*' })
        if ($LASTEXITCODE -ne 0 -or 'extension/manifest.json' -notin $extensionFiles) {
            throw 'Could not enumerate the tracked extension package'
        }
        foreach ($path in $extensionFiles) {
            $file = Join-Path $folder.FullName $path
            New-Item -ItemType Directory -Force -Path (Split-Path -Parent $file) | Out-Null
            Copy-Item -LiteralPath $path -Destination $file
        }
        $package = Join-Path $stage.FullName 'package.zip'
        Compress-Archive -LiteralPath $folder.FullName -DestinationPath $package -CompressionLevel Optimal
        $hash = (Get-FileHash -LiteralPath $package -Algorithm SHA256).Hash.ToLowerInvariant()
        [IO.File]::Move($package, $destination)
        [pscustomobject]@{ Path = $destination; Bytes = (Get-Item -LiteralPath $destination).Length; SHA256 = $hash }
    } finally {
        $stagePath = (Resolve-Path -LiteralPath $stage.FullName).Path
        $targetPath = (Resolve-Path -LiteralPath $env:CARGO_TARGET_DIR).Path
        if ((Split-Path -Parent $stagePath) -eq $targetPath -and (Split-Path -Leaf $stagePath) -eq "package-$testId") {
            Remove-Item -LiteralPath $stagePath -Recurse -Force
        }
    }
} finally {
    Pop-Location
}

$ErrorActionPreference = 'Stop'
$ok = $true
foreach ($f in @('install.ps1', 'uninstall.ps1', 'build.ps1', 'release.ps1', 'package-update.ps1', 'build-local-test.ps1')) {
    $path = Join-Path $PSScriptRoot $f
    $tokens = $null
    $errors = $null
    [System.Management.Automation.Language.Parser]::ParseFile($path, [ref]$tokens, [ref]$errors) | Out-Null
    if ($errors.Count -gt 0) {
        Write-Host "$f : $($errors.Count) parse errors"
        $errors | ForEach-Object { Write-Host "  $($_.Extent.StartLineNumber): $($_.Message)" }
        $ok = $false
    } else {
        Write-Host "$f : parse ok"
    }
}
if (-not $ok) { exit 1 }

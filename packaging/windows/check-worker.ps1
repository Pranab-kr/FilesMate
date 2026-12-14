# Check the unpacked installer payload without running the installer.
[CmdletBinding()]
param([Parameter(Mandatory)][string]$Directory)
$ErrorActionPreference = 'Stop'
$expected = "$PSScriptRoot\..\..\target\worker-sidecar\x86_64-pc-windows-msvc\release\filesmate-worker.exe"
$actual = Join-Path $Directory 'filesmate-worker.exe'
if ((Get-FileHash -LiteralPath $actual).Hash -ne (Get-FileHash -LiteralPath $expected).Hash) {
    throw "Packaged worker in $Directory differs from the x64 release build."
}
$proc = Start-Process -FilePath (Join-Path $Directory 'filesmate-desktop.exe') -ArgumentList '--check-worker' -WindowStyle Hidden -PassThru
if (!$proc.WaitForExit(30000)) { $proc.Kill(); throw 'Worker check timed out' }
if ($proc.ExitCode) { throw "Worker check failed with exit code $($proc.ExitCode)" }
Write-Output "Release worker verified in $Directory"

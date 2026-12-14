[CmdletBinding(DefaultParameterSetName = 'Register')]
param(
    [Parameter(Mandatory, ParameterSetName = 'Register')]
    [string]$InstallDir,
    [Parameter(ParameterSetName = 'Register')]
    [string]$PackagePath,
    [Parameter(Mandatory, ParameterSetName = 'Remove')]
    [switch]$Unregister,
    [Parameter(ParameterSetName = 'Remove')]
    [string]$Publisher = 'CN=FilesMate'
)
$ErrorActionPreference = 'Stop'
if ($Unregister) {
    Get-AppxPackage -Name 'FilesMate.Explorer' |
        Where-Object { $_.Publisher -eq $Publisher } |
        ForEach-Object { Remove-AppxPackage -Package $_.PackageFullName }
    return
}
if ([Environment]::OSVersion.Version.Build -lt 22000) {
    throw 'FilesMate Explorer integration requires Windows 11.'
}
$InstallDir = (Get-Item -LiteralPath $InstallDir).FullName
foreach ($file in 'filesmate-desktop.exe', 'filesmate-worker.exe', 'FilesMateExplorer.dll') {
    if (!(Test-Path -LiteralPath (Join-Path $InstallDir $file) -PathType Leaf)) {
        throw "Missing $file in $InstallDir"
    }
}
if (!$PackagePath) { $PackagePath = Join-Path $InstallDir 'FilesMate.Explorer_x64.msix' }
Add-AppxPackage -Path (Get-Item -LiteralPath $PackagePath).FullName -ExternalLocation $InstallDir

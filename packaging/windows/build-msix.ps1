# Run after the x64 Tauri release build, in a Visual Studio x64 developer shell.
[CmdletBinding()]
param(
    [string]$ReleaseDir = "$PSScriptRoot\..\..\target\release",
    [string]$Publisher = 'CN=FilesMate',
    [string]$Version,
    [string]$ExplorerDll,
    [switch]$StageOnly
)
$ErrorActionPreference = 'Stop'
$tauri = "$PSScriptRoot\..\..\apps\desktop\src-tauri"
if (!$Version) {
    $Version = (Get-Content -LiteralPath "$tauri\tauri.conf.json" -Raw | ConvertFrom-Json).version + '.0'
}
if ($Version -notmatch '^\d+\.\d+\.\d+\.\d+$' -or
    ([version]$Version).ToString() -ne $Version -or
    ($Version.Split('.') | Where-Object { [int]$_ -gt 65535 })) {
    throw 'Use four decimal MSIX version components from 0 to 65535.'
}

function Assert-X64Binary([string]$Path) {
    $reader = [IO.BinaryReader]::new([IO.File]::OpenRead((Get-Item -LiteralPath $Path).FullName))
    try {
        $reader.BaseStream.Position = 0x3c
        $reader.BaseStream.Position = $reader.ReadUInt32()
        if ($reader.ReadUInt32() -ne 0x4550 -or $reader.ReadUInt16() -ne 0x8664) {
            throw "Expected x64 PE file at $Path"
        }
    } finally { $reader.Dispose() }
}

function New-FullManifest([xml]$Manifest) {
    $package = $Manifest.Package
    $package.Identity.Name = 'FilesMate.Desktop'
    $package.Properties.DisplayName = 'FilesMate'
    $external = $package.Properties.SelectSingleNode("*[local-name()='AllowExternalContent']")
    [void]$package.Properties.RemoveChild($external)
    $package.Dependencies.TargetDeviceFamily.MinVersion = '10.0.19044.0'
    $app = $package.Applications.Application
    $app.GetAttributeNode('uap10:RuntimeBehavior').Value = 'packagedClassicApp'
    $app.SelectSingleNode("*[local-name()='VisualElements']").RemoveAttribute('AppListEntry')
}

$ReleaseDir = (Get-Item -LiteralPath $ReleaseDir).FullName
$desktop = "$ReleaseDir\filesmate-desktop.exe"
$worker = "$ReleaseDir\filesmate-worker.exe"
Assert-X64Binary $desktop
Assert-X64Binary $worker
$out = "$ReleaseDir\bundle\msix"
# Fresh layouts ensure that old builds and unrelated release files never ship.
$stage = Join-Path $out ("stage-" + [guid]::NewGuid().ToString('N'))
[void][IO.Directory]::CreateDirectory("$stage\sparse\Assets")
[void][IO.Directory]::CreateDirectory("$stage\full")
if (!$ExplorerDll) {
    $ExplorerDll = "$out\FilesMateExplorer.dll"
    & cl.exe /nologo /LD /std:c++17 /EHsc /O2 /W4 /MT "/Fo$stage\ExplorerCommand.obj" "/Fe$ExplorerDll" "$PSScriptRoot\sparse-msix\ExplorerCommand.cpp" /link /MACHINE:X64 /EXPORT:DllGetClassObject /EXPORT:DllCanUnloadNow "/IMPLIB:$stage\ExplorerCommand.lib" ole32.lib shlwapi.lib runtimeobject.lib
    if ($LASTEXITCODE) { throw 'Explorer extension build failed.' }
}
Assert-X64Binary $ExplorerDll

Add-Type -AssemblyName System.Drawing
$icon = [Drawing.Image]::FromFile((Get-Item -LiteralPath "$tauri\icons\icon.png").FullName)
try {
    foreach ($size in 44, 50, 150) {
        $name = if ($size -eq 50) { 'StoreLogo' } else { "Square$($size)x$($size)Logo" }
        $logo = [Drawing.Bitmap]::new($icon, $size, $size)
        try { $logo.Save("$stage\sparse\Assets\$name.png", [Drawing.Imaging.ImageFormat]::Png) }
        finally { $logo.Dispose() }
    }
} finally { $icon.Dispose() }

[xml]$manifest = Get-Content -LiteralPath "$PSScriptRoot\sparse-msix\AppxManifest.xml" -Raw
$manifest.Package.Identity.Publisher = $Publisher
$manifest.Package.Identity.Version = $Version
$manifest.Save("$stage\sparse\AppxManifest.xml")
New-FullManifest $manifest
$manifest.Save("$stage\full\AppxManifest.xml")
Copy-Item -LiteralPath "$stage\sparse\Assets" -Destination "$stage\full" -Recurse
Copy-Item -LiteralPath $desktop -Destination "$stage\full\filesmate-desktop.exe"
Copy-Item -LiteralPath $worker -Destination "$stage\full\filesmate-worker.exe"
Copy-Item -LiteralPath $ExplorerDll -Destination "$stage\full\FilesMateExplorer.dll"
Write-Output "MSIX layouts in $stage"
if ($StageOnly) { return }

& makeappx.exe pack /d "$stage\full" /p "$out\FilesMate_x64.msix" /o
if ($LASTEXITCODE) { throw 'Full MSIX packaging failed.' }
# Sparse binary references resolve at the external location during deployment.
& makeappx.exe pack /d "$stage\sparse" /p "$out\FilesMate.Explorer_x64.msix" /nv /o
if ($LASTEXITCODE) { throw 'Sparse MSIX packaging failed.' }
Write-Output "Unsigned packages in $out"

# FilesMate x64 MSIX

Run these commands from the repository root in an x64 Visual Studio developer
PowerShell with the Windows 11 SDK and `makeappx.exe` on PATH. Set the publisher
to the exact signing certificate subject.

```powershell
pnpm --dir apps/desktop tauri build --bundles nsis
.\packaging\windows\build-msix.ps1 -Publisher 'CN=FilesMate'
```

Tauri restores the worker for the requested profile immediately before bundling.
MSIX requires the worker next to the desktop executable in the release directory.
The [package workflow](../../.github/workflows/package.yml) unpacks both installers
and runs [check-worker.ps1](check-worker.ps1) on each payload. The script compares
the worker SHA-256 with the x64 release build and exercises text extraction.
Run these checks before signing or clearing the Cargo build directory.

`-ReleaseDir` defaults to `target\release`. The script reads the Tauri version
unless given `-Version 1.2.3.0`. It compiles the extension or accepts an existing
`-ExplorerDll`. Use `-StageOnly` to stop before MakeAppx. Each run prints its
fresh layout directory under `<ReleaseDir>\bundle\msix`.

Choose one deployment per user. Both register the same Explorer COM class.
Sign the chosen MSIX separately with a trusted certificate before deployment.

* **Full** — `FilesMate_x64.msix` contains the desktop app, adjacent
  `filesmate-worker.exe` and Explorer DLL. Package installation handles registration.
  The target machine needs the WebView2 Runtime.
* **Sparse, Windows 11** — ship `FilesMate.Explorer_x64.msix` and
  `FilesMateExplorer.dll` alongside the existing desktop and worker executables.
  MakeAppx skips semantic validation for this package because those binaries are
  external. Run the first command after copying the files and the second before
  removing them, both in the installing user's Windows PowerShell session.

```powershell
.\packaging\windows\sparse-msix\register.ps1 -InstallDir "$env:LOCALAPPDATA\FilesMate"
.\packaging\windows\sparse-msix\register.ps1 -Unregister -Publisher 'CN=FilesMate'
```

For a smoke test, select multiple files with spaces and Unicode in their paths,
then a folder. Check that each FilesMate submenu action opens the corresponding
desktop flow with the entire selection. Verify worker health and menu removal
after uninstalling. A selection beyond the Windows command-line limit fails as a
unit to avoid processing a partial selection.

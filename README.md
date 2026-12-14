# FilesMate

[![Windows and Linux CI](https://github.com/Pranab-kr/FilesMate/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/Pranab-kr/FilesMate/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/Pranab-kr/FilesMate)](https://github.com/Pranab-kr/FilesMate/releases/latest)

FilesMate is a local-first file organizer for Windows and Linux. Preview a batch rename, find a document by its contents, or group duplicate photos. You can try it on practice files before pointing it at your own folders.

**No model download is required** for rule-based organization, rename templates, keyword search, or PDF splitting.

[Download FilesMate](https://github.com/Pranab-kr/FilesMate/releases/latest) · [Try it in five minutes](#try-it-in-five-minutes) · [Build from source](#build-from-source) · [Report a problem](https://github.com/Pranab-kr/FilesMate/issues)

## Install

### Windows x64

Download the **[v0.1.0 setup executable](https://github.com/Pranab-kr/FilesMate/releases/download/v0.1.0/FilesMate_0.1.0_x64-setup.exe)** and run it. The unsigned MSIX is for testing or [deployment with your own signing certificate](packaging/windows/README.md).

### Linux x86-64 · Arch testing

Look for the `.AppImage` in the [release assets](https://github.com/Pranab-kr/FilesMate/releases/latest). If it isn't listed yet, use the [source build](#build-from-source). In the folder containing the downloaded AppImage, run:

```bash
chmod +x FilesMate*.AppImage
./FilesMate*.AppImage --check-worker
./FilesMate*.AppImage
```

Use the exact filename if you have multiple versions. The worker check exits without opening a window; exit code `0` means the bundled file parser started successfully. If Arch reports a missing `libfuse.so.2`, install `fuse2` with `sudo pacman -S fuse2` or run `./FilesMate*.AppImage --appimage-extract-and-run`.

For Linux test reports, include your desktop environment, Wayland or X11, the AppImage filename, and any terminal error. Remove private filenames and paths before posting.

## Try it in five minutes

1. Open **Smart Rename → Try a practice folder**. Choose a location and select **Create and scan**.
2. Expand **Customize the name template**. Enter `Trip_{counter}_{original}.{ext}` and press **Preview template**. This keeps the original folders and file extensions.
3. Check the proposed names, edit any you want, select a few files, and approve.
4. Open **Undo Ledger** and expand the batch. Restore one file or undo the batch. FilesMate checks for changes and occupied paths before restoring.

**Deleting history is different from undoing a move.** It leaves files where they are and permanently removes the corresponding undo records. Clearing history skips active and unresolved batches.

## What you can do

| Tool | Workflow |
| --- | --- |
| Smart Rename | Drop files or scan a folder, apply a template, or suggest names from document titles, invoice vendors, and image content. |
| Watched folders | Start in **Review only** mode. Review incoming files in **Queue**, or opt into automatic high-confidence rules. Watches cover the top level while FilesMate runs. |
| File Search | Choose **Index folder** to search file contents. Reindex after moving files or changing model packs. |
| Split PDF | Preview page ranges, edit output names, and create separate PDFs beside the original. |
| Insights | Explore indexed receipts by vendor, date, and currency. Export a CSV or a ZIP with supporting documents. |
| Clean Up | Review exact duplicates and similar photos. **Move to Duplicates** is undoable. Items sent to Trash must be restored through the system Trash or Recycle Bin. |

## Optional local AI

Open **Settings → AI on this device** to install, pause, or remove individual features. FilesMate verifies downloaded packs and runs inference locally. Image names are editable suggestions: the model can miss objects or misidentify them, so check each name before approval.

| Pack | Adds |
| --- | --- |
| RapidOCR | Text recognition for screenshots and supported scanned pages |
| BGE Small English | Search by meaning as well as exact keywords |
| SmolVLM2 | Suggested names for pictures and scanned PDFs; requires 8 GB RAM |
| Whisper Base English | Searchable speech from the first three minutes of supported recordings; requires 4 GB RAM |

Windows x64 setup includes the required engines. Picture analysis can use a supported dedicated GPU through Vulkan and falls back to the CPU. On Linux, SmolVLM2 and Whisper require separately configured executables and SHA-256 hashes. See [local engine setup](docs/plan/README.md#phase-5--content-names-transcription-and-pdf-splitting).

The search index, OCR cache, and undo journal are stored locally. Removing a model does not erase previously indexed text or cached OCR results.

## Build from source

Install Rust 1.92 or newer, Node.js 22, pnpm 12, and the [Tauri 2 prerequisites](https://v2.tauri.app/start/prerequisites/) for your platform. Linux builds need WebKitGTK 4.1. Run these commands from the repository root:

```bash
pnpm install --frozen-lockfile
pnpm --dir apps/desktop tauri dev
```

The desktop build also compiles and stages the separate file-processing worker.

```bash
# Checks
pnpm --dir apps/desktop typecheck
pnpm --dir apps/desktop lint
pnpm --dir apps/desktop test
cargo test --workspace --locked

# Package on the target operating system
pnpm --dir apps/desktop tauri build --bundles appimage  # Linux
pnpm --dir apps/desktop tauri build --bundles nsis      # Windows
```

Packages are written to `target/release/bundle/`. See the [packaging workflow](.github/workflows/package.yml) for Linux dependencies and package checks.

## Project guide

- [Desktop app](apps/desktop/) — React, TypeScript, and the Tauri host
- [Rust core](crates/filesmate-core/) — naming, rules, search, inference, and the SQLite undo journal
- [File worker](crates/filesmate-worker/) — isolated document and media processing
- [Architecture](docs/plan/ARCHITECTURE.md) · [Safety and undo](docs/plan/SAFETY_AND_UNDO.md) · [AI pipeline](docs/plan/AI_PIPELINE.md)

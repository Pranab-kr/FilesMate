# FilesMate

[![Windows and Linux CI](https://github.com/Pranab-kr/FilesMate/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/Pranab-kr/FilesMate/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/Pranab-kr/FilesMate)](https://github.com/Pranab-kr/FilesMate/releases/latest)

FilesMate is a local-first file organizer for Windows and Linux. Preview a batch rename, find a document by its contents, or group duplicate photos. You choose which suggestions to apply.

**No model download is required** for rule-based organization, rename templates, keyword search, or PDF splitting.

[Try the live demo](https://pranab-kr.github.io/FilesMate/) · [Download FilesMate](https://github.com/Pranab-kr/FilesMate/releases/latest) · [Try it in five minutes](#try-it-in-five-minutes) · [Build from source](#build-from-source) · [Report a problem](https://github.com/Pranab-kr/FilesMate/issues)

## Install

### Windows x64

Download the **[v0.2.0 setup executable](https://github.com/Pranab-kr/FilesMate/releases/download/v0.2.0/FilesMate_0.2.0_x64-setup.exe)** and run it. The unsigned MSIX is for testing or [deployment with your own signing certificate](packaging/windows/README.md).

### Linux x86-64 · Arch testing

Download the [v0.2.0 AppImage](https://github.com/Pranab-kr/FilesMate/releases/download/v0.2.0/FilesMate_0.2.0_amd64.AppImage) and [Linux checksum](https://github.com/Pranab-kr/FilesMate/releases/download/v0.2.0/SHA256SUMS-linux.txt) into the same folder. The `amd64` package is for Intel and AMD x86-64 systems. From that folder, run:

```bash
sha256sum -c SHA256SUMS-linux.txt
chmod +x FilesMate_0.2.0_amd64.AppImage
./FilesMate_0.2.0_amd64.AppImage
```

If Arch reports a missing `libfuse.so.2`, install `fuse2` with `sudo pacman -S fuse2` or run `./FilesMate_0.2.0_amd64.AppImage --appimage-extract-and-run`.

For Linux test reports, include your desktop environment, Wayland or X11, the AppImage filename, and any terminal error. Remove private filenames and paths before posting.

## Try it in five minutes

1. Open **Files**. Choose **Organize** to keep filenames, **Rename** to keep folders, or **Both** to change names and folders together.
2. Choose a folder, select files, or drop them into the window. Select a destination to narrow the list. In Rename, use **Customize names** to preview a name style.
3. Check the files you want to change and select **Apply**. In Organize, files that would need a new name are skipped.
4. Open **History** and expand a group to undo one file or the entire group. FilesMate checks for changes and occupied paths before restoring.

By default, photos go straight into `Images/Photos`. Turn on **Settings → Folder layout → Organize by year** for folders like `Images/Photos/2026`. This applies to photos, screenshots, financial documents and tickets in new previews and watched folders. Custom rules keep their own folder layouts.

**Deleting history is different from undoing a move.** It leaves files where they are and permanently removes the corresponding undo records. Clearing history skips active and unresolved batches.

## What you can do

| Tool | Workflow |
| --- | --- |
| Files | Preview folders and names. In Rename or Both, choose **Name from content** to use document titles, invoice vendors, and image content. Automatic photo and screenshot names use the date without the time. |
| Inbox | Add watched folders in **Settings**. Start in **Review only** mode or opt into automatic rules. Watches cover the top level while FilesMate runs. |
| Search | Choose **Make searchable** to search file contents. Repeat after moving files or changing model packs. |
| More tools → Split PDF | Preview page ranges, edit output names, and create separate PDFs beside the original. |
| More tools → Receipts | Explore receipts by vendor, date, and currency. Export a CSV or a ZIP with supporting documents. |
| More tools → Clean up | Review exact duplicates and similar photos. **Move to Duplicates** is undoable. Items sent to Trash must be restored through the system Trash or Recycle Bin. |

## Optional local AI

Open **Settings → Optional features** to install, pause, or remove individual features. FilesMate verifies downloads and runs AI locally. Check suggested image names before approval because the model can miss objects or misidentify them.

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

- [Landing page](apps/website/) — React, Vite, and GitHub Pages
- [Desktop app](apps/desktop/) — React, TypeScript, and the Tauri host
- [Rust core](crates/filesmate-core/) — naming, rules, search, inference, and the SQLite undo journal
- [File worker](crates/filesmate-worker/) — isolated document and media processing
- [Architecture](docs/plan/ARCHITECTURE.md) · [Safety and undo](docs/plan/SAFETY_AND_UNDO.md) · [AI pipeline](docs/plan/AI_PIPELINE.md)

# FilesMate — Engineering Plan & Product Blueprint

> **Privacy-first, 100% local AI file organizer, smart renamer, semantic searcher, and document assistant for Windows and Linux desktops.**

---

## 1. Product Vision & Problem Solved

Modern desktop folders (`Downloads`, `Desktop`, `Documents`, photo dumps, and tax folders) accumulate thousands of cryptically named files (`IMG_4821.jpg`, `scan0019.pdf`, `document (3).pdf`, `setup_v2.4.1.exe`). Existing cloud "AI organizers" require uploading sensitive personal documents—tax returns, medical receipts, bank statements, contracts—to remote servers, while traditional rule-only tools break as soon as filenames lack structure.

**FilesMate** solves this completely offline on the user's own machine:

| Pillar | What FilesMate Delivers |
| --- | --- |
| **Local-First Smart Naming** | Extracts dates, vendors, document types, subjects, and identifiers from file contents (text, PDFs, Office docs, EXIF, OCR) to generate clean, consistent filenames—complete with an inspectable `DecisionTrace` (**"Why This Name?"**) provenance breakdown for every token. |
| **Content-Based Sorting & Routing** | Combines deterministic user rules with confidence-calibrated local AI classification. High-confidence matches can auto-route; uncertain files always land in a review queue—never silently moved without transparency. |
| **Hybrid Semantic & Full-Text Search** | Instant search across filenames, extracted text, OCR output, and audio transcripts using SQLite FTS5 (BM25) fused with local vector embeddings (Reciprocal Rank Fusion). |
| **Spending & Receipt Insights** | Automatically surfaces receipt and invoice totals by vendor, category, and date range—**strictly preserving each document's original currency (never silently converted)**—with one-click CSV export and Tax Pack ZIP generation. |
| **Safe Cleanup Analyzer** | Identifies reclaimable disk space from already-used Windows/Linux installers, large/stale files, exact BLAKE3 duplicates, and perceptual-hash burst/near-duplicate photo groups. Organizing duplicates moves redundant copies safely into `Duplicates/` via the reversible Move Journal (1-click Undo), while explicit Clean Up Trash actions require user confirmation, send selected items exclusively to the **OS Trash/Recycle Bin** (`trash >= 5.4.1`, Windows recycle-only safety fix), and record an audit trail in `trash_audit_log`—never silent permanent deletion. |
| **Local Document Assistant** | Optional local multimodal AI (`llama.cpp` + `whisper.cpp`) powers citation-verified local Q&A over local files (buffering structured claims, verifying every quote and numeric/entity claim against retrieved excerpts, and failing closed to **"Not in these files."** when evidence is absent), natural-language rule authoring, PDF multi-document splitting, and summarization. |
| **100% Offline & Reversible** | Zero cloud uploads, zero telemetry, zero required accounts, and zero background update/manifest polling. Outbound network access occurs **only** when the user explicitly checks for or downloads an optional local AI model pack (SHA-256 verified). Every file move or rename is recorded in an atomic SQLite WAL journal supporting **1-click batch and per-file Undo**. |

---

## 2. Target Platforms & Scope Boundaries

### Supported Platforms (In Scope)

| Platform | Architectures | Display / Desktop Environments | Packaging Targets |
| --- | --- | --- | --- |
| **Windows 10 (21H2+) & Windows 11** | `x86_64` (`x64`) | Native Desktop (WebView2 Runtime) | NSIS `.exe` installer, signed MSIX (with Windows 11 sparse-package context menu identity) |
| **Linux** | `x86_64` (`x64`), `aarch64` (`arm64`) | **X11** & **Wayland** (GNOME, KDE Plasma, XFCE, wlroots/Hyprland/Sway via WebKitGTK 4.1) | AppImage, Flatpak, `.deb` |

### Explicitly Out of Scope

- **macOS** is **out of scope**. No macOS targets, Swift/Objective-C bridges, CoreML/Apple Vision code, FinderSync extensions, or `.dmg` packaging will be built or maintained.
- **Android (and iOS / Web SaaS)** are **out of scope**. FilesMate is strictly a local desktop application for Windows and Linux.

---

## 3. High-Level Tech Stack Summary

| Layer | Technology Choice | Rationale |
| --- | --- | --- |
| **Core Engine** | **Rust** (`crates/filesmate-core`) | Memory safety, deterministic cross-platform filesystem semantics, zero GC pauses, native SQLite/ONNX performance, and headless unit/integration testability independent of the GUI. |
| **Crash-Isolated Parser** | **Rust** (`crates/filesmate-worker`) | Separate subprocess communicating via length-prefixed JSON frames (`[u32 BE][UTF-8 JSON]`, `snake_case`, 4 MiB max) over stdio to parse untrusted PDFs, images, Office archives, and ZIPs with hard timeouts and OS memory caps so malformed files can never crash the UI. |
| **Desktop Shell & UI** | **Tauri v2** (`apps/desktop`) with **React 19 + TypeScript (strict) + Vite + Base UI (`@base-ui/react`) + Tailwind CSS v4** | Lightweight native binary footprint (compared to Electron), strict window-scoped capability IPC, bespoke calm tactile light/dark design system (not generic SaaS chrome) with subtle OS/CSS translucency (Windows Mica/Acrylic via Tauri; clean surfaces on Linux WebKitGTK), and zero WebGL2 Liquid Glass dependency in Phases 1–4. |
| **Storage, Journal & Search** | **SQLite (WAL mode)** via `rusqlite >= 0.39` (bundled SQLite `>= 3.51.3`) — separated into `journal.db` (safety-critical undo ledger) and `index.db` (FTS5 full-text + conditional `vec0` vector embeddings) | Single-file ACID durability, zero external DB daemon, immunity to the SQLite WAL-reset corruption bug (affecting `<= 3.51.2`), and full isolation between undo history and rebuildable search indexes. |
| **3-Tier Pluggable Local AI** | **Tier 1:** Deterministic rules (`rules.json`), Learned Habits, `KnownDocuments`, & lightweight ONNX (`ort`) classifier + 40-feature confidence calibrator.<br>**Tier 2:** RapidOCR ONNX (`ort`, universal cross-platform baseline including Windows NSIS/unpacked builds) + optional `Windows.Media.Ocr` accelerator (only when MSIX package identity is present) + local ONNX text embeddings.<br>**Tier 3 (Optional):** `llama-server` (`llama.cpp`) loopback sidecar (LLM/VLM with GBNF-constrained JSON schemas) + `whisper.cpp` sidecar (audio/video transcription). | Works immediately out of the box with zero mandatory multi-GB downloads; scales gracefully from low-RAM laptops (CPU-only) to GPU-equipped desktops (Vulkan / CUDA / DirectML). |
| **Filesystem Watching & OS Hooks** | `notify` crate + custom partial-download settle debounce (`settle_ms = 2000` default; Queue-Only mode always overrides auto-apply); Tauri v2 tray/notifications; Windows `IExplorerCommand` + HKCU fallback; Linux Nautilus/Dolphin/Thunar service menus | Reliable background ingestion without acting on half-downloaded browser files, integrated cleanly into native Windows and Linux workflows. |

---

## 4. Planning Documentation Index

All architectural, AI, safety, and execution blueprints live in `docs/plan/`:

1. **[`ARCHITECTURE.md`](./ARCHITECTURE.md)** — Exact Cargo/pnpm workspace layout, crate & module responsibilities, crash-isolated worker contract, typed Tauri IPC commands & events, Windows/Linux data directories, OS integrations, and Linux WebKitGTK engineering constraints.
2. **[`AI_PIPELINE.md`](./AI_PIPELINE.md)** — Detailed 3-tier local AI design: Tier-1 ONNX classification & 40-feature confidence calibration, Tier-2 OCR (RapidOCR ONNX universal baseline + optional `Windows.Media.Ocr` MSIX accelerator) & embeddings, Tier-3 `llama-server` (GBNF JSON schemas) & `whisper.cpp`, grounded RAG architecture, hardware capability tiering, and SHA-256 model pack management.
3. **[`SAFETY_AND_UNDO.md`](./SAFETY_AND_UNDO.md)** — Non-negotiable safety invariants: protected system path denylists, symlink/junction/long-path rules, collision resolution, cross-volume atomic moves, SQLite WAL journal state machine, batch & per-file undo with drift conflict handling, and untrusted-file containment.
4. **[`PHASES.md`](./PHASES.md)** — Incremental 6-phase build roadmap with exact crate/directory scope, measurable acceptance criteria, automated verification commands, and review effort gates per phase.

---

## 5. Phase Status Tracker

FilesMate is built incrementally across six verifiable implementation phases following Phase 0 planning. No phase begins until the previous phase passes its automated verification suite and code review gate.

| Phase | Title | Core Deliverable | Reviewer Effort (`gpt-6.3-astra`) | Status |
| --- | --- | --- | --- | --- |
| **Phase 0** | Architecture & Planning Blueprint | Complete specifications in `docs/plan/` (`README`, `ARCHITECTURE`, `AI_PIPELINE`, `SAFETY_AND_UNDO`, `PHASES`) | `xhigh` | **Done** |
| **Phase 1** | Workspace Scaffold, Core Domain, File Safety & SQLite WAL Move Journal | Compiling Rust workspace + minimal Tauri v2 shell, safety guardrails, atomic move & batch/per-file undo journal | `xhigh` | **Done** |
| **Phase 2** | Isolated Extraction Worker, Deterministic Classifier, Rules Engine & Smart `NameBuilder` | Crash-isolated `filesmate-worker` (length-prefixed JSON), rules & heuristic extraction, `DecisionTrace` (*"Why This Name?"*), Practice Folder demo & dry-run proposals | `xhigh` | **Reviewed and fixed** |
| **Phase 3** | SQLite `IndexStore` (FTS5 + Vectors), Tier-1 ONNX, Tier-2 OCR & Model Manager | Hybrid search index (`items` + `chunks` + FTS5 + `vec0`), calibrated ONNX classifier (`ort`), RapidOCR baseline + optional `Windows.Media.Ocr`, local embeddings & verified pack manager | `xhigh` | Backend implemented, release validation pending |
| **Phase 4** | Cross-Platform `FolderWatcher`, Tray/Notifications & Full Interactive Desktop UI | Settle-debounced watcher daemon, Windows/Linux tray & notifications, full React 19 UI (Onboarding, Queue, Rename, History/Undo, Search, Rules) | `high` | Implemented, native desktop validation pending |
| **Phase 5** | Tier-3 Multimodal AI (`llama.cpp` + `whisper.cpp`), Grounded Q&A, NL Rules & PDF Splitter | Local VLM/LLM with GBNF schemas, audio/video transcription, grounded RAG (*"Not in these files"*), NL rule compiler, PDF splitter & summarizer | `xhigh` | Implemented; real-runtime, Linux and independent validation pending |
| **Phase 6** | Spending Insights, Tax Export, Clean Up Analyzer, OS Context Menus & Release Packaging | Multi-currency spending dashboard, CSV/Tax ZIP export, installer/duplicate/burst cleanup, Windows & Linux context menus, release builds | `high` | Implemented; Windows packages built. Signing, native menu checks and Linux validation pending |

### Try Smart Rename in Phase 2

Run `pnpm --dir apps/desktop tauri dev` from the workspace root. The desktop build stages the local parser automatically. The desktop host and worker share the frame format and read-only file access code in `crates/filesmate-worker-api`.

1. Open **Smart Rename → Try a practice folder → Create and scan**. FilesMate adds eight samples to `Documents/FilesMate Practice` by default. Choose a different parent if needed. Existing files stay intact.
2. Expand **Why this name?** and select a name part to see the source text or metadata. **Customize the name template** previews names in the original folders and preserves the extensions. **Reset to scan** brings back the suggested folder structure.
3. In **Rules**, test a draft against top-level files in the selected folder. Save and reorder rules, then scan again to see their effect. The first matching rule wins.

Scanning and testing leave the selected files untouched. Saved rules and the list of files that failed parsing stay in the local app data directory. A repaired file can be scanned again. Phase 4 adds explicit approval and undo.

For images, `{time}` keeps the capture clock from EXIF or a timestamped filename, and `{camera}` uses the camera make and model. Missing tokens are skipped. A screenshot named `Screenshot 2025-11-27 183944.png` can become `2025-11-27_18-39-44_Screenshot_Project_Dashboard.png` when RapidOCR reads a short, high-confidence heading. Dates printed inside the screenshot do not override its capture date.

### Phase 2 review

Reviewed the extraction boundary, crash recovery, quarantine, rules, naming and practice-folder workflow. Two regression tests exposed problems in rule normalization and rename previews. Blank predicates now fail validation before a draft can broaden during normalization. Rename previews reject duplicate inputs and incomplete downloads. The desktop integration suite also exercises restoring the original practice files after deleting and recreating the search database.

### Phase 3 backend

The desktop host exposes the seven Phase 3 commands through the main window. The TypeScript wrappers live in [ipc.ts](../../apps/desktop/src/lib/ipc.ts).

1. Call `reindexFolder(folderPath)` on a permitted folder. Listen for `index:progress` and `index:completed` using the returned job ID. Reindexing reruns extraction to verify file hashes, skips unchanged chunks and embeddings, and removes stale paths after a complete traversal. A missing `index.db` is recreated on open. Reindex the desired folders to repopulate it.
2. Call `searchFiles(query, mode, filters, limit)`. Keyword search uses FTS5. Hybrid combines BM25 with cosine ranking using reciprocal rank fusion. Semantic and hybrid requests fall back to keyword search when there is no usable embedding index.
3. Use `listModelPacks()` for the offline catalog. Only `downloadModelPack(packId)` initiates HTTP. The pinned IDs are `rapidocr` and `bge-small-en-v1.5`. Interrupted downloads resume on retry. Explicit cancellation clears staging. Listen for `model:download_progress` and `model:status_changed`. Reindex after changing packs to update search content and embeddings. Pack removal leaves indexed text and OCR cache entries on disk.
4. The desktop enables the core's `onnx` feature. The [training script](../../scripts/train_tier1.py) builds a lightweight 22-class English baseline from synthetic data using NumPy and ONNX. The calibrator accepts 40 features. Only six distribution features have fitted coefficients in this baseline. The held-out scores in [the manifest](../../crates/filesmate-core/src/classify/tier1/tier1_manifest.json) measure synthetic category accuracy and calibration. They do not measure real-world rename acceptance. Classifier-only suggestions and OCR-based proposals require review.

The parser runs RapidOCR in a supervised process. Scanned PDF support currently uses the largest embedded JPEG or supported raw/Flate RGB or grayscale image per selected page. Complex page layouts and other encodings need a full renderer. Set `FILESMATE_WINDOWS_OCR=1` to try Windows OCR with package identity and an installed language. RapidOCR remains the fallback. The catalog is compiled into the app. Changing the pinned revisions requires rebuilding the app.

**Verification** - Run the Phase 3 commands in [PHASES.md](PHASES.md) plus `cargo test -p filesmate-core --no-default-features --test index_search` for the vector fallback. The following opt-in PowerShell checks use temporary directories and download the two pinned packs. Alternatively set `FILESMATE_TEST_MODELS` to a test root containing `data/models` for offline inference tests.

```powershell
$env:FILESMATE_TEST_DOWNLOAD = "1"
cargo test -p filesmate-core --features onnx --test ocr --test index_search -- --ignored
Remove-Item Env:FILESMATE_TEST_DOWNLOAD
cargo test -p filesmate-core --features onnx --lib live_download -- --ignored
```

Windows development builds have been exercised locally. Linux and packaged Windows OCR remain unverified. The Windows/Linux workflow offers the real model tests through its manual input.

### Phase 4 desktop walkthrough

Run `pnpm --dir apps/desktop tauri dev` from the workspace root.

1. Choose **Try practice files**, then **Create and scan**. Expand a suggestion to see its evidence. Edit the filename or preview a template, select the files you want, and approve. You can also drop files onto **Smart Rename**. Each source folder has its own journal batch.
2. Expand a batch in **Undo Ledger** to undo one file or the whole batch. Changed files and occupied source paths require a separate decision. The journal checks the preview identity, size, modification time and BLAKE3 digest before moving a file.
3. In **Settings**, choose **Review only** (the default) or **Automatic · high confidence** before adding a folder. Watching covers new and modified top-level files while FilesMate runs. The default settle delay is two seconds, configurable from one to ten seconds. Review-only folders always override automatic rules. Use **Queue** for approval or rejection. Removing a watch clears its pending suggestions and leaves the files in place.
4. Folder settings and pause states persist. Pending suggestions are held in memory. After quitting, use **Scan folder** to review existing files. The tray provides queue, pause, undo and quit controls. If a Linux tray host is unavailable, closing the window exits the app. Notification actions depend on desktop support.
5. In **File Search**, browse a directory or choose **Index folder** to include content in local searches. Cancelling an index job stops between files and keeps indexed results. Reindex after changes to paths or installed packs. **Settings** provides optional pack downloads, disk usage and worker diagnostics.

Windows automated coverage includes real filesystem events, the parser, Tauri IPC, journal operations, and UI component tests. A native Windows smoke test opened Queue, File Search and Settings, checked close-to-tray, and approved and undid eight practice files. All eight original paths and SHA-256 hashes matched after undo. Notification actions, Linux X11/Wayland, native scrolling performance and the independent review gate still need validation.

### Phase 5 — Ask FilesMate and split PDFs

**PDF splitting works without a model.** In **Ask FilesMate → Choose PDF**, select an unencrypted PDF (2–256 pages, up to 50 MiB). Check suggested boundaries, add splits or merge adjacent ranges, and edit output names. For image-only scans, installing RapidOCR enables boundary hints on the first 32 pages. Without readable text, add the boundaries manually. **Create PDFs** publishes 2–64 parts beside the original, without annotations or bookmarks. **Undo Ledger → Undo batch** removes unchanged parts only.

**Smart Rename and keyword search work without any downloads.** Settings recommends **Tier 2** on machines with at least 12,000 MiB RAM. This means RapidOCR (read text in screenshots and scans) and BGE Small (find files by meaning) are a good fit. Both packs run in FilesMate without extra executables. The tier is a hardware recommendation, not a rename quality score.

**Optional assistant features** need the matching pack in Settings and a separate runtime. Install only the runtime you need, including its companion libraries. Set the variables below to the absolute executable path and its trusted 64-hex SHA-256 digest, then quit FilesMate from the tray and reopen it. FilesMate starts the runtime on demand.

| Runtime | Executable path variable | Trusted digest variable | Settings → Local model packs |
| --- | --- | --- | --- |
| `llama-server` (llama.cpp) | `FILESMATE_LLAMA_SERVER` | `FILESMATE_LLAMA_SERVER_SHA256` | Qwen 3.5 2B for questions, summaries and rule drafts; SmolVLM for images and scanned pages (8 GB RAM) |
| `whisper-cli` | `FILESMATE_WHISPER_CLI` | `FILESMATE_WHISPER_CLI_SHA256` | Whisper Base English (4 GB RAM) |

Qwen 3.5 2B (Q4_K_M, 1.28 GB) is preferred. An installed Qwen 2.5 3B pack remains available as a fallback when the new pack is absent. Use a llama.cpp build supporting `--reasoning off`, `--offline`, `--port 0`, `LLAMA_API_KEY`, authentication on `/v1/models`, and strict JSON schemas (tested on Windows x64 CPU with `b13171`). FilesMate checks the listening process, rejects open endpoints, probes authenticated inference, and unloads idle models after five minutes. GPU selection uses the runtime's automatic offload mode with a CPU retry on startup failure. Model revisions and SHA-256 hashes are compiled into the catalog. Downloads start only on explicit request.

1. Index folders in **File Search**. With Whisper configured, indexing also decodes the first 180 seconds of supported audio tracks. Codec support depends on Symphonia; unsupported tracks fall back to metadata. Reindex after installing or removing packs.
2. **Ask FilesMate** searches all indexed files or the selected scope. Answers are verbatim excerpts with file/page or timestamp citations. An invalid claim rejects the whole answer. Select a citation to inspect the file. **Summarize selection** samples up to 12 indexed passages and labels sampled results. **Analyze image or scan** accepts a single image or scanned PDF page. Summaries and visual fields are suggestions, separate from verified Q&A.
3. In **Rules → Draft from a description**, review the generated conditions, target folder, and template. Try “Move medical invoices over $100 to Taxes/Medical.” Currency thresholds compare matching currencies only. Drafting never saves a rule or enables automatic moves.

The automated suite uses a local process fixture for authentication and synthetic evidence for Q&A. For live checks, configure the runtime variables and set `FILESMATE_TEST_MODELS` to an isolated root with `data/models`. Set `FILESMATE_TEST_AUDIO` to an absolute path to a speech fixture and `FILESMATE_TEST_PHRASE` to words in its first three minutes. Run `cargo test -p filesmate-core --features onnx --test assistant -- --ignored`. As with Phase 3, `FILESMATE_TEST_DOWNLOAD=1` explicitly opts into temporary model downloads if no test root is set.

### Phase 6 — Insights, cleanup and desktop integration

1. In **File Search**, index a folder containing invoices and receipts. Open **Insights** and choose a date range or folder. Select a currency, then a month, vendor or category to see its receipts. Select a receipt to inspect the indexed source. Undated documents are excluded when a date bound is set.
2. **Export CSV** and **Tax Pack ZIP** use the date and folder filters across all currencies, independent of the selected chart bar. Choose a new filename. CSV supports an optional UTF-8 BOM. The ZIP includes `summary.csv`, `manifest.json` and copies grouped by currency and document category. If a receipt changed, reindex it before exporting.
3. **Clean Up → Choose folder → Analyze folder** scans without changing files. The age setting uses last modification time; installer detection is limited to Downloads. Exact duplicates and similar photos are grouped independently of age. The suggested photo keeper prioritizes resolution, then sharpness. Review the choices and leave at least one unchanged file per group.
4. **Move to Duplicates** records undoable moves under the selected root. **Review trash** opens a separate confirmation. Restore trashed files from the OS Trash or Recycle Bin, not the Undo Ledger.
5. In **Settings → File manager menus**, install or remove classic Explorer, Nautilus Scripts, Dolphin or Thunar actions for the current user. Organize and Smart Rename open previews; Ask FilesMate scopes the assistant. Use a native Linux build for host menus. Windows 11 modern menus use the [signed MSIX deployment procedure](../../packaging/windows/README.md).

The header folder opens on hover or keyboard focus and returns to Overview on activation. The workspace scrolls inside a fixed frame. **Reduce motion** disables the folder, panel, chart and dialog animations. The initial setting follows the OS.

See the [release checks](PHASES.md#desktop-release-checklist) for remaining platform validation.

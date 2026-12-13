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
| **Phase 1** | Workspace Scaffold, Core Domain, File Safety & SQLite WAL Move Journal | Compiling Rust workspace + minimal Tauri v2 shell, safety guardrails, atomic move & batch/per-file undo journal | `xhigh` | **In Progress** |
| **Phase 2** | Isolated Extraction Worker, Deterministic Classifier, Rules Engine & Smart `NameBuilder` | Crash-isolated `filesmate-worker` (length-prefixed JSON), rules & heuristic extraction, `DecisionTrace` (*"Why This Name?"*), Practice Folder demo & dry-run proposals | `xhigh` | Not Started |
| **Phase 3** | SQLite `IndexStore` (FTS5 + Vectors), Tier-1 ONNX, Tier-2 OCR & Model Manager | Hybrid search index (`items` + `chunks` + FTS5 + `vec0`), calibrated ONNX classifier (`ort`), RapidOCR baseline + optional `Windows.Media.Ocr`, local embeddings & verified pack manager | `xhigh` | Not Started |
| **Phase 4** | Cross-Platform `FolderWatcher`, Tray/Notifications & Full Interactive Desktop UI | Settle-debounced watcher daemon, Windows/Linux tray & notifications, full React 19 UI (Onboarding, Queue, Rename, History/Undo, Search, Rules) | `high` | Not Started |
| **Phase 5** | Tier-3 Multimodal AI (`llama.cpp` + `whisper.cpp`), Grounded Q&A, NL Rules & PDF Splitter | Local VLM/LLM with GBNF schemas, audio/video transcription, grounded RAG (*"Not in these files"*), NL rule compiler, PDF splitter & summarizer | `xhigh` | Not Started |
| **Phase 6** | Spending Insights, Tax Export, Clean Up Analyzer, OS Context Menus & Release Packaging | Multi-currency spending dashboard, CSV/Tax ZIP export, installer/duplicate/burst cleanup, Windows & Linux context menus, release builds | `high` | Not Started |

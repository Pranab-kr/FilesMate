# FilesMate — 6-Phase Incremental Build Plan

FilesMate is built in **six clean, strictly sequential phases**. Each phase delivers a working, tested vertical slice—never a big-bang rewrite. A phase is complete only when every acceptance criterion is met, all automated verification commands pass with zero warnings, and the required code review gate is cleared.

Cross-references:
- Architecture, crate layout & IPC contract: [`ARCHITECTURE.md`](./ARCHITECTURE.md)
- AI models, OCR, GBNF schemas & RAG design: [`AI_PIPELINE.md`](./AI_PIPELINE.md)
- File guardrails & SQLite WAL undo invariants: [`SAFETY_AND_UNDO.md`](./SAFETY_AND_UNDO.md)

---

## Phase Overview & Review Gates

| Phase | Focus Area | Primary Deliverables | Reviewer Effort (`gpt-6.3-astra`) |
| --- | --- | --- | --- |
| **Phase 1** | Foundation, Safety & Undo Journal | Workspace scaffold, core domain types, file safety guardrails, SQLite WAL `journal.db` (batch & per-file undo), minimal Tauri v2 shell | **`xhigh`** *(architecture & data-loss prevention)* |
| **Phase 2** | Isolated Extraction, Rules & Smart Naming | `filesmate-worker` subprocess parser (length-prefixed JSON), deterministic classifier, custom rules engine, `NameBuilder` + `DecisionTrace` (*"Why This Name?"*), Practice Folder & dry-run proposals | **`xhigh`** *(untrusted-input isolation & naming core)* |
| **Phase 3** | Search Index, Tier-1 ONNX & Tier-2 OCR/Embeddings | SQLite `IndexStore` (`items` + `chunks` + FTS5 + `vec0` + RRF), calibrated Tier-1 ONNX (`ort`), RapidOCR ONNX baseline + optional `Windows.Media.Ocr` MSIX accelerator, verified model pack manager | **`xhigh`** *(AI pipeline & retrieval core)* |
| **Phase 4** | Watcher Daemon, Tray/Notifications & Desktop UI | Settle-debounced `FolderWatcher` (`settle_ms = 2000`, `QueueOnly` precedence), Windows/Linux tray & notifications, full React 19 UI (Onboarding, Queue, Rename, History/Undo, Search, Rules, Settings) | **`high`** *(desktop UX & daemon integration)* |
| **Phase 5** | Tier-3 Multimodal AI, Grounded Q&A & PDF Tools | `llama-server` (authenticated loopback + GBNF JSON + VLM) & `whisper.cpp` sidecars, buffered/validated grounded RAG Q&A (*"Not in these files"*), NL rule compiler, PDF splitter & summarizer | **`xhigh`** *(LLM orchestration & grounding safety)* |
| **Phase 6** | Insights, Cleanup, OS Context Menus & Packaging | Multi-currency spending dashboard, CSV & Tax Pack ZIP, Clean Up analyzer (installers/duplicates/bursts), Windows/Linux context menus, release packages | **`high`** *(feature modules & release engineering)* |

---

## Phase 1: Workspace Scaffold, Core Domain Types, File Safety Guardrails & SQLite WAL Move Journal

**Reviewer Effort Level:** `gpt-6.3-astra` — **`xhigh`** *(establishes workspace architecture, non-negotiable filesystem safety invariants, and ACID undo durability).*

### Goals
1. Bootstrap the Cargo workspace (`resolver = "3"`, `edition = "2024"`, `rust-version = "1.92"`, pinning `rusqlite = { version = "0.39", features = ["bundled", "modern_sqlite"] }` so SQLite `>= 3.51.3` is bundled—avoiding the SQLite WAL-reset corruption bug—and `trash = "5.4.1"` for the Windows recycle-only safety fix), committing both root `Cargo.lock` and root `pnpm-lock.yaml` (pnpm shared workspace lockfile), scaffolding `crates/filesmate-core`, `crates/filesmate-worker` stub, `apps/desktop` (React 19, strict TypeScript, Vite, Base UI `@base-ui/react` + Tailwind CSS v4 with bespoke tactile light/dark design tokens), and root `.gitignore`.
2. Define canonical domain models and error taxonomy in `filesmate_core::domain`: `FileCategory`, UUIDv7 IDs (`FileId`, `BatchId`, `OperationId`), `Proposal`, `DecisionTrace`, `TraceToken`, `ConfidenceBand`, `Rule`, `BatchRecord`, `OperationRecord`, `UndoOptions`, `UndoReport`, `UndoConflict`, and `AppError`/`ApiError` (including `UnsupportedFilesystem` and `ManualReviewRequired`) with deterministic `#[serde(rename_all = "camelCase")]` serialization.
3. Implement `filesmate_core::config` for Windows (`%APPDATA%\FilesMate\config\`, `%LOCALAPPDATA%\FilesMate\{data,cache,logs}\`, model packs at `%LOCALAPPDATA%\FilesMate\data\models\<pack-id>\<version>\`) and Linux XDG (`$XDG_CONFIG_HOME/filesmate/`, `$XDG_DATA_HOME/filesmate/`, `$XDG_CACHE_HOME/filesmate/`, `$XDG_STATE_HOME/filesmate/logs/`, model packs at `$XDG_DATA_HOME/filesmate/models/<pack-id>/<version>/`) resolved explicitly via `directories::BaseDirs` (do **not** use `ProjectDirs::from(...)` on Windows), plus `FILESMATE_DATA_DIR` test override.
4. Implement `filesmate_core::safety` covering root-only denylists vs protected OS/app-data subtrees, code-project root detection, handle-based anti-TOCTOU traversal/open, fail-closed symlink/junction/reparse-point rejection, filename sanitization (forbidden characters, BiDi overrides, Windows reserved device names including superscripts, post-truncation re-validation, and strict destination path-length limits `<= 240` UTF-16 on Windows / `<= 4_000` bytes on Linux), deterministic collision naming, fail-closed atomic same-device & verified `EXDEV` cross-volume moves, and OS Trash delegation (`trash = "5.4.1"`).
5. Implement `filesmate_core::journal` backed by SQLite WAL (`journal.db`, `synchronous = FULL`, `batches`, `entries`, `journal_ops`, `created_dirs`, `trash_audit_log`) with embedded SQL migrations enforcing strict 64-hex digest & identity CHECK constraints, write-ahead move & undo state machines, safe startup crash recovery for interrupted `in_progress` and `undo_in_progress` operations, unconditional full BLAKE3 drift verification, and **1-click batch undo** + **per-file undo** (both accepting `UndoOptions` and returning `UndoReport`).
6. Stand up a compiling Tauri v2 shell (`apps/desktop`) with explicit per-command manifest registration in `build.rs` (`tauri_build::try_build(Attributes::new().app_manifest(AppManifest::new().commands(&[...])))`), `capabilities/default.json` bound strictly to `"windows": ["main"]`, strict CSP, and explicit Phase 1 smoke commands:
   - `app_ping` -> `{ appVersion, coreVersion, platform, journalReady }`
   - `check_path_safety` -> `{ allowed, reason? }`
   - `list_history_batches` -> `{ batches, total }`

### Exact Crate & Directory Scope
- Root: `Cargo.toml`, `Cargo.lock`, `pnpm-workspace.yaml`, `pnpm-lock.yaml` (committed shared workspace lockfile), `.gitignore`
- `crates/filesmate-core/`: `Cargo.toml`, `migrations/journal/0001_init.sql`, `src/lib.rs`, `src/config/`, `src/domain/`, `src/safety/`, `src/journal/`
- `crates/filesmate-worker/`: `Cargo.toml`, `src/main.rs` (minimal `--version` / health stub so workspace compiles end-to-end)
- `apps/desktop/`: `package.json`, `tsconfig.json`, `vite.config.ts`, `index.html`, `src/main.tsx`, `src/App.tsx`, `src/styles/`, `src/components/ui/` (Base UI `@base-ui/react` + Tailwind v4 primitives), `src/lib/ipc.ts`, `src/lib/types.ts`, `src-tauri/Cargo.toml`, `src-tauri/build.rs`, `src-tauri/tauri.conf.json`, `src-tauri/capabilities/default.json`, `src-tauri/src/`

### Acceptance Criteria
- [ ] Workspace pins `resolver = "3"`, `edition = "2024"`, `rust-version = "1.92"`, `rusqlite >= 0.39` (verified bundled SQLite `>= 3.51.3`), and `trash >= 5.4.1`; both root `Cargo.lock` and root `pnpm-lock.yaml` are committed; builds cleanly on Windows and Linux with zero warnings (`-D warnings`).
- [ ] `safety` distinguishes root-only denylists vs protected subtrees (`C:\Windows`, `C:\Program Files`, `/bin`, `/etc`, `/usr`, `/sys`, `/proc`, SSH/GPG key directories, FilesMate's own app-data directory), blocks code projects, and refuses symlinks/junctions/unknown reparse points via handle-based anti-TOCTOU checks (`AppError::PathProtected`).
- [ ] Filename sanitizer strips illegal/BiDi characters, neutralizes Windows reserved names (`CON`–`LPT9`, `COM¹`–`COM³`, `LPT¹`–`LPT³`), re-validates reserved names after truncation, enforces `<= 240` UTF-16 Windows / `<= 4_000` byte Linux destination path caps, and enforces deterministic collision suffixes (`file (2).pdf`, `file (3).pdf`) without ever silently overwriting an existing file.
- [ ] Cross-volume `EXDEV` move test (simulated via forced cross-device mode) pins source handle, records `staging_identity`, copies, applies metadata before `sync_all()`, verifies BLAKE3, publishes atomically via handle-based no-clobber rename, re-verifies source identity/hash, and removes source only after verification passes.
- [ ] `journal.db` runs in WAL mode (`PRAGMA journal_mode = WAL`, `PRAGMA synchronous = FULL`) with SQL CHECK constraints rejecting malformed non-hex digests and NULL identities on active/committed moves; crash-recovery simulation tests prove interrupted `in_progress` and `undo_in_progress` operations reconcile conservatively without claiming or deleting unrelated user files; `undo_batch` accepts `UndoOptions` and returns `UndoReport` restoring exact original paths and file hashes.
- [ ] Single-file `undo_operation` accepts `UndoOptions`, returns `UndoReport`, reverses one item without corrupting sibling items in the same batch, unconditionally verifies full BLAKE3 + identity drift, and surfaces structured `UndoConflictItem` entries without clobbering user changes.
- [ ] `apps/desktop/src-tauri/build.rs` declares custom commands via `AppManifest::new().commands(&[...])`, `capabilities/default.json` grants them strictly to `"windows": ["main"]`, and automated Tauri tests (`tauri::test::mock_builder()`) assert all 3 IPC commands (`app_ping`, `check_path_safety`, `list_history_batches`) return expected payloads from `"main"` AND are rejected from an unauthorized window label, alongside compiling the real desktop binary cleanly.

### Automated Verification Commands
```powershell
# Rust formatting, linting, and unit/integration tests (including SQL CHECK, crash-recovery & Tauri ACL/IPC tests)
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test -p filesmate-core crash
cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml

# Frontend install from workspace root (commit root pnpm-lock.yaml on initial scaffold, then verify with --frozen-lockfile)
pnpm install --frozen-lockfile
pnpm --filter @filesmate/desktop typecheck
pnpm --filter @filesmate/desktop build

# Build compiled Tauri desktop binary
cargo build --manifest-path apps/desktop/src-tauri/Cargo.toml
```

---

## Phase 2: Isolated Content Extraction Worker, Deterministic Classifier, Custom Rules Engine, Smart `NameBuilder`, Practice Folder Demo & Dry-Run Proposals

**Reviewer Effort Level:** `gpt-6.3-astra` — **`xhigh`** *(implements untrusted-file process isolation, timeout/memory containment, and core rule/naming provenance engine).*

### Goals
1. Build `crates/filesmate-worker` as a crash-isolated executable communicating via **length-prefixed JSON frames (`[u32 big-endian][UTF-8 JSON]`, `#[serde(rename_all = "snake_case")]`, `4 MiB` max frame size)** over stdio, handling PDF text/metadata extraction, Office XML (`.docx`, `.xlsx`, `.pptx`), plain text/Markdown/CSV, image EXIF/dimensions/thumbnails, and archive manifest listing—all with strict decompression-bomb, byte-size, and page-count caps.
2. Build `filesmate_core::extract` worker supervisor & `extract/protocol.rs`: spawns and pools `filesmate-worker`, enforces the `4 MiB` frame ceiling, per-job wall-clock timeouts, and OS memory caps (Windows Job Objects / Linux `RLIMIT_AS` + `PDEATHSIG`), restarts automatically on worker crash, and quarantines poisoned files (`blake3 + mtime`) so corrupt files cannot loop-crash extraction.
3. Build `filesmate_core::classify` deterministic pipeline: **User Rules Engine** persisted canonically in `rules.json` (ordered rules, AND/OR match predicates on path/name/extension/size/content/metadata, target destination & naming actions, dry-run rule tester), **Learned Habits**, and **`KnownDocuments`** structured field extractors (dates, vendor names, invoice/receipt numbers, ISO currency + amounts, screenshot/photo/installer patterns).
4. Build `filesmate_core::naming::NameBuilder`: template rendering (`{date}_{vendor}_{doc_type}_{subject}.{ext}`), casing & delimiter styles, length budgets, collision-aware dry-run previews, and structured **`DecisionTrace`** (containing `TraceToken` records) explaining *"Why This Name?"* for every output token (source signal, matched text snippet, rule/heuristic ID).
5. Implement **Practice Folder Demo** generator (creating safe synthetic sample files **outside** FilesMate's protected app-data directory—defaulting to `<UserDocuments>/FilesMate Practice` or a user-selected non-protected parent, never under `%LOCALAPPDATA%\FilesMate\data\` or `$XDG_DATA_HOME/filesmate/`) and full **Dry-Run Proposal** workflow (`scan_folder`, `preview_rename`, `test_rule_against_folder`) producing reviewable `Proposal` lists with zero filesystem writes until approved.

### Exact Crate & Directory Scope
- `crates/filesmate-worker/`: `src/main.rs`, `src/protocol.rs`, `src/pdf.rs`, `src/office.rs`, `src/image.rs`, `src/archive.rs`, `src/text.rs`
- `crates/filesmate-core/`: `src/extract/` (including `protocol.rs`), `src/classify/` (`rules.rs`, `habits.rs`, `known_docs.rs`, `deterministic.rs`), `src/naming/`, `src/config/practice.rs`
- `apps/desktop/src-tauri/`: sidecar wiring for `filesmate-worker` + IPC commands (`scan_folder`, `preview_rename`, `create_practice_folder`, `list_rules`, `upsert_rule`, `delete_rule`, `reorder_rules`, `test_rule_against_folder`, `get_worker_health`, `restart_worker`)

### Acceptance Criteria
- [x] `filesmate-worker` parses fixture PDFs, DOCX/XLSX/PPTX, JPEG/PNG with EXIF, plain text, and ZIP archives over length-prefixed JSON stdio (`[u32 BE][UTF-8 JSON]`, `snake_case`, `4 MiB` max frame) within strict byte and memory bounds.
- [x] Chaos/fault tests pass: a deliberately malformed PDF, a zip bomb exceeding decompression cap, an oversized frame exceeding `4 MiB`, and a simulated worker hang/abort are cleanly caught by `filesmate_core::extract` (returning `WorkerTimeout` / `WorkerCrashed`), the worker respawns automatically, the host process stays healthy, and the offending file is recorded in `quarantine.json`.
- [x] Custom Rules Engine evaluates priority-ordered rules deterministically, supports dry-run testing against any folder, and persists canonically and atomically to `rules.json`.
- [x] `NameBuilder` produces valid, sanitized, collision-free proposed destinations and populates `DecisionTrace` (`TraceToken` entries) for 100% of proposed filenames (every token links back to an explicit source: EXIF, PDF content, filename heuristic, Learned Habit, or Rule ID).
- [x] Practice Folder Demo generates realistic synthetic files **outside** FilesMate's protected app-data directory (default `<UserDocuments>/FilesMate Practice`; rejects protected parents), `scan_folder` generates accurate dry-run `Proposal`s, executing a batch moves them cleanly via Phase 1's `journal`, and `undo_batch` returns `UndoReport` restoring the Practice Folder byte-for-byte.

### Automated Verification Commands
```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p filesmate-worker
cargo test -p filesmate-core
cargo test --workspace --test "*worker*" -- --nocapture
pnpm --dir apps/desktop typecheck
pnpm --dir apps/desktop build
```

---

## Phase 3: SQLite `IndexStore` (FTS5 + Vector Search), Tier-1 ONNX Classifier & Confidence Calibration, Tier-2 OCR & Local Embedding Pack Manager

**Reviewer Effort Level:** `gpt-6.3-astra` — **`xhigh`** *(introduces local ONNX runtime, OCR providers, hybrid FTS5+vector retrieval, confidence calibration, and verified model pack downloads).*

### Goals
1. Implement `filesmate_core::index::IndexStore` on a dedicated `index.db` (SQLite WAL, `synchronous = NORMAL`): `items` + `chunks` tables, transactional FTS5 sync (`unicode61 remove_diacritics 2`) with BM25 snippets, conditional `sqlite-vec` (`vec0`) dense vector virtual table, and **Reciprocal Rank Fusion (RRF)** hybrid search (`Keyword`, `Semantic`, `Hybrid`), plus incremental content-hash reindexing.
2. Integrate **Tier-1 ONNX Runtime (`ort`)** lightweight document/category classifier paired with the **40-feature confidence calibrator** feeding routing thresholds (`AutoApply`, `NeedsReview`, `Skip`), gracefully falling back to Phase 2 deterministic classification when no model pack is installed.
3. Implement **Tier-2 OCR** in `filesmate_core::ai::tier2`:
   - **Universal Cross-Platform Baseline:** **RapidOCR ONNX** (`det` + `cls` + `rec` models via `ort`) across Linux **and** Windows NSIS/unpacked dev builds.
   - **Optional MSIX-Identity Accelerator:** `Windows.Media.Ocr` via `windows` crate on Windows enabled **only when MSIX package identity is present** (seamlessly falling back to RapidOCR ONNX otherwise).
   - Cache OCR text keyed by `(blake3, page_index)` in `cache/ocr-cache/` so unchanged scans are never re-OCR'd.
4. Implement **Tier-2 Local Embedding Provider** (`filesmate_core::ai::tier2`, ONNX sentence-embedding model) + **Model Pack Manager** (`filesmate_core::ai::packs` — never named `src/models/`):
   - Versioned pack storage under `<data>/models/<pack-id>/<version>/` backed by pinned manifests containing exact URLs, byte sizes, license metadata, and **mandatory SHA-256 digests**.
   - Explicit opt-in resumable HTTP download with progress events, temporary file staging, strict SHA-256 verification before atomic activation, disk usage reporting, and clean deletion.
   - Strict offline-by-default guarantee: zero background manifest polls or network calls; outbound requests happen **only** when the user explicitly refreshes the manifest or triggers `download_model_pack`.

### Exact Crate & Directory Scope
- `crates/filesmate-core/`: `migrations/index/0001_init.sql`, `src/index/`, `src/classify/onnx_classifier.rs`, `src/classify/calibration.rs`, `src/ai/tier2/` (`rapid_ocr.rs`, `windows_ocr.rs`, `embedder.rs`), `src/ai/packs/`, `src/ai/hardware.rs`
- `apps/desktop/src-tauri/`: IPC commands (`search_files`, `reindex_folder`, `get_hardware_profile`, `list_model_packs`, `download_model_pack`, `cancel_model_download`, `delete_model_pack`) + `index:progress` & `model:*` events

### Acceptance Criteria
- [x] `index.db` is completely decoupled from `journal.db`: deleting `index.db` triggers a clean rebuild with zero impact on move history or undo; `items` + `chunks` stay transactionally synchronized with FTS5 and conditional `vec0`.
- [x] FTS5 search returns accurate ranked snippets in < 50 ms on a 5,000-document synthetic corpus; RRF hybrid search outperforms pure keyword search on semantic paraphrase fixture queries when the embedding pack is installed, and degrades cleanly to FTS5 (`semanticAvailable: false`) when not installed.
- [ ] Tier-1 ONNX classifier + 40-feature confidence calibrator run in-process via `ort` and route low-confidence items strictly to `NeedsReview` (never `AutoApply`).
  - Inference and review routing pass on Windows. The synthetic baseline fits six of the 40 inputs. Broader calibration and release validation remain open.
- [ ] OCR integration tests verify text extraction from scanned receipt PNG/PDF fixtures using the universal RapidOCR ONNX baseline on both Linux and Windows (NSIS/unpacked dev builds), conditionally exercising `Windows.Media.Ocr` only when MSIX package identity is present, with verified cache hits on repeat runs.
  - PNG and scanned PDF fixtures passed locally on unpacked Windows. Linux and packaged Windows still need verification.
- [x] Model Pack Manager installs verified artifacts into `models/<pack-id>/<version>/`, rejects tampered downloads (SHA-256 mismatch deletes temp artifact and emits `Error`), supports cancellation/cleanup, and makes zero outbound network requests unless the user explicitly refreshes the manifest or invokes `download_model_pack`.

### Automated Verification Commands
```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p filesmate-core --features "onnx"
cargo test --workspace
pnpm --dir apps/desktop typecheck
pnpm --dir apps/desktop build
```

---

## Phase 4: Cross-Platform `FolderWatcher` Daemon, System Tray, Notifications & Full Interactive Desktop UI

**Reviewer Effort Level:** `gpt-6.3-astra` — **`high`** *(integrates proven core/AI APIs into background watching, OS tray/notifications, and the complete desktop frontend).*

### Goals
1. Implement `filesmate_core::watcher::FolderWatcher` built on `notify`:
   - Native backend (`ReadDirectoryChangesW` on Windows; `inotify` on Linux).
   - Ignores temporary/partial-download files (`.crdownload`, `.part`, `.tmp`, `.download`, `.opdownload`, `~$*`, hidden lock files).
   - Settle debounce state machine: waits until file size and mtime remain stable for unified default `settle_ms = 2000` (2,000 ms, configurable) and a non-exclusive read probe succeeds before emitting `watcher:file_settled`.
   - Routes settled files into either **Review Queue (`QueueOnly`)** or **Auto-Apply (High Confidence Only)** with pause/resume controls and backpressure queue limits—enforcing the invariant that **folder-level `QueueOnly` mode always takes precedence over auto-apply rules**.
2. Implement Tauri v2 **System Tray** (Windows & Linux StatusNotifier/AppIndicator with graceful trayless GNOME fallback) and native **Notifications** (Windows Toast / Linux Freedesktop D-Bus) with quick actions (*Open Queue*, *Undo Last Batch*, *Pause Watcher*).
3. Build the full **React 19 Interactive Desktop UI** on **Base UI (`@base-ui/react`) + Tailwind CSS v4** with our bespoke **archival-craft light/dark themes** and **subtle lightweight CSS/OS translucency** (native Windows Mica/Acrylic via Tauri with clean opaque/tinted tactile surfaces on Linux WebKitGTK; **zero Radix UI**, **zero WebGL2 / Liquid Glass dependency in Phases 1–4**, virtualized lists, SVG/CSS transitions respecting `prefers-reduced-motion`):
   - **Onboarding Flow**: Offline privacy pledge, interactive Practice Folder walkthrough, initial watched folder picker, optional model pack opt-in.
   - **Folder Queue & Review Cards**: Before/after path diff, confidence indicator, expandable `DecisionTrace` (**"Why This Name?"** token breakdown), conflict resolver modal, bulk approve/reject.
   - **Smart Rename Workbench**: Drag-and-drop or select files, live template token chips, instant collision-aware preview, batch execute.
   - **History & 1-Click Undo**: Chronological batch timeline, expand per-file operations, 1-click Batch Undo and Per-File Undo with clear drift-conflict dialogs.
   - **File Browser & Hybrid Search**: Virtualized directory browser, instant Keyword/Semantic/Hybrid search bar, category/date/extension filters, metadata & extracted-text inspector.
   - **Rules & Settings**: Visual rule builder + live dry-run folder tester, Watched Folders manager, Model Pack Manager (download progress & disk footprint), Worker Health & diagnostics panel.

### Exact Crate & Directory Scope
- `crates/filesmate-core/`: `src/watcher/`
- `apps/desktop/src-tauri/`: `src/tray.rs`, `src/events.rs`, `src/commands/` (complete Phase 1–4 command surface)
- `apps/desktop/src/`: `styles/`, `components/ui/` (Base UI `@base-ui/react` + Tailwind v4), `components/shared/`, `lib/ipc.ts`, `lib/types.ts`, `lib/motion.ts`, `features/{onboarding,queue,rename,history,search,browser,rules,models,settings}/`

### Acceptance Criteria
- [x] `FolderWatcher` integration tests prove partial browser downloads (`.crdownload` written in chunks then renamed to `.pdf`) are ignored while incomplete and processed exactly once after settling (`settle_ms = 2000` default), and verify that a folder in `QueueOnly` mode **never** auto-applies even when a matched rule enables auto-apply.
- [x] Pausing/resuming watcher works globally and per folder; removing a watched folder cleanly tears down OS watch handles without leaking descriptors.
- [ ] Tray menu reflects live queue count and watcher paused state on Windows and Linux (and gracefully skips tray without crashing when StatusNotifier is absent on Linux).
- [ ] All core UI flows work end-to-end against the Rust backend with zero TypeScript errors, bespoke Base UI (`@base-ui/react`) archival-craft light/dark themes, subtle Windows Mica/Acrylic translucency with clean Linux WebKitGTK surfaces, **zero Radix UI and zero WebGL2/Liquid Glass dependencies**, accessible Base UI keyboard navigation, and smooth scrolling on a 5,000-row virtualized table.
- [x] Frontend component tests (Vitest + Testing Library) cover Review Cards (`DecisionTrace` *"Why This Name?"* breakdown), Smart Rename preview, History Undo conflict dialog, and Rules Builder validation.

### Automated Verification Commands
```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
pnpm --dir apps/desktop typecheck
pnpm --dir apps/desktop lint
pnpm --dir apps/desktop test -- --run
pnpm --dir apps/desktop build
```

---

## Phase 5: Tier-3 Local Multimodal AI (`llama.cpp` + `whisper.cpp`), Grounded Q&A (RAG), Natural-Language Rules, PDF Splitter & Summarizer

**Reviewer Effort Level:** `gpt-6.3-astra` — **`xhigh`** *(orchestrates local LLM/VLM/STT sidecars, GBNF structured JSON enforcement, hardware memory limits, and anti-hallucination RAG guarantees).*

### Goals
1. Implement Tier-3 local AI sidecar orchestration in `filesmate_core::ai::tier3`:
   - **`llama-server` (`llama.cpp`) sidecar manager**: loopback-only local inference server (`127.0.0.1` ephemeral port + per-launch bearer token) verified at startup with an **authenticated inference readiness check** (never relying on an unauthenticated `/health` endpoint), supporting text LLM and Vision-Language Models (VLM) for hard scanned/handwritten documents, strict **GBNF grammar enforcement** for JSON outputs, automatic GPU offload detection (Vulkan / CUDA / DirectML -> CPU fallback), and idle auto-unload (e.g., 5 min inactivity) to reclaim RAM/VRAM.
   - **`whisper.cpp` sidecar manager**: local audio & video transcription (`.mp3`, `.wav`, `.m4a`, `.ogg`, `.flac`, `.mp4`, `.mkv`, `.webm`) producing timestamped segments indexed into `IndexStore` for search and Q&A.
   - Offline-by-default pack management: Tier-3 manifest refreshes and model pack downloads are strictly **user-triggered** (zero background manifest polling).
2. Implement **Local Grounded Q&A (RAG)** (`ask_files_qa`):
   - Retrieves top-K chunks via Phase 3 hybrid search constrained to user-selected files/folders (or full index).
   - **Buffer & citation-verify before emitting:** buffers the structured candidate claims, checks that every claim carries a verbatim excerpt (`>= 8` chars) in the authorized `scopePaths` chunk AND that all numbers/dates/amounts/entities in each claim statement are grounded in its quoted excerpt, then composes the displayed answer strictly from verified claims paired with their verbatim quotes (never emitting unconstrained freeform prose). If no verified claims remain, deterministically returns `"Not in these files."` (`grounded: false`).
   - Emits the validated answer with clickable file citations via `qa:completed` (with optional post-validation streaming via `qa:token`).
3. Implement **Natural-Language Rules & Command Compiler** (`parse_nl_rule`): translates plain-language instructions (e.g., *"Move medical invoices over $100 into Taxes/Medical named by date and clinic"*) via GBNF-constrained JSON directly into a validated `RuleDraft` that the user previews and tests before saving.
4. Implement **PDF Multi-Document Splitter** (`split_pdf_preview`, `split_pdf_execute`): detects document boundaries inside combined multi-page scan PDFs (via `filesmate-worker` + Tier-1/3 boundary scoring), lets the user adjust page ranges, writes split PDFs non-destructively (keeping original intact or optionally moving original to a journaled archive), and records outputs in `journal.db`.
5. Implement **Document & Folder Summarizer** (`summarize_files`) with structured key points, dates, action items, and entities.

### Exact Crate & Directory Scope
- `crates/filesmate-core/`: `src/ai/tier3/` (`llama_server.rs`, `gbnf/`, `whisper.rs`), `src/insights/qa.rs`, `src/insights/nl_rules.rs`, `src/insights/pdf_split.rs`, `src/insights/summarize.rs`
- `crates/filesmate-worker/`: `src/pdf.rs` (page-range extraction & safe PDF splitting)
- `apps/desktop/src-tauri/`: `ask_files_qa`, `summarize_files`, `parse_nl_rule`, `split_pdf_preview`, `split_pdf_execute` commands + `qa:*` events
- `apps/desktop/src/features/`: `qa/`, `pdf-split/`, NL rule composer in `rules/`

### Acceptance Criteria
- [ ] `llama-server` sidecar binds strictly to `127.0.0.1` with a random per-launch bearer token, validates startup readiness via an **authenticated inference readiness check** (not an unauthenticated `/health` endpoint), cleanly terminates on app exit (Job Object / `PDEATHSIG`), and automatically unloads after idle timeout to release memory.
  - A real loopback fixture verifies process ownership, rejection of an open endpoint, loading retries, authenticated inference and explicit unload. Live runtime and idle timing checks remain open.
- [ ] GBNF grammar tests verify structured JSON responses for classification, receipt extraction, and NL rule compilation never fail JSON deserialization even on quantized 3B–7B local models.
- [ ] Grounded Q&A evaluation suite passes: responses are buffered and validated against retrieved evidence before emission; in-corpus questions return accurate answers with valid file/page citations; out-of-corpus/unanswerable or ungrounded drafts deterministically emit `"Not in these files"` (`grounded: false`) with zero leaked unverified tokens.
  - Scope, quotes, fabricated amounts/entities, mixed claims and empty-index completion are covered offline. The quantized model evaluation is opt-in.
- [ ] `whisper.cpp` transcribes sample audio fixtures locally, indexes timestamped text into `index.db`, and makes spoken content searchable via `search_files`.
  - PCM conversion, segment validation and timestamped retrieval pass separately. Live speech recognition requires the configured local runtime and a spoken fixture.
- [ ] PDF Multi-Document Splitter accurately splits a multi-document test scan PDF into separate valid PDFs without altering the original file unless explicitly approved, and supports 1-click journal undo of the split output.
  - A three-page text PDF passed worker splitting, page-content verification, stale-preview and collision rejection, batch undo and byte-for-byte original preservation. Image-only boundary accuracy still needs validation.
- [ ] When Tier-3 packs are not installed (or hardware lacks RAM), Tier-3 UI views present a clear opt-in install/hardware explanation while Phases 1–4 remain 100% functional, and manifest refresh / pack downloads remain strictly user-triggered (offline by default).

### Automated Verification Commands
```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p filesmate-core --features "onnx"
cargo test -p filesmate-worker
pnpm --dir apps/desktop typecheck
pnpm --dir apps/desktop test -- --run
pnpm --dir apps/desktop build
```

---

## Phase 6: Spending Insights Dashboard, CSV & Tax Pack Export, Clean Up Analyzer, OS Context Menus & Windows/Linux Release Packaging

**Reviewer Effort Level:** `gpt-6.3-astra` — **`high`** *(domain reporting, safe cleanup UX, native OS context menu hooks, and final cross-platform release packaging).*

### Goals
1. Implement **Spending Insights Engine & Dashboard**:
   - Aggregates extracted receipts & invoices by vendor, category, and month/year.
   - **Strict Multi-Currency Rule:** Totals are grouped and displayed **per original ISO-4217 currency (`USD`, `EUR`, `GBP`, `INR`, `JPY`, etc.) and are NEVER auto-converted or silently summed across currencies.**
   - Interactive WebKitGTK-safe SVG charts (monthly spend per currency, top vendors, category breakdown) with click-through to source receipt files.
2. Implement **CSV Receipt Export & Tax Pack ZIP**:
   - `export_receipts_csv`: RFC-4180 compliant export (`date, vendor, category, amount, currency, tax_amount, invoice_number, source_path`) with optional UTF-8 BOM for Windows Excel compatibility.
   - `export_tax_pack_zip`: builds a clean ZIP archive containing categorized copies of matching receipts, `summary.csv`, and `manifest.json` (never modifying original files).
3. Implement **Clean Up Analyzer & UI**:
   - **Used Installers**: detects Windows (`.exe`, `.msi`, `.msix`) and Linux (`.deb`, `.rpm`, `.AppImage`) installers in `Downloads` older than configurable threshold or matching already-installed/older versions.
   - **Stale & Large Files**: surfaces large unused files by configurable size and age thresholds.
   - **Exact Duplicates & Perceptual Photo Bursts**: groups exact duplicates by BLAKE3 digest and near-duplicate/burst photos using worker-computed perceptual hashes (`pHash`/`dHash` Hamming distance), recommending a "Keep Best" (highest resolution/sharpness) while letting the user override every pick.
   - **Organizing Duplicates vs. Explicit Clean Up Trash Action**:
     - **Organizing duplicates** (default organizer workflow) safely moves redundant copies into `<watched_root>/Duplicates/` through `journal.db` as ordinary 1-click-undoable moves.
     - **Clean Up Trash action** (explicit Cleanup Analyzer action) requires an explicit user confirmation modal and sends selected items solely to the **OS Trash / Recycle Bin** via `safety::trash_file` (`trash >= 5.4.1`, logged in `trash_audit_log` inside `journal.db` for auditability—distinct from reversible `journal_ops`)—never permanent `unlink` and never triggered automatically.
4. Implement **OS File-Manager Context Menus**:
   - **Windows**: Windows 11 `IExplorerCommand` sparse MSIX package + Windows 10/classic HKCU registry fallback (`Organize with FilesMate`, `Smart Rename`, `Ask FilesMate`).
   - **Linux**: User-space installers/uninstallers in Settings for **Nautilus** (`nautilus-python` / scripts), **Dolphin** (KIO Service Menu `.desktop`), and **Thunar** (`uca.xml`), all routing via single-instance CLI forwarding.
5. Finalize **Windows & Linux Release Packaging** (and any optional, strictly feature-flagged hero-only glass polish gated behind GPU/reduced-motion/platform checks—disabled on Linux WebKitGTK and never required by core UX):
   - Windows: NSIS `.exe` installer + MSIX package bundling `filesmate-worker` sidecar.
   - Linux: AppImage (`x64`/`arm64`), Flatpak manifest (`app.filesmate.Desktop`), and `.deb` package.
   - End-to-end verification checklist across Windows 10/11 and Linux (X11 & Wayland).

### Exact Crate & Directory Scope
- `crates/filesmate-core/`: `src/insights/spending.rs`, `src/insights/tax_export.rs`, `src/insights/cleanup.rs`
- `crates/filesmate-worker/`: `src/image.rs` (`pHash`/`dHash` + sharpness score)
- `apps/desktop/src-tauri/`: `src/os_integration/{windows.rs,linux.rs}`, `src/commands/{insights,cleanup,os_integration}.rs`
- `apps/desktop/src/features/`: `insights/`, `cleanup/`, OS integration controls in `settings/`
- `packaging/`: `windows/` (sparse MSIX, `IExplorerCommand`, NSIS config), `linux/` (Flatpak manifest, AppImage desktop/metainfo, Nautilus/Dolphin/Thunar templates)

### Acceptance Criteria
- [x] Spending Insights tests confirm mixed-currency receipt sets (e.g., `USD`, `EUR`, `INR`) produce strictly separated currency buckets and never merge or convert amounts.
- [ ] Exported CSV parses cleanly under strict RFC-4180 parsers (and opens with intact UTF-8 symbols in Excel when BOM is enabled); Tax Pack ZIP contains verified copies of all referenced receipts plus `summary.csv` and `manifest.json`.
- [x] Clean Up Analyzer accurately identifies fixture Windows/Linux installers, stale large files, exact BLAKE3 duplicates, and burst photo pairs (perceptual Hamming threshold); organizing duplicates safely moves redundant copies to `Duplicates/` via the reversible Move Journal, while explicit `trash_cleanup_items` (after user confirmation) moves selected items solely to OS Trash (`trash >= 5.4.1`, audited in `trash_audit_log`) while respecting protected path denylists.
- [ ] OS context menu installers/uninstallers work without elevation on Windows (HKCU + sparse MSIX registration) and Linux (Nautilus/Dolphin/Thunar), cleanly forwarding selected paths into the running desktop app.
- [ ] Release bundle builds succeed cleanly for Windows (NSIS + MSIX) and Linux (`x86_64` and `arm64`/`aarch64` AppImage + `.deb`, plus validated Flatpak build via `flatpak-builder`) with `filesmate-worker` sidecar resolved and verified at runtime.

### Automated Verification Commands
```powershell
# Full Rust & Frontend test and lint suites
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
pnpm --dir apps/desktop typecheck
pnpm --dir apps/desktop lint
pnpm --dir apps/desktop test -- --run
pnpm --dir apps/desktop build

# Build production bundles (run on respective target OS / runners)
# Opt-in: sends a single disposable fixture to the real OS Trash and verifies its audit.
cargo test -p filesmate-core --test insights explicit_trash_audits_only_the_confirmed_fixture -- --ignored

# Windows x64 — Visual Studio x64 developer PowerShell with Windows 11 SDK:
pnpm --dir apps/desktop tauri build --bundles nsis
.\packaging\windows\build-msix.ps1

# Linux x64 — DEB + AppImage:
# pnpm --dir apps/desktop tauri build --bundles deb,appimage

# Linux arm64 (aarch64) — same command on a native arm64 runner.

# Linux Flatpak — manifest build & verification (on Linux with flatpak-builder):
# flatpak-builder --force-clean --repo=repo build-dir packaging/linux/app.filesmate.Desktop.yml
```

### Desktop release checklist

The manual [package workflow](../../.github/workflows/package.yml) builds on Windows x64 and native Linux x64/arm64 runners. `--check-worker` extracts temporary text via the adjacent worker and exits without starting the UI or opening the user's journal. The sparse MSIX references external binaries; packaging with `/nv` does not validate its installed registration.

- [x] Built NSIS and unsigned full and sparse MSIX packages on Windows. Checked the CSV parser, ZIP contents, changed-source rejection and Recycle Bin fixture.
- [x] Unpacked NSIS and full MSIX, matched both worker hashes to the x64 release build and ran `--check-worker` in each. Repeated NSIS packaging after staging the debug worker and verified the release hash again.
- [x] Launched the unpacked NSIS app with two files including spaces and Unicode. Smart Rename previewed both. The same window accepted Ask FilesMate and Organize requests, previewed both files from the folder and left their contents unchanged.
- [x] Edge with simulated desktop IPC: check all tabs, long results, confirmation dialog, theme switch, keyboard navigation and reduced motion at 960×640, 1240×820 and 1536×900.
- [ ] Windows 10 and 11: install NSIS as a standard user. Check worker, classic menus, tray and uninstall. Open a BOM CSV in Excel and verify non-ASCII values and quoted paths.
- [ ] Windows 11: sign and install each [MSIX variant](../../packaging/windows/README.md) separately. Test the Explorer submenu and removal.
- [ ] Linux x64 and arm64: build DEB, AppImage and Flatpak and verify each bundled worker. Test startup, scrolling, dialogs, tray fallback, notifications, cleanup and OS Trash restoration under X11 and Wayland.
- [ ] In native installations, test all three actions on files with spaces and Unicode, multi-selection and folders, both cold and already running. Verify one window, no unapproved moves, and clean menu removal in Explorer, Nautilus, Dolphin and Thunar.

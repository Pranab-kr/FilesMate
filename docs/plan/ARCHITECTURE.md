# FilesMate — System Architecture

This document defines the repository structure, crate boundaries, worker isolation architecture, typed IPC contract, local filesystem layout, Windows/Linux OS integrations, and WebKitGTK rendering constraints for **FilesMate** (Windows 10/11 x64 and Linux x64/arm64 only).

Cross-references:
- AI tiers, model packs, OCR, and GBNF schemas: [`AI_PIPELINE.md`](./AI_PIPELINE.md)
- Safety invariants, atomic move rules, and undo semantics: [`SAFETY_AND_UNDO.md`](./SAFETY_AND_UNDO.md)
- Incremental delivery roadmap: [`PHASES.md`](./PHASES.md)

---

## 1. Repository & Workspace Layout

FilesMate uses a unified **Cargo workspace** at the repository root paired with a **pnpm** frontend workspace inside `apps/desktop`. All business logic lives in `crates/filesmate-core` (zero Tauri dependency) so it can be tested headlessly and reused by CLI/worker/integration harnesses.

```text
FilesMate/
├── Cargo.toml                          # Cargo workspace root (resolver = "3", edition = "2024", rust-version = "1.92")
├── Cargo.lock                          # Committed Cargo lockfile for reproducible builds
├── pnpm-workspace.yaml                 # pnpm workspace pointing to apps/desktop
├── pnpm-lock.yaml                      # Committed shared pnpm workspace lockfile (pnpm default)
├── .gitignore                          # Ignores reference DMG, build outputs, local DBs & downloaded packs
├── docs/
│   └── plan/
│       ├── README.md                   # Vision, scope, tech stack, phase tracker
│       ├── ARCHITECTURE.md             # This document
│       ├── AI_PIPELINE.md              # 3-tier local AI & model lifecycle spec
│       ├── SAFETY_AND_UNDO.md          # File guardrails & SQLite WAL undo spec
│       └── PHASES.md                   # 6-phase incremental build plan
├── crates/
│   ├── filesmate-core/                 # Pure Rust domain, safety, journal, AI & index engine
│   │   ├── Cargo.toml
│   │   ├── migrations/
│   │   │   ├── journal/                # Embedded SQLite migrations for journal.db
│   │   │   └── index/                  # Embedded SQLite migrations for index.db
│   │   └── src/
│   │       ├── lib.rs
│   │       ├── config/                 # BaseDirs AppPaths, AppSettings, practice folder generator
│   │       ├── domain/                 # FileCategory, UUIDv7 IDs, Proposal, DecisionTrace, TraceToken, ConfidenceBand, Rule, Batch/Op records, UndoReport/UndoConflict, AppError/ApiError
│   │       ├── safety/                 # Protected roots vs subtrees, code-project detection, handle-based anti-TOCTOU, sanitization, collision naming, atomic/EXDEV verified moves, OS Trash
│   │       ├── journal/                # journal.db SQLite WAL (synchronous = FULL), batches + journal_ops, write-ahead state machine, crash recovery, batch & single-op undo
│   │       ├── extract/                # Worker supervisor & length-prefixed JSON protocol (protocol.rs, snake_case, 4 MiB max), timeouts & quarantine
│   │       ├── classify/               # User Rules (rules.json), Learned Habits, KnownDocuments, Tier-1 ONNX classifier & 40-feature confidence calibrator
│   │       ├── naming/                 # NameBuilder templates, sanitization & DecisionTrace ("Why This Name?")
│   │       ├── index/                  # index.db SQLite WAL (synchronous = NORMAL), items + chunks, transactional FTS5 sync, conditional vec0 & RRF
│   │       ├── watcher/                # notify daemon (default settle_ms = 2000), partial-download filter, QueueOnly precedence over auto-apply
│   │       ├── ai/                     # tier2/ (OCR & embeddings), tier3/ (llama-server & whisper.cpp), packs/ (SHA-256 verified pack manager — never src/models/)
│   │       └── insights/               # Multi-currency spending, CSV/Tax ZIP, cleanup analyzer, RAG Q&A, NL rules, PDF split, summarizer
│   └── filesmate-worker/               # Crash-isolated length-prefixed JSON-stdio document & media parser binary
│       ├── Cargo.toml
│       └── src/
│           ├── main.rs                 # Length-prefixed JSON-stdio loop ([u32 BE][UTF-8 JSON], 4 MiB max), memory limit bootstrap
│           ├── protocol.rs             # Versioned snake_case WorkerRequest / WorkerResponse envelopes
│           ├── pdf.rs                  # Bounded PDF text/metadata extraction & page splitting
│           ├── office.rs               # Bounded DOCX/XLSX/PPTX XML extraction (zip-bomb guarded)
│           ├── image.rs                # Safe EXIF/dimensions, thumbnails & pHash/dHash calculation
│           ├── archive.rs              # Bounded ZIP/TAR/7z manifest inspection (no extraction to disk)
│           └── text.rs                 # UTF-8/encoding detection & bounded plain-text sampling
├── apps/
│   └── desktop/                        # Tauri v2 desktop application
│       ├── package.json                # React 19, TypeScript, Vite, Tailwind CSS v4, Base UI (@base-ui/react), Vitest
│       ├── tsconfig.json               # Strict TypeScript config
│       ├── vite.config.ts
│       ├── index.html
│       ├── src/                        # React 19 frontend
│       │   ├── main.tsx
│       │   ├── App.tsx
│       │   ├── styles/                 # Calm tactile light/dark tokens + Tailwind v4 theme
│       │   ├── lib/
│       │   │   ├── ipc.ts              # Typed invoke() & listen() bindings matching Rust contracts
│       │   │   ├── types.ts            # Generated/verified TS DTOs (1:1 with Rust serde types)
│       │   │   └── motion.ts           # Reduced-motion helpers (WebKitGTK-safe CSS/SVG)
│       │   ├── components/
│       │   │   ├── ui/                 # Bespoke Base UI (@base-ui/react) + Tailwind CSS v4 primitives
│       │   │   └── shared/             # Cards, badges, confidence bars, path diffs, DecisionTrace panels
│       │   └── features/               # onboarding, queue, rename, history, search, browser,
│       │                               # rules, insights, cleanup, qa, models, settings
│       └── src-tauri/                  # Thin Tauri v2 Rust host shell
│           ├── Cargo.toml              # Depends on filesmate-core (workspace path dep)
│           ├── build.rs                # Tauri v2 build script declaring explicit AppManifest commands for ACL enforcement
│           ├── tauri.conf.json         # App identity, CSP, externalBin sidecars, bundle targets
│           ├── capabilities/
│           │   └── default.json        # Least-privilege Tauri v2 ACL capabilities scoped strictly to main window
│           ├── binaries/               # Build-staged target-triple sidecars (gitignored)
│           └── src/
│               ├── main.rs             # Windows subsystem attribute + bootstrap
│               ├── lib.rs              # AppState initialization, plugin registration, command router
│               ├── commands/           # Thin Tauri #[tauri::command] wrappers delegating to core
│               ├── events.rs           # Core event bus -> Tauri emit() forwarder
│               ├── tray.rs             # Windows/Linux system tray & quick actions
│               └── os_integration/     # Windows Explorer / Linux file-manager context menu installers
└── packaging/                          # Platform packaging assets (Phase 6)
    ├── windows/                        # Sparse MSIX manifest, IExplorerCommand COM DLL, NSIS hooks
    └── linux/                          # Flatpak manifest, AppImage desktop/icons, Nautilus/Dolphin/Thunar templates
```

### Root `.gitignore` Baseline

The root `.gitignore` excludes reference artifacts, build outputs, local databases, and downloaded model packs from day one, while intentionally avoiding bare `models/` or `*.onnx` globs (so Rust source modules and bundled Tier-1 ONNX assets/fixtures are never hidden) and keeping both `Cargo.lock` and `apps/desktop/pnpm-lock.yaml` committed:

```gitignore
# Reference artifacts (never commit)
FileFlorist-1.0.0.dmg
*.dmg

# Rust / Cargo (Cargo.lock is intentionally committed for reproducible app builds)
/target/
**/target/
**/*.rs.bk

# Node / pnpm / Frontend (root pnpm-lock.yaml is intentionally committed)
node_modules/
**/node_modules/
apps/desktop/dist/
apps/desktop/.vite/
*.tsbuildinfo

# Tauri generated files & staged sidecar binaries
apps/desktop/src-tauri/gen/
apps/desktop/src-tauri/binaries/*
!apps/desktop/src-tauri/binaries/.gitkeep

# Local runtime state, SQLite databases, downloaded model packs, logs
*.db
*.db-shm
*.db-wal
*.sqlite
*.sqlite-shm
*.sqlite-wal
/runtime-data/
/downloaded-models/
*.gguf
*.log
.env
.env.*

# OS / Editor
.DS_Store
Thumbs.db
desktop.ini
.vscode/
.idea/
```

### Root `Cargo.toml` Structure

```toml
[workspace]
resolver = "3"
members = [
    "crates/filesmate-core",
    "crates/filesmate-worker",
    "apps/desktop/src-tauri",
]

[workspace.package]
version = "0.1.0"
edition = "2024"
rust-version = "1.92" # Satisfies uuid, ort, and modern workspace dependencies
license = "Apache-2.0"

[workspace.dependencies]
serde = { version = "1", features = ["derive"] }
serde_json = "1"
thiserror = "2"
tokio = { version = "1", features = ["rt-multi-thread", "macros", "sync", "time", "process", "io-util"] }
tracing = "0.1"
# MUST bundle SQLite >= 3.51.3 to avoid the SQLite WAL-reset corruption bug (affects <= 3.51.2 including 3.49.1)
rusqlite = { version = "0.39", features = ["bundled", "modern_sqlite"] }
blake3 = "1"
uuid = { version = "1", features = ["v7", "serde"] }
chrono = { version = "0.4", features = ["serde"] }
directories = "6"
notify = "8"
# Requires >= 5.4.1 for the Windows recycle-only safety fix
trash = "5.4.1"
```

> **Toolchain & Safety Dependency Pinning:**
> - Always commit both root `Cargo.lock` and root `pnpm-lock.yaml` (pnpm workspace default shared lockfile) so builds and CI runs are deterministic.
> - `rusqlite` MUST stay at `0.39` or newer with `bundled` + `modern_sqlite` (bundling SQLite `>= 3.51.3`) to avoid the SQLite WAL-reset corruption bug—**never downgrade below `rusqlite 0.39`**.
> - `trash` MUST stay at `>= 5.4.1` to guarantee the Windows recycle-only safety fix (preventing accidental permanent deletion when Recycle Bin semantics cannot be satisfied).

---

## 2. Core Crate & Process Architecture

### 2.1 High-Level Component & Process Topology

```mermaid
flowchart TB
    subgraph UI["Tauri WebView (React 19 + TS + Tailwind v4)"]
        FE["Feature Views + Typed IPC Client (ipc.ts)"]
    end

    subgraph Host["Tauri v2 Host Process (apps/desktop/src-tauri)"]
        CMD["Typed Command Handlers & Event Bridge"]
        TRAY["Tray / Notifications / Single-Instance"]
        CORE["filesmate-core Engine"]
        CMD --> CORE
        TRAY --> CORE
    end

    subgraph Storage["Local Data (SQLite WAL)"]
        JDB[("journal.db\nMove Ledger & Undo")]
        IDB[("index.db\nFTS5 + Vectors")]
        CFG["settings.toml & rules.json"]
    end

    subgraph Isolated["Crash-Isolated Subprocesses"]
        WRK["filesmate-worker\n(Length-Prefixed JSON stdio: PDF/Office/EXIF/Hash/Archive)"]
        LLAMA["llama-server sidecar (Optional Tier 3)\n(127.0.0.1 Auth + GBNF JSON + VLM + RAG)"]
        WHISP["whisper.cpp sidecar (Optional Tier 3)\n(Audio/Video STT)"]
    end

    FE <-->|"Tauri invoke() / emit()"| CMD
    CORE <--> JDB
    CORE <--> IDB
    CORE <--> CFG
    CORE <-->|"Length-Prefixed JSON (4 MiB max) / Timeout / Mem Cap"| WRK
    CORE -.->|"127.0.0.1 Authenticated HTTP (opt-in)"| LLAMA
    CORE -.->|"Subprocess per media job (opt-in)"| WHISP
```

### 2.2 Crate Responsibility Matrix

#### `crates/filesmate-core`
Pure Rust library crate with **zero dependency on `tauri`**. Organized into eleven canonical modules with strict internal boundaries (no Rust module may be named `src/models/`):

- **`config`**: `AppPaths` resolution via `directories::BaseDirs` (explicitly avoiding `ProjectDirs` double-nesting on Windows), `AppSettings` (`settings.toml`), `FILESMATE_DATA_DIR` test override, and the Practice Folder generator (always creating the demo workspace **outside** FilesMate's protected app-data directory, defaulting to `<UserDocuments>/FilesMate Practice`).
- **`domain`**: Canonical data types (`FileCategory`, UUIDv7 IDs `FileId`/`BatchId`/`OperationId`, `FileItem`, `ExtractedContent`, `ClassificationResult`, `ConfidenceBand`, `Proposal`, `DecisionTrace`, `TraceToken`, `Rule`, `BatchRecord`, `OperationRecord`, `UndoReport`, `UndoConflict`, `SearchHit`, `AppError`/`ApiError`). All Tauri IPC DTOs derive `Serialize, Deserialize` with `#[serde(rename_all = "camelCase")]` and serialize UUIDv7 IDs as strings. Use canonical `Proposal` (not `ProposedMove`), `DecisionTrace` (not `NamingTrace`), and `UndoReport` across all boundaries.
- **`safety`**: Pre-flight path validation distinguishing root-only denylists vs protected OS/app-data subtrees, code-project root detection, handle-based anti-TOCTOU traversal/open (`openat2` / `O_NOFOLLOW` on Linux; `FILE_FLAG_OPEN_REPARSE_POINT` + `GetFileInformationByHandle` + handle-based `FileRenameInfoEx` on Windows), fail-closed symlink/junction/reparse-point refusal, filename sanitization (stripping invalid characters & BiDi overrides, blocking Windows reserved device names `CON`–`LPT9` including Unicode superscripts `COM¹`–`COM³`/`LPT¹`–`LPT³`, re-validating after truncation, and enforcing strict destination path truncation/rejection at `<= 240` UTF-16 code units on Windows and `<= 4_000` bytes on Linux so all created destinations stay portable across Explorer/Win32), deterministic collision naming, fail-closed atomic same-device & verified `EXDEV` cross-filesystem moves, and OS Trash delegation (`trash >= 5.4.1`).
- **`journal`**: Manages `journal.db` exclusively (SQLite WAL via `rusqlite >= 0.39` bundling SQLite `>= 3.51.3`, `synchronous = FULL`, `foreign_keys = ON`). Owns `batches`, `entries`, `journal_ops`, `created_dirs`, and `trash_audit_log`, strict write-ahead move and undo state machines with hex-digest & identity SQL CHECK constraints, startup crash recovery for interrupted `in_progress` and `undo_in_progress` operations, unconditional full BLAKE3 drift verification, and batch & single-operation undo (both accepting `UndoOptions` and returning `UndoReport`).
- **`extract`**: Manages lifecycle of `filesmate-worker` subprocesses and defines the canonical wire protocol (`extract/protocol.rs`, `#[serde(rename_all = "snake_case")]`) using **length-prefixed frames `[u32 big-endian][UTF-8 JSON]` with a hard `4 MiB` max frame size**. Enforces unified per-job timeouts (`3_000 ms` text/images, `8_000 ms` PDF/Office/archives/PDF split, `60_000 ms` multi-page OCR batch with `15_000 ms` per-page cap), crash detection with automatic worker respawn, and per-file quarantine markers (`blake3 + mtime`) so a poisoned file is never re-parsed in an infinite crash loop.
- **`classify`**: Ordered evaluation pipeline:
  1. Deterministic User Rules persisted canonically in `rules.json` (glob/path/extension/content/regex/metadata predicates).
  2. Learned Habits & `KnownDocuments` deterministic parsers (ISO/locale dates, invoice/receipt numbers, vendor patterns, ISO-4217 currency amounts).
  3. Tier-1 ONNX Runtime (`ort`) lightweight document classifier paired with a 40-feature confidence calibrator mapping scores into `AutoApply`, `NeedsReview`, or `Skip`.
- **`naming`**: `NameBuilder` renders template strings (e.g., `{date}_{vendor}_{doc_type}_{subject}.{ext}`) with configurable separator/casing/length budgets, invokes `safety` sanitization, resolves target collisions for preview, and emits a structured `DecisionTrace` (containing `TraceToken` provenance records) powering the UI's **"Why This Name?"** breakdown.
- **`index`**: Manages `index.db` exclusively (SQLite WAL, `synchronous = NORMAL`). Completely rebuildable from disk + extraction cache without ever touching `journal.db`. Stores normalized `items` + `chunks` tables with transactional FTS5 sync (`unicode61 remove_diacritics 2`), conditional `sqlite-vec` (`vec0`) dense vector virtual table, and Reciprocal Rank Fusion (RRF) hybrid search.
- **`watcher`**: Wraps `notify` (`ReadDirectoryChangesW` on Windows; `inotify` on Linux) with an event coalescer, partial-download suffix filter (`.crdownload`, `.part`, `.tmp`, `.download`, `.opdownload`, `~$*`), unified default `settle_ms = 2000` debounce state machine (verifying stable size/mtime plus a non-exclusive read probe), and strict policy enforcement where **folder-level `QueueOnly` mode always takes precedence over auto-apply rules**.
- **`ai`**: Organized into explicit submodules (never `src/models/`):
  - `ai/tier2/`: OCR (`RapidOCR` ONNX via `ort` as the universal cross-platform baseline across Linux and Windows NSIS/unpacked builds; optional `Windows.Media.Ocr` accelerator on Windows **only when MSIX package identity is present**) and local ONNX text embeddings.
  - `ai/tier3/`: Optional `llama-server` (`llama.cpp`) loopback sidecar (per-launch bearer auth + authenticated inference readiness probe + GBNF JSON schemas) and `whisper.cpp` audio/video transcription sidecar.
  - `ai/packs/`: Hardware capability detection and SHA-256 verified model pack manager (strictly offline by default; manifest refreshes and pack downloads occur only when explicitly triggered by the user).
- **`insights`**: Multi-currency spending ledger aggregation (grouped strictly by original ISO-4217 currency code—never auto-converted), RFC-4180 CSV receipt exporter, Tax Pack ZIP generator, Clean Up Analyzer (distinguishing safe reversible organizing of duplicates into `Duplicates/` via `journal` vs explicit user-confirmed Trash cleanup via `safety::trash_file`), grounded RAG Q&A pipeline (buffering and verifying grounded claims before emitting final answers), natural-language rule compiler, PDF multi-document splitter, and document/folder summarizer.

#### `crates/filesmate-worker`
Standalone Rust executable compiled alongside the app and packaged as a Tauri `externalBin` sidecar (`filesmate-worker-<target-triple>[.exe]`).

- **Purpose**: Isolate all parsing of untrusted binary files (malformed PDFs, crafted EXIF/TIFF headers, zip bombs, corrupt Office XML, giant images) outside the main process address space.
- **Transport**: Strictly **length-prefixed UTF-8 JSON frames (`[u32 big-endian length][UTF-8 JSON payload]`, `#[serde(rename_all = "snake_case")]`, `4 MiB` max frame size)** matching `filesmate_core::extract::protocol` over `stdin` (requests) and `stdout` (responses). `stderr` is reserved exclusively for structured diagnostic logs forwarded by `filesmate-core`.
- **Resource Containment** (canonical limits shared identically with [`AI_PIPELINE.md`](./AI_PIPELINE.md) §2.2–§2.3):
  - **Windows**: Spawned inside a Windows Job Object configured with `JOB_OBJECT_LIMIT_PROCESS_MEMORY` (`512 MiB`) and `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` (full process-tree kill; zero orphan worker processes if the host exits).
  - **Linux**: Dedicated process group (`setpgid`) + `PR_SET_PDEATHSIG(SIGKILL)` + `setrlimit(RLIMIT_AS, 1024 MiB)` + supervisor RSS watchdog (`512 MiB`, recycling cleanly after `200` jobs or RSS `> 384 MiB`).
  - **Protocol & Parser Bounds**: Hard `4 MiB` JSON frame cap; `64 KiB` capped `stderr` ring buffer; PDF max `50 MiB` (`14` pages fast pass: first 12 + last 2, expandable for explicit split/Q&A); Office XML max `25 MiB` archive / `10 MiB` decompressed XML / `100:1` zip-bomb ratio; Archives max `1_000` member names (header-only, zero extraction to disk); Text `256 KiB` head + `64 KiB` tail scan emitting up to `16_000` preview chars; Images max `100 MP` (`16_384 × 16_384`).
- **Supported Operations (`snake_case`)**: `health_ping`, `extract` (PDF/Office/Text/CSV/Image EXIF/thumbnails/`pHash`/`dHash`/Archive manifest), `run_rapid_ocr`, `split_pdf` (write validated page-range PDFs to staging directory), `shutdown`.

#### `apps/desktop`
- **`src-tauri/`**: Thin Rust host binding `filesmate-core` into Tauri v2. Holds `Arc<AppEngine>` inside Tauri managed state, translates `core` streams into Tauri events, configures subtle native window translucency on Windows (Mica/Acrylic with solid fallback), registers single-instance forwarding (`tauri-plugin-single-instance`), system tray, native notifications, and enforces **explicit per-command Tauri v2 ACL permissions** via `tauri_build::try_build(Attributes::new().app_manifest(AppManifest::new().commands(&[...])))` in `build.rs` paired with `capabilities/default.json` bound strictly to `"windows": ["main"]` (explicit `"allow-<command>"` entries, zero wildcard window grants) plus a strict CSP (`default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; connect-src 'self' ipc: http://ipc.localhost; img-src 'self' asset: data: blob:; font-src 'self' data:`, where `style-src 'unsafe-inline'` is explicitly scoped for Base UI floating popup positioning styles).
- **`src/`**: React 19 + strict TypeScript + Vite frontend built on **Base UI (`@base-ui/react`) + Tailwind CSS v4** with a bespoke calm tactile light/dark design system. Communicates with Rust strictly through `src/lib/ipc.ts` (never raw scattered `invoke` strings).

---

## 3. Typed IPC Command & Event Contract

### 3.1 Serialization & Error Conventions

- Every Tauri command returns `Result<T, ApiError>`.
- **Tauri IPC DTOs (`filesmate_core::domain`)**: All Rust DTOs use `#[serde(rename_all = "camelCase")]`, tagged enums use `#[serde(tag = "kind", rename_all = "camelCase")]`, and UUIDv7 identifiers (`FileId`, `BatchId`, `OperationId`) serialize as hyphenated UUID strings. Canonical type names are enforced everywhere: `Proposal` (never `ProposedMove`), `DecisionTrace` (never `NamingTrace`), `TraceToken`, and `UndoReport` (returned by **both** `undo_batch` and `undo_operation` for consistent conflict reporting).
- **Worker Stdio Protocol (`filesmate_core::extract::protocol`)**: Explicitly uses `#[serde(rename_all = "snake_case")]` serialized inside **length-prefixed frames (`[u32 big-endian length][UTF-8 JSON payload]`) with a `4 MiB` maximum frame size** (distinct from camelCase Tauri IPC DTOs).
- TypeScript definitions in `apps/desktop/src/lib/types.ts` are kept strictly synchronized with Rust types (generated/verified via `ts-rs` test assertions during CI).
- Standard `ApiError` structure:

```ts
export interface ApiError {
  code:
    | "PathProtected"
    | "FileNotFound"
    | "FileLocked"
    | "CollisionUnresolved"
    | "UndoConflict"
    | "UnsupportedFilesystem"
    | "ManualReviewRequired"
    | "WorkerTimeout"
    | "WorkerCrashed"
    | "ModelNotInstalled"
    | "InsufficientHardware"
    | "ValidationError"
    | "Cancelled"
    | "Internal";
  message: string;
  details?: Record<string, unknown>;
}
```

### 3.2 Frontend -> Backend Commands (`invoke`)

| Domain | Command Name | Request Payload | Response Payload |
| --- | --- | --- | --- |
| **Diagnostics & Safety** | `app_ping` | `{}` | `{ appVersion: string, coreVersion: string, platform: string, journalReady: boolean }` |
| | `check_path_safety` | `{ path: string, watchedRoot?: string }` | `{ allowed: boolean, reason?: SafetyBlockReason }` |
| **Scan & Proposals** | `scan_folder` | `{ folderPath: string, recursive: boolean, includeHidden?: boolean, ruleIds?: string[] }` | `{ scanId: string, proposals: Proposal[], skipped: SkippedFile[], stats: ScanStats }` |
| | `preview_rename` | `{ paths: string[], template: string }` | `{ previews: RenamePreview[] }` (includes `decisionTrace` & collision check) |
| | `create_practice_folder` | `{ parentDir?: string }` | `{ folderPath: string, createdFiles: string[] }` (defaults to `<UserDocuments>/FilesMate Practice`; rejects protected/app-data parents) |
| | `cancel_job` | `{ jobId: string }` | `{ cancelled: boolean }` |
| **Batch Execution** | `execute_batch` | `{ scanId?: string, items: ApprovedProposal[], dryRun?: boolean }` | `{ batchId: string, succeeded: OperationRecord[], failed: OperationFailure[] }` |
| | `resolve_conflict` | `{ operationId: string, strategy: "KeepBoth" \| "Skip" \| "RenameCustom", customName?: string }` | `{ updatedProposal: Proposal }` |
| **Undo & History** | `undo_batch` | `{ batchId: string, options?: UndoOptions }` (`UndoOptions = { allowModified: boolean, onSourceConflict: "skip" \| "restoreWithSuffix" }`) | `UndoReport` (`{ batchId: string, restored: UndoRestoredItem[], removedEmptyDirs: string[], conflicts: UndoConflictItem[], failed: UndoFailedItem[], batchFinalStatus: string }`) |
| | `undo_operation` | `{ operationId: string, options?: UndoOptions }` | `UndoReport` (exact same canonical schema as `undo_batch`) |
| | `list_history_batches` | `{ limit: number, offset: number, query?: string }` | `{ batches: BatchSummary[], total: number }` |
| | `get_batch_details` | `{ batchId: string }` | `{ batch: BatchRecord, operations: OperationRecord[] }` |
| **Search & Browser** | `search_files` | `{ query: string, mode: "Hybrid" \| "Keyword" \| "Semantic", filters?: SearchFilters, limit?: number }` | `{ hits: SearchHit[], tookMs: number, semanticAvailable: boolean }` |
| | `list_directory` | `{ path: string, sortBy?: string, sortDesc?: boolean }` | `{ entries: DirectoryEntry[], breadcrumb: string[] }` |
| | `get_file_inspector` | `{ path: string }` | `{ metadata: FileMetadata, extractedSummary?: string, decisionTrace?: DecisionTrace, history: OperationRecord[] }` |
| | `reindex_folder` | `{ folderPath: string, fullRebuild?: boolean }` | `{ jobId: string }` |
| **Rules CRUD** | `list_rules` | `{}` | `{ rules: Rule[] }` |
| | `upsert_rule` | `{ rule: RuleDraft }` | `{ rule: Rule }` |
| | `delete_rule` | `{ ruleId: string }` | `{ deleted: boolean }` |
| | `reorder_rules` | `{ orderedRuleIds: string[] }` | `{ rules: Rule[] }` |
| | `test_rule_against_folder` | `{ rule: RuleDraft, folderPath: string }` | `{ matches: RuleMatchPreview[] }` |
| **Watcher** | `list_watched_folders` | `{}` | `{ folders: WatchedFolder[] }` |
| | `add_watched_folder` | `{ folderPath: string, mode: "QueueOnly" \| "AutoApplyHighConfidence", settleMs?: number }` | `{ folder: WatchedFolder }` (default `settleMs = 2000`; `QueueOnly` always takes precedence over auto-apply rules) |
| | `remove_watched_folder` | `{ folderId: string }` | `{ removed: boolean }` |
| | `set_watcher_paused` | `{ paused: boolean, folderId?: string }` | `{ status: WatcherStatus }` |
| | `get_watcher_status` | `{}` | `{ status: WatcherStatus }` |
| **Models & AI** | `get_hardware_profile` | `{}` | `{ cpuCores: number, totalRamMb: number, gpuBackend: "None" \| "Vulkan" \| "Cuda" \| "DirectMl", recommendedTier: 1 \| 2 \| 3 }` |
| | `list_model_packs` | `{}` | `{ packs: ModelPackStatus[] }` (offline local manifest view; manifest refresh is strictly user-triggered) |
| | `download_model_pack` | `{ packId: string }` | `{ downloadJobId: string }` |
| | `cancel_model_download` | `{ packId: string }` | `{ cancelled: boolean }` |
| | `delete_model_pack` | `{ packId: string }` | `{ freedBytes: number }` |
| | `ask_files_qa` | `{ question: string, scopePaths?: string[], sessionId?: string }` | `{ requestId: string }` (buffers & validates grounded claims before emitting final answer via `qa:completed`) |
| | `summarize_files` | `{ paths: string[] }` | `{ summary: FileSummaryResult }` |
| | `parse_nl_rule` | `{ prompt: string }` | `{ draftRule: RuleDraft, explanation: string, confidence: number }` |
| | `split_pdf_preview` | `{ pdfPath: string }` | `{ segments: PdfSplitSegment[] }` |
| | `split_pdf_execute` | `{ pdfPath: string, segments: PdfSplitSegment[], outputDir: string }` | `{ batchId: string, createdPaths: string[] }` |
| **Insights & Cleanup** | `get_spending_insights` | `{ fromDate?: string, toDate?: string, folderFilter?: string }` | `{ byCurrency: CurrencySpendingBucket[], topVendors: VendorSpend[], receiptCount: number }` |
| | `export_receipts_csv` | `{ fromDate?: string, toDate?: string, destinationPath: string, includeUtf8Bom?: boolean }` | `{ exportedRows: number, path: string }` |
| | `export_tax_pack_zip` | `{ fromDate?: string, toDate?: string, destinationPath: string }` | `{ includedFiles: number, zipPath: string }` |
| | `scan_cleanup_candidates` | `{ folderPaths: string[], categories: CleanupCategory[] }` | `{ groups: CleanupGroup[], totalReclaimableBytes: number }` |
| | `trash_cleanup_items` | `{ paths: string[] }` | `{ trashedCount: number, freedBytes: number, failed: OperationFailure[] }` (explicit user-confirmed OS Trash action) |
| **Health & Settings** | `get_worker_health` | `{}` | `{ status: "Healthy" \| "Degraded" \| "Restarting", pid?: number, restarts: number, quarantinedCount: number }` |
| | `restart_worker` | `{}` | `{ healthy: boolean }` |
| | `get_settings` | `{}` | `{ settings: AppSettings }` |
| | `update_settings` | `{ patch: Partial<AppSettings> }` | `{ settings: AppSettings }` |

### 3.3 Backend -> Frontend Events (`listen`)

| Event Name | Payload Shape | Trigger |
| --- | --- | --- |
| `scan:progress` | `{ scanId: string, processed: number, total: number, currentFile: string }` | Emitted throttled (max 10 Hz) during folder scan |
| `scan:completed` | `{ scanId: string, proposalCount: number, elapsedMs: number }` | Emitted when background scan finishes |
| `batch:progress` | `{ batchId: string, completed: number, total: number, currentPath: string }` | Emitted during batch move/rename execution |
| `batch:completed` | `{ batchId: string, succeeded: number, failed: number }` | Emitted on batch commit |
| `watcher:file_settled` | `{ folderId: string, path: string }` | Emitted once a new/modified file passes settle debounce (`settle_ms = 2000` default) |
| `watcher:proposal_ready` | `{ folderId: string, proposal: Proposal }` | Emitted when watched file enters Review Queue |
| `watcher:auto_applied` | `{ folderId: string, batchId: string, operation: OperationRecord }` | Emitted when high-confidence rule/AI auto-moves a file (only when folder is not `QueueOnly`) |
| `watcher:error` | `{ folderId: string, message: string }` | Emitted on watch permission loss or folder removal |
| `index:progress` | `{ jobId: string, indexed: number, total: number, phase: "Extract" \| "Ocr" \| "Embed" }` | Emitted during background indexing |
| `model:download_progress` | `{ packId: string, downloadedBytes: number, totalBytes: number, stage: "Downloading" \| "VerifyingSha256" \| "Extracting" }` | Emitted during opt-in model pack install |
| `model:status_changed` | `{ packId: string, status: "NotInstalled" \| "Ready" \| "Error", error?: string }` | Emitted on pack state transition |
| `worker:health_changed` | `{ status: "Healthy" \| "Degraded" \| "Restarting", restarts: number, lastError?: string }` | Emitted when worker restarts or quarantines a file |
| `qa:token` | `{ requestId: string, delta: string }` | Optional post-validation streaming chunk (never emitted before grounding verification passes) |
| `qa:completed` | `{ requestId: string, answer: string, citations: QaCitation[], grounded: boolean }` | Final verified Q&A payload (sets `grounded: false` with *"Not in these files"* whenever claims fail grounding checks or evidence is absent) |
| `os:context_menu_invoked` | `{ action: "organize" \| "rename" \| "ask" \| "split_pdf", paths: string[] }` | Forwarded via single-instance handler from OS context menu |

---

## 4. Local Data Directory Conventions

All paths are resolved centrally in `filesmate_core::config::AppPaths` explicitly via **`directories::BaseDirs`** (or a dedicated platform-specific helper) with an environment override (`FILESMATE_DATA_DIR`) exclusively for isolated automated tests and developer sandboxes.

> **Do NOT use `ProjectDirs::from("app", "FilesMate", "FilesMate")` on Windows:** `ProjectDirs` appends both organization and application segments on Windows, producing a duplicated `FilesMate\FilesMate` directory tree. Resolving explicitly from `BaseDirs` keeps paths clean and canonical across Windows and Linux.

| Data Category | Windows (`10/11`) | Linux (`XDG Base Directory Spec`) | Contents & Durability Policy |
| --- | --- | --- | --- |
| **Config** | `%APPDATA%\FilesMate\config\` | `$XDG_CONFIG_HOME/filesmate/`<br>*(fallback `~/.config/filesmate/`)* | `settings.toml`, `rules.json` (canonical User Rules store), `watched_folders.json`. Human-readable, atomic write-temp-and-rename updates. |
| **Safety Data** | `%LOCALAPPDATA%\FilesMate\data\` | `$XDG_DATA_HOME/filesmate/`<br>*(fallback `~/.local/share/filesmate/`)* | **`journal.db`** (SQLite WAL, `synchronous = FULL`), `quarantine.json` (poisoned file hashes). Hard-blocked from organization by `FileSafety`. |
| **Search Index** | `%LOCALAPPDATA%\FilesMate\data\` | `$XDG_DATA_HOME/filesmate/`<br>*(fallback `~/.local/share/filesmate/`)* | **`index.db`** (SQLite WAL, `synchronous = NORMAL` — `items` + `chunks` + transactional FTS5 + conditional `vec0`; fully rebuildable). |
| **Model Packs** | `%LOCALAPPDATA%\FilesMate\data\models\<pack-id>\<version>\` | `$XDG_DATA_HOME/filesmate/models/<pack-id>/<version>/`<br>*(fallback `~/.local/share/filesmate/models/<pack-id>/<version>/`)* | SHA-256 verified ONNX, RapidOCR, embedding, GGUF, and Whisper weights partitioned by `<pack-id>/<version>` for atomic upgrades/rollbacks. |
| **Cache** | `%LOCALAPPDATA%\FilesMate\cache\` | `$XDG_CACHE_HOME/filesmate/`<br>*(fallback `~/.cache/filesmate/`)* | `thumbs/` (WebP thumbnails), `ocr-cache/`, `staging/` (temporary PDF split / export staging). Safe to purge at any time. |
| **Logs** | `%LOCALAPPDATA%\FilesMate\logs\` | `$XDG_STATE_HOME/filesmate/logs/`<br>*(fallback `~/.local/state/filesmate/logs/`)* | Daily rolling `filesmate.log` & `worker.log` (max 5 files × 5 MiB). File contents and PII are never logged at `INFO` or below. |
| **Practice Folder** *(User Workspace)* | `<UserDocuments>\FilesMate Practice\` *(or user-selected non-protected parent)* | `<UserDocuments>/FilesMate Practice/` *(or user-selected non-protected parent)* | Synthetic demo files for safe onboarding walkthroughs. **MUST live outside FilesMate's protected app-data directory** (never under `%LOCALAPPDATA%\FilesMate\data\` or `$XDG_DATA_HOME/filesmate/`). |

> **Design Rule — Separate Databases (`journal.db` vs. `index.db`):**
> Undo durability must never share failure modes with heavy indexing/embedding writes. Keeping `journal.db` tiny, isolated, and `synchronous = FULL` guarantees 1-click Undo remains rock-solid even if `index.db` is being rebuilt or wiped after a schema/model upgrade.

---

## 5. OS-Specific Integration Architecture

### 5.1 Windows (Windows 10/11 x64)

| Integration | Implementation Strategy |
| --- | --- |
| **Window Surface & Translucency** | Subtle native **Windows 11 Mica** (and Windows 10 Acrylic fallback) applied to chrome/sidebar via Tauri window effects (`window-vibrancy` / Tauri native effects), paired with calm tactile light/dark `shadcn/ui` surfaces. Automatically falls back to crisp opaque surfaces when OS transparency effects are disabled or High Contrast is enabled. |
| **System Tray** | Tauri v2 `TrayIconBuilder` with crisp monochrome/adaptive ICO icon. Menu: *Open FilesMate*, *Review Queue (N)*, *Pause/Resume Watcher*, *Undo Last Batch*, *Quit*. Closing the main window minimizes to tray (configurable). |
| **Notifications** | Native Windows Toast notifications via `tauri-plugin-notification` with registered `AppUserModelID` (`app.filesmate.desktop`). Supports click-to-focus queue and quick notification on auto-organized batches. |
| **Context Menu (Windows 11 Modern)** | Lightweight native `IExplorerCommand` COM DLL registered via a **Sparse MSIX Package Identity** (`packaging/windows/sparse-msix/`). Exposes a clean top-level **"FilesMate"** submenu (*Organize with FilesMate*, *Smart Rename*, *Ask FilesMate*) directly in the Windows 11 Explorer menu without requiring "Show more options". |
| **Context Menu (Windows 10 & Fallback)** | Per-user registry verbs under `HKCU\Software\Classes\*\shell\FilesMate` and `HKCU\Software\Classes\Directory\shell\FilesMate` (no admin UAC required) invoking `"%LOCALAPPDATA%\Programs\FilesMate\filesmate.exe" --context-action <action> "%1"`. |
| **Single-Instance Routing** | `tauri-plugin-single-instance` intercepts CLI invocations from Explorer context menus, focuses the running window, and emits `os:context_menu_invoked` with the selected paths. |
| **Installers & Packaging** | Primary **NSIS `.exe`** installer (per-user default, optional machine-wide) bundling WebView2 bootstrapper check + `filesmate-worker-x86_64-pc-windows-msvc.exe` sidecar, plus signed **MSIX** package for enterprise/Store-style clean install/uninstall. |

### 5.2 Linux (x64 & arm64, X11 & Wayland)

| Integration | Implementation Strategy |
| --- | --- |
| **System Tray** | Tauri v2 `libayatana-appindicator` / StatusNotifierItem (`org.kde.StatusNotifierWatcher`). **Graceful degradation**: on desktop environments without a tray host (e.g., stock GNOME without AppIndicator extension), FilesMate detects tray unavailability cleanly, keeps standard close-to-exit behavior, and surfaces watcher alerts via desktop notifications. |
| **Notifications** | Freedesktop `org.freedesktop.Notifications` D-Bus interface (`tauri-plugin-notification`), compliant with GNOME, KDE Plasma, XFCE, and `dunst`/`mako` on Wayland compositors. |
| **Context Menus (User-Space, No `sudo`)** | Installed/uninstalled cleanly from *Settings -> OS Integration*:<br>• **Nautilus (GNOME Files):** User extension at `~/.local/share/nautilus-python/extensions/filesmate_menu.py` (with pure-shell fallback scripts in `~/.local/share/nautilus/scripts/`).<br>• **Dolphin (KDE Plasma 5/6):** KIO Service Menu `.desktop` at `~/.local/share/kio/servicemenus/filesmate.desktop`.<br>• **Thunar (XFCE):** Managed `<action>` entries inside `~/.config/Thunar/uca.xml` (delimited with XML comments and backed up before edit).<br>All invoke `filesmate --context-action <action> %F`, routed via `tauri-plugin-single-instance` UNIX socket/D-Bus to the active instance. |
| **Installers & Packaging** | • **AppImage** (`x86_64` & `aarch64`): self-contained portable binary.<br>• **Flatpak**: `app.filesmate.Desktop` manifest on `org.gnome.Platform` (WebKitGTK 4.1) with explicit `xdg-download`/`xdg-documents`/host-read permissions or XDG FileChooser Portal support, plus `--talk-name=org.freedesktop.Notifications` and `--talk-name=org.kde.StatusNotifierWatcher`.<br>• **`.deb`**: Debian/Ubuntu package with proper `libwebkit2gtk-4.1-0`, `libayatana-appindicator3-1`, and `.desktop` MIME/icon integration. |

---

## 6. UI Design System & Linux WebKitGTK Rendering Constraints

FilesMate's UI is built on **Base UI (`@base-ui/react`) + Tailwind CSS v4** with a **bespoke, tactile light and dark design system** (distinctive archival-craft aesthetic, not generic stock SaaS/shadcn chrome) and **subtle lightweight CSS/OS translucency** (native Windows Mica/Acrylic via Tauri on Windows; clean, crisp layered surfaces on Linux WebKitGTK).

Because Tauri v2 renders with **WebView2 (Chromium)** on Windows and **WebKitGTK 4.1** on Linux (X11 and Wayland), the frontend obeys strict cross-engine rules so Linux never suffers blank windows, flickering, or driver crashes:

1. **No WebGL2 / Liquid Glass Dependency in Phases 1–4**:
   - Phases 1–4 must have **zero WebGL / WebGL2 / Liquid Glass shader dependencies**. WebKitGTK under Wayland + NVIDIA/Mesa DMA-BUF frequently exhibits blank frames or compositor crashes with WebGL contexts.
   - All charts (Spending Insights, Storage Breakdown), badges, diffs, and interactive micro-feedback use **standard SVG + HTML + lightweight CSS**.
   - Any optional, gated **hero-only glass polish** (e.g., an opt-in ambient header effect) is strictly deferred to later polish (post-Phase 4) and must be disabled by default when `prefers-reduced-motion: reduce`, software rendering, or Linux WebKitGTK is detected.
2. **Tactile Surfaces & Compositor-Safe Translucency**:
   - **Windows**: Subtle OS-native Mica/Acrylic behind primary navigation chrome + lightweight CSS translucency tokens (`--surface-glass`) on light/dark themes.
   - **Linux (WebKitGTK)**: Clean opaque/lightly-tinted tactile surfaces with hairline borders and soft elevation shadows instead of heavy translucency. Never nest `backdrop-filter: blur()` over virtualized scrolling lists (known WebKitGTK compositing bottleneck).
3. **Reduced Motion & GPU-Safe Transitions**:
   - Honor `@media (prefers-reduced-motion: reduce)` globally and expose an explicit *"Reduce Animations"* toggle in Settings.
   - Animate only `transform` and `opacity`; avoid animating `filter`, `box-shadow`, or `width`/`height` on large lists.
4. **Virtualized Lists for Large Folders**: Use DOM windowing (e.g., `@tanstack/react-virtual`) for Review Queues, File Browsers, and History timelines so folders with 10,000+ files render smoothly on both WebView2 and WebKitGTK.
5. **Cross-Engine CSS Baseline**: Verify CSS features against **WebKitGTK 2.42+** (Tailwind CSS v4 & Base UI states degrade cleanly; bundle WOFF2 system-independent fonts such as Geist/Newsreader/JetBrains Mono for identical metrics across distros).
6. **Wayland & X11 Compatibility**:
   - Use standard OS window decorations by default on Linux (avoids Wayland CSD/shadow/resize bugs across Mutter, KWin, and wlroots).
   - Use Tauri v2 native `drag-drop` events (not HTML5 `File.path`, which does not exist in standard browsers/WebKitGTK) for dropping folders/files into the window.
   - Document and detect known Linux GPU driver issues cleanly (providing a diagnostic note / launcher flag for `WEBKIT_DISABLE_DMABUF_RENDERER=1` if WebKitGTK fails to initialize hardware compositing on legacy NVIDIA setups).

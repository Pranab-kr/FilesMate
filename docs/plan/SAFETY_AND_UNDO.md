# FilesMate — Safety Invariants, MoveJournal & Undo Technical Specification

**Target Platforms:** Windows 10/11 (`x86_64`) and Linux Desktop (`x86_64`, `aarch64`) **ONLY**  
**Workspace Crates:** `crates/filesmate-core`, `crates/filesmate-worker`, `apps/desktop` (Tauri v2)  
**Design Axiom:** *Never lose, overwrite, corrupt, or silently break a user file or code repository — even across crashes, power loss, symlinks, active downloads, concurrent edits, or cross-volume moves.*

---

## 1. Safety Architecture & Canonical Module Ownership

Every filesystem mutation in FilesMate MUST pass through the audited safety and journal choke points inside `crates/filesmate-core`. Neither the AI/classification modules (`crates/filesmate-core/src/classify/`, `src/ai/`) nor Tauri command handlers (`apps/desktop/src-tauri`) may call `std::fs::rename`, `std::fs::remove_file`, or `std::fs::remove_dir_all` directly.

Aligned with [`ARCHITECTURE.md`](./ARCHITECTURE.md), responsibilities are cleanly separated across `safety/`, `journal/`, `watcher/`, and `domain/`:

```text
crates/filesmate-core/src/
├── domain/
│   ├── ids.rs           // UUIDv7 strongly-typed IDs: BatchId, OperationId, EntryId, FileId
│   ├── proposal.rs      // Proposal, DecisionTrace, RoutingDecision (#[serde(rename_all = "camelCase")])
│   ├── records.rs       // BatchRecord, OperationRecord, UndoReport, UndoConflict
│   └── error.rs         // AppError (incl. AppError::UnsupportedFilesystem, PathProtected, UndoConflict)
├── safety/
│   ├── mod.rs           // Public SafetyFacade & MoveExecutor API
│   ├── policy.rs        // FileSafety: root-only denylist, protected subtrees, code project markers, hidden/system rules
│   ├── reparse.rs       // Handle-relative traversal (openat2 / Win32 pinned handles), reparse-point fail-closed checks
│   ├── sanitize.rs      // Cross-OS filename & path sanitizer (Windows + Linux portable)
│   ├── move_exec.rs     // Fail-closed atomic no-clobber rename & verified EXDEV cross-volume move
│   └── trash.rs         // Explicit user-confirmed OS Trash / Recycle Bin bridge (trash >= 5.4.1)
├── journal/
│   ├── mod.rs           // Public MoveJournal & UndoEngine facade
│   ├── schema.rs        // SQLite WAL migrations (batches, entries, journal_ops, created_dirs, trash_audit_log)
│   ├── store.rs         // Write-ahead persistence (rusqlite >= 0.39 / bundled SQLite >= 3.51.3)
│   ├── recovery.rs      // Startup crash-reconciliation protocol for in_progress & undo_in_progress ops
│   └── undo.rs          // Single-file & full-batch reverse-topological Undo engine + UndoReport
└── watcher/
    └── settle.rs        // StabilityTracker: partial download & write-lock settle guard (default settle_ms = 2000)
```

### Canonical Domain & Serialization Conventions

- **UUIDv7 Identifiers:** All batch, entry, and operation IDs (`BatchId`, `OperationId`, `EntryId`) use time-sortable **UUIDv7** (`uuid = { version = "1", features = ["v7", "serde"] }`), serialized as canonical hyphenated lowercase strings.
- **IPC Serialization:** All IPC-exposed Rust types (`Proposal`, `DecisionTrace`, `BatchRecord`, `OperationRecord`, `UndoReport`, `UndoConflict`, `SafetyBlockReason`, `SafetyWarning`) derive `Serialize, Deserialize` with `#[serde(rename_all = "camelCase")]` (and tagged enums with `#[serde(tag = "kind", rename_all = "camelCase")]`). SQLite column values use lowercase `snake_case` text with strict `CHECK` constraints, mapped explicitly at the persistence boundary.
- **Custom Rules Source:** User-defined organization rules are stored atomically in `<AppPaths::config_dir>/rules.json` (never overriding `FileSafety` invariants or a watched folder's `QueueOnly` mode).

---

## 2. The Seven Non-Negotiable Safety Invariants

### Invariant 1: Never Auto-Delete (Reversible Organization vs. Explicit OS Trash)

FilesMate **never** automatically deletes user files.

- **Codebase Rule:** File unlinking (`unlinkat` / handle-based delete disposition) is strictly banned on user files except in three tightly audited internals:
  1. Unlinking `source_path` via its pinned source parent directory handle as the final step of a **verified cross-volume move** (strictly *after* staging copy, metadata preservation, `sync_all()`, staging BLAKE3 re-read verification, atomic no-clobber publish, destination directory `fsync`, `staging_committed = 1` WAL commit, AND final source handle identity + BLAKE3 re-verification).
  2. Unlinking FilesMate's own uniquely named temporary staging files (`.filesmate-stage-<op_id>`).
  3. Explicitly user-triggered Undo of an unmodified FilesMate-generated derivative output (`op_kind = 'create_output'`, e.g., a split PDF segment) whose current BLAKE3 digest still matches the recorded output digest (never deleting the original source file).
- **Duplicate Handling During Organization:** Organizing exact duplicates moves redundant copies into `<watched_root>/Duplicates/` as ordinary reversible journaled moves (`op_kind = 'move_rename'`) with 1-click Undo.
- **Explicit Clean Up Trash Actions (`crates/filesmate-core/src/safety/trash.rs`):**
  - Sending items to OS Trash / Recycle Bin occurs **only** when the user explicitly selects candidates in the Clean Up Analyzer and confirms the destructive-action modal (`trash_cleanup_items`).
  - Never triggered by background watchers, auto-sort rules, or organization batches.
  - Uses **`trash >= 5.4.1`** (mandating `>= 5.4.1` where the Windows recycle-only safety fix shipped, ensuring Win32 `IFileOperation` fails closed rather than silently permanently deleting files when the Recycle Bin is full or disabled; uses the Freedesktop Trash Spec `$XDG_DATA_HOME/Trash` with `.trashinfo` on Linux).
  - Audited in the dedicated `trash_audit_log` table inside `journal.db` (kept strictly separate from reversible `journal_ops` rows) so Activity History shows every user-trashed item and instructs the user to restore from the OS Recycle Bin / Trash if needed.

---

### Invariant 2: Protected Paths, Code Projects & Hidden/System Guard (`FileSafety`)

`FileSafety::check_path(&self, path: &Path, watched_root: &Path)` runs both when **registering a watched folder** and **before inspecting or mutating every individual file**.

```rust
// crates/filesmate-core/src/safety/policy.rs

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum SafetyBlockReason {
    RootDirectoryNotWatchable { matched_root: String },
    ProtectedOsSubtree { matched_subtree: String },
    AppDataSubtree { matched_subtree: String },
    InsideCodeProject { project_root: String, marker: String },
    HiddenOrSystemFile,
    NotTopLevelLooseFile,
    SymlinkOrReparsePoint { detail: String },
    CloudPlaceholderDehydrated,
    ActiveDownloadOrTempFile { pattern: String },
    FileLockedOrUnsettled,
    ZeroByteNewFile,
    PathEscapesAuthorizedRoot,
    PathTooLong { length: usize, limit: usize },
    InvalidUtf8Filename,
    NotRegularFile,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum SafetyWarning {
    UncertainProjectMarker { path: String, marker: String },
    MetadataLossRiskCrossVolume { detail: String },
}
```

#### 2.1 Root-Only Denylist vs. Protected Subtrees (Critical Distinction)

`FileSafety` enforces two **distinct** path-matching rules after path normalization (stripping Windows `\\?\` verbatim prefixes and case-folding drive/path comparisons on Windows):

1. **Root-Only Denylist (Exact Match ONLY — NEVER Prefix-Block Descendants):**
   - **Linux:** `/`
   - **Windows:** Drive roots (`C:\`, `D:\`, …, `Z:\`) and UNC share roots (`\\server\share\`).
   - **Rule:** Reject choosing any root itself as a watched or target directory (`SafetyBlockReason::RootDirectoryNotWatchable`). **Do NOT prefix-block descendants** of `/` or `C:\`, because normal user folders such as `C:\Users\<user>\Downloads` and `/home/<user>/Downloads` descend from them.
2. **Protected Subtrees (Prefix-Blocked — Blocks the Directory AND All Descendants):**

| OS | Protected OS Subtrees (Prefix-Blocked) | Protected App Data & Sensitive Subtrees (Prefix-Blocked) |
| :--- | :--- | :--- |
| **Windows** | `C:\Windows` (`%SystemRoot%`), `C:\Program Files`, `C:\Program Files (x86)`, `C:\ProgramData`, `C:\Recovery`, `C:\$Recycle.Bin`, `C:\System Volume Information`, `C:\Users\Default`, `C:\PerfLogs` | `%APPDATA%`, `%LOCALAPPDATA%`, `%USERPROFILE%\NTUSER*`, `%USERPROFILE%\.ssh`, `%USERPROFILE%\.gnupg`, and **all resolved FilesMate `AppPaths`** (`config`, `data`, `cache`, `logs`) |
| **Linux** | `/bin`, `/sbin`, `/usr`, `/etc`, `/lib`, `/lib64`, `/boot`, `/proc`, `/sys`, `/dev`, `/run`, `/var`, `/opt`, `/srv`, `/root`, `/snap`, `/nix`, `/lost+found` | `$XDG_CONFIG_HOME` (`~/.config`), `$XDG_DATA_HOME` (`~/.local/share`), `$XDG_CACHE_HOME` (`~/.cache`), `$XDG_STATE_HOME` (`~/.local/state`), `~/.ssh`, `~/.gnupg`, `~/.mozilla`, `~/.thunderbird`, `~/.cargo`, `~/.rustup`, and **all resolved FilesMate `AppPaths`** (`config`, `data`, `cache`, `logs`) |

- **Practice Folder Placement:** The onboarding Practice Folder MUST be created **outside** protected app data — defaulting to `<UserDocuments>/FilesMate Practice` (e.g., `C:\Users\<user>\Documents\FilesMate Practice` on Windows, `~/Documents/FilesMate Practice` on Linux, or another user-selected non-protected parent directory). This guarantees `FileSafety` never needs a special-case bypass inside FilesMate's own `AppPaths`.

#### 2.2 Code Project Detection (Strong vs. Weak Markers & Downloads Edge Case)

Code project markers are stratified into **Strong VCS/Workspace Markers** and **Weak Single-File Manifest Markers** so a single downloaded manifest file inside `Downloads` or `Desktop` cannot accidentally disable organization for the entire folder:

| Marker Class | Exact Names / Patterns | Behavior |
| :--- | :--- | :--- |
| **Strong VCS & Workspace Markers** | `.git` *(directory OR file — handles Git worktrees & submodules)*, `.hg`, `.svn`, `Cargo.toml` paired with sibling `src/` (or `Cargo.lock`), `*.sln`, `*.csproj`, `*.fsproj` | **Always** classifies the directory and its entire subtree as a Code Project Root (`InsideCodeProject`), subject only to the `$HOME` dotfile-repo stop boundary below. |
| **Weak Single-File Manifest Markers** | `package.json`, `Makefile`, `pyproject.toml`, standalone `Cargo.toml`, `go.mod`, `CMakeLists.txt`, `pom.xml`, `build.gradle`, `build.gradle.kts`, `flake.nix`, `composer.json`, `Gemfile`, `mix.exs`, `deno.json`, `deno.jsonc`, `bun.lock`, `bun.lockb`, `pubspec.yaml`, `stack.yaml`, `Package.swift` | **Outside `Downloads`/`Desktop` (or inside any subdirectory beneath them):** classifies the directory as a Code Project Root (`InsideCodeProject`).<br>**Directly at the root of `Downloads` or `Desktop`:** classifies as a Code Project Root **only** when paired with a sibling source directory (`src/`, `lib/`, `app/`, `cmd/`, `Sources/`, `tests/`, `node_modules/`) OR companion ecosystem lockfile (`package-lock.json`, `pnpm-lock.yaml`, `yarn.lock`, `bun.lock*`, `Cargo.lock`, `poetry.lock`, `uv.lock`, `composer.lock`, `Gemfile.lock`, `mix.lock`, `deno.lock`, `pubspec.lock`). |

- **Standalone Weak Marker Policy (`UncertainProjectMarker`):**
  - If a standalone weak marker (e.g., a single downloaded `package.json`, `Makefile`, or `pyproject.toml`) sits directly inside `Downloads` or `Desktop` with no sibling source directory or lockfile:
    1. FilesMate does **not** disable organizing other loose files in `Downloads`/`Desktop`.
    2. `FileSafety` emits `SafetyWarning::UncertainProjectMarker { path, marker }`.
    3. The marker file itself is held for review (`HoldForReview`, never auto-moved).
    4. The UI displays a clear banner offering an explicit per-folder user override policy persisted in `watched_folders.json`: **`TreatAsLooseFile`** (dismiss warning for this marker) or **`ProtectFolderAsProject`** (block the folder as a code project).
- **Ancestor Walk Rule (`$HOME` Dotfile-Repo Stop Boundary):**
  - Walk upward from `candidate_dir` checking each ancestor directory for project markers.
  - Stop before treating a `.git` repository directly inside `$HOME` / `%USERPROFILE%` (common with dotfile managers) as blocking `~/Downloads` or `~/Desktop`. However, `$HOME` itself cannot be added as a watched folder if it contains a project marker, and any strong marker inside `~/Downloads` or any marker inside a subfolder beneath it immediately blocks that subtree.

#### 2.3 Hidden Files, Dotfiles, System Attributes & Non-UTF-8 Names

- **Cross-platform dotfile rule:** Any path component starting with `.` (e.g., `.env`, `.gitignore`, `.config`, `.DS_Store`) → blocked (`SafetyBlockReason::HiddenOrSystemFile`).
- **Windows-specific:** Any entry with `FILE_ATTRIBUTE_HIDDEN` (`0x0000_0002`) or `FILE_ATTRIBUTE_SYSTEM` (`0x0000_0004`) (e.g., `desktop.ini`, `Thumbs.db`, `ntuser.dat`) → blocked (`SafetyBlockReason::HiddenOrSystemFile`).
- **Linux non-UTF-8 `OsStr` filenames:** FilesMate never panics (`.to_str().unwrap()` is banned on filesystem paths) and never lossily rewrites raw byte names; non-UTF-8 entries are skipped safely with `SafetyBlockReason::InvalidUtf8Filename` and a structured diagnostic warning.

---

### Invariant 3: Loose-Files-Only Top-Level Policy & `QueueOnly` Precedence

- By default, every watched folder operates in **Strict Top-Level Loose-Files Mode (`max_depth = 1`)**: only direct child regular files of `watched_root` are inspected. Existing subdirectories (extracted bundles, photo albums, software folders) are never descended into, flattened, renamed, or relocated.
- **Explicit User Override Only:** A manual one-shot *"Organize inside this subfolder"* action must target a user-selected directory passing `FileSafety` and still defaults to `max_depth = 1` unless bounded recursion is explicitly enabled (which always prunes hidden directories, symlinks/reparse points, and any code-project subtree).
- **`QueueOnly` Mode Always Overrides Auto-Apply Rules:** When a watched folder is configured in `QueueOnly` mode, **no file in that folder may ever be auto-moved** — even if a custom rule in `rules.json` sets `auto_apply = true` or Tier-1/2/3 confidence exceeds `0.95`. Every candidate in a `QueueOnly` folder routes strictly to the Review Queue until explicitly approved by the user.

---

### Invariant 4: True Handle-Based Anti-TOCTOU Traversal & Mutation

Pathname-based `canonicalize(path)` followed by `rename(path)` or `open(path)` is vulnerable to symlink-swap TOCTOU races. Across **Stage 0 extraction, move execution, startup crash recovery, and Undo**, FilesMate uses **handle-relative traversal and pinned parent directory handles** (`crates/filesmate-core/src/safety/reparse.rs`).

#### 4.1 Linux Handle-Relative Protocol
1. **Pinned Root & Parent Descriptors:** Open `watched_root` and `target_root` as directory file descriptors (`O_RDONLY | O_DIRECTORY | O_CLOEXEC`).
2. **Symlink-Free Descendant Resolution:**
   - **Primary (Linux kernel `>= 5.6`):** Traverse relative paths via `openat2(root_fd, rel_path, &open_how { flags: ..., resolve: RESOLVE_NO_SYMLINKS | RESOLVE_BENEATH })`. Any intermediate symlink or `..` escape fails atomically in-kernel with `ELOOP` / `EXDEV` → mapped to `SafetyBlockReason::SymlinkOrReparsePoint` or `PathEscapesAuthorizedRoot`.
   - **Fallback (kernels `< 5.6` or restricted seccomp):** Walk strictly component-by-component using `openat(cur_dirfd, component, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)` verifying `O_DIRECTORY` on every parent component, then open leaf files via `openat(parent_dirfd, leaf_name, O_RDONLY | O_NOFOLLOW | O_CLOEXEC)`.
3. **File Descriptor Identity Verification:** Verify `S_ISREG(st.st_mode)` and record `(st_dev, st_ino)` via `fstat(fd)` directly on the open file descriptor. Re-verify `(st_dev, st_ino)` before and after reads, hashing, and mutations.
4. **Descriptor-Anchored Mutations & Fail-Closed Linux Cross-Volume Retire Protocol:**
   - **Documented Threat Model:** FilesMate protects user files against concurrent benign applications (browsers, sync clients, editors) and other non-owner OS users sharing a directory. Another hostile process executing as the **same effective UID** (or `root`) already holds arbitrary kernel `unlink` authority over all files owned by that UID and is outside single-UID userland filesystem isolation.
   - Keep parent `dirfd`s pinned and invoke `renameat2(src_dirfd, src_name, dst_dirfd, dst_name, RENAME_NOREPLACE)`, `mkdirat(parent_dirfd, name, 0o755)`, and **`openat(dst_dirfd, staging_name, O_RDWR | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0o600)`** (`O_RDWR` so the exact same pinned descriptor is written, `sync_all()`'d, rewound to offset 0, and re-read for BLAKE3 verification).
   - **Fail-Closed Cross-Volume Source Retirement via Private `0o700` Namespace (Never Unlink Directly in Shared `src_dirfd`!):** Because Linux provides no `unlinkfd` syscall, FilesMate **never** calls `unlinkat` inside a shared or user-facing directory:
     1. Persist `retire_path = <src_dir>/.filesmate-retire-<op_id>.d/payload` write-ahead in `journal_ops` (`synchronous = FULL`).
     2. Create an exclusive per-op private directory `mkdirat(src_dirfd, ".filesmate-retire-<op_id>.d", 0o700)` and open `retire_dirfd = openat(src_dirfd, ".filesmate-retire-<op_id>.d", O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)`.
     3. **Verify Protected Namespace (`0o700` + Owner UID) — Fail Closed if Unenforceable:** Call `fstat(retire_dirfd)` and assert `S_ISDIR`, `st_uid == geteuid()`, and `(st_mode & 0o777) == 0o700`. If the underlying filesystem cannot enforce `0o700` owner-only permissions (e.g., `vfat`, `exfat`, `ntfs3`, `cifs` ignoring POSIX mode bits, or mismatched UID): remove the empty directory if possible, **do NOT unlink the source file**, preserve both `source_path` and `dest_path`, and mark `needs_manual_review` (`conflict_reason = 'retire_namespace_unprotected'`).
     4. Atomically move `src_name` out of the user namespace into the protected `0o700` directory without deleting anything: `renameat2(src_dirfd, src_name, retire_dirfd, "payload", RENAME_NOREPLACE)` + `fsync(retire_dirfd)` + `fsync(src_dirfd)`. (If `renameat2` fails with `EINVAL`/`ENOSYS`/`EOPNOTSUPP`, fail closed with `AppError::UnsupportedFilesystem` and preserve both files.)
     5. Open `retired_fd = openat(retire_dirfd, "payload", O_RDONLY | O_NOFOLLOW | O_CLOEXEC)` and verify ALL FOUR inside the isolated namespace: (a) `S_ISREG` & `(st_dev, st_ino) == source_identity`, (b) `st_nlink == 1`, (c) `BLAKE3(retired_fd) == source_blake3`, and (d) `fstat(retire_dirfd)` still satisfies `st_uid == geteuid()` and `(st_mode & 0o777) == 0o700`.
     6. **Fail-Closed Preservation on Any Mismatch:** If any check in Step 5 fails (e.g., a concurrent writer replaced or modified `src_name` right before Step 4, or directory permissions weakened): **do NOT unlink** `"payload"`; attempt `renameat2(retire_dirfd, "payload", src_dirfd, src_name, RENAME_NOREPLACE)` to restore the unrelated file (leaving `"payload"` intact inside the private dir if `src_name` is now occupied) and mark `needs_manual_review` — **zero unverified objects are ever deleted**.
     7. Only when Step 5 passes all four checks inside the verified `0o700` owner-only `retire_dirfd`: `unlinkat(retire_dirfd, "payload", 0)` + `fsync(retire_dirfd)` + `unlinkat(src_dirfd, ".filesmate-retire-<op_id>.d", AT_REMOVEDIR)` + `fsync(src_dirfd)`. (The exact same fail-closed `0o700` retire protocol applies symmetrically to `dest_path` during a Linux cross-volume Undo and during startup crash recovery.)

#### 4.2 Windows Handle-Pinned & Fail-Closed Reparse Protocol
1. **Component-by-Component Pinned Walk:** Start from an opened handle on the validated root directory (`CreateFileW` with `FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT`). Walk each child component individually, opening each directory/leaf handle with `FILE_FLAG_OPEN_REPARSE_POINT` and inspecting `dwFileAttributes` via `GetFileInformationByHandle`.
2. **Fail-Closed Reparse-Point Rejection:**
   - Whenever `FILE_ATTRIBUTE_REPARSE_POINT` (`0x0400`) is set on any traversed component or leaf file:
     - `IO_REPARSE_TAG_SYMLINK` (`0xA000_000C`), `IO_REPARSE_TAG_MOUNT_POINT` (`0xA000_0003`, NTFS junction / volume mount point), `IO_REPARSE_TAG_APPEXECLINK`, and **every unknown/unrecognized reparse tag** → **ALWAYS reject fail-closed** (`SafetyBlockReason::SymlinkOrReparsePoint`).
     - Cloud Files placeholders (`IO_REPARSE_TAG_CLOUD*`, `0x9000_001A`..`0x9000_F01A`) with `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS` (`0x0040_0000`) or `FILE_ATTRIBUTE_OFFLINE` (`0x1000`) → **reject by default** (`SafetyBlockReason::CloudPlaceholderDehydrated`) unless explicitly hydrated and allowed by user settings.
3. **Handle Identity Verification:** Record `(dwVolumeSerialNumber, nFileIndexHigh, nFileIndexLow)` via `GetFileInformationByHandle` on every opened file handle and re-verify before and after reads, copies, and mutations.
4. **Strict Handle-Based Same-Volume Rename & Deletion (No Pathname Fallbacks):**
   - Open the file handle with `DELETE | SYNCHRONIZE | FILE_FLAG_OPEN_REPARSE_POINT` (and no write/delete sharing during critical sections), verify its file index against the recorded identity, and execute **`SetFileInformationByHandle(handle, FileRenameInfoEx, ...)`** with `RootDirectory = pinned_dest_dir_handle` and **`FILE_RENAME_FLAG_REPLACE_IF_EXISTS` explicitly unset (0)** so the kernel atomically rejects collisions without replacing any existing file.
   - **No Pathname `MoveFileExW` Fallback:** If a non-NTFS volume rejects handle-based `FileRenameInfoEx` (`ERROR_INVALID_FUNCTION` / `ERROR_NOT_SUPPORTED`), **fail closed with `AppError::UnsupportedFilesystem`** rather than falling back to pathname-based `MoveFileExW` (which reintroduces path-substitution TOCTOU windows).
   - **Handle-Based Cross-Volume Source Unlink:** For the final source-removal step of a verified cross-volume move on Windows, delete the already-open, exclusively verified `src_handle` directly via **`SetFileInformationByHandle(src_handle, FileDispositionInfoEx, FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS)`** (falling back to `FileDispositionInfo` on older NTFS builds), eliminating leaf-name swap races on Windows.

---

### Invariant 5: In-Flight & Partial Download Guard (`StabilityTracker`)

Never inspect or move files actively being written by a browser, torrent client, editor, or archive extractor (`crates/filesmate-core/src/watcher/settle.rs`).

1. **Blocked In-Flight / Lock Extensions & Patterns (case-insensitive):**
   - Browser/downloader partials: `.crdownload`, `.part`, `.tmp`, `.temp`, `.partial`, `.download`, `.opdownload`, `.filepart`, `.aria2`, `.!ut`, `.!qb`, `.bc!`.
   - Sync/Office temporary locks: `~$*` (Microsoft Office), `.~lock.*#` (LibreOffice), `.syncthing.*.tmp`.
2. **Zero-Byte Newly Created Guard:**
   - If `file_size == 0` and `(now - mtime) < 60 seconds` → skip with `ZeroByteNewFile`.
   - Persistent 0-byte files (`age >= 60s`) are never auto-moved; they route to `HoldForReview`.
3. **Write-Lock Probe (via pinned parent handle):**
   - **Windows:** Open with `GENERIC_READ` and `FILE_SHARE_READ` only (deliberately omitting `FILE_SHARE_WRITE` and `FILE_SHARE_DELETE`). `ERROR_SHARING_VIOLATION` (32) or `ERROR_LOCK_VIOLATION` (33) → defer (`FileLockedOrUnsettled`).
   - **Linux:** Open via `openat(..., O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)` + non-blocking advisory `flock(LOCK_SH | LOCK_NB)`; because Linux browsers rarely hold `flock`, the settle window below is authoritative.
4. **Unified Mandatory Settle Window (`settle_ms = 2000`):**
   - `StabilityTracker` tracks `FileObservation { identity, size, mtime_ns, first_seen, stable_since }`.
   - Any change in `(identity, size, mtime_ns)` resets `stable_since = Instant::now()`.
   - A file is eligible for Stage 0 extraction **only after** `stable_since.elapsed() >= settle_ms` (unified default **`2_000 ms` (2.0 s)**, configurable `1_000..10_000 ms`) across at least **two independent no-follow metadata probes**.
   - **Final Pre-Move Check:** Immediately before writing `status = 'in_progress'`, verify open-handle `(identity, size, mtime_ns)` matches the Stage 0 snapshot; if modified, abort (`FileLockedOrUnsettled`) and re-queue.

---

### Invariant 6: Cross-OS Filename & Path Sanitization

All AI-generated or template-generated destination filenames pass through `sanitize_filename()` and `validate_dest_path()` (`crates/filesmate-core/src/safety/sanitize.rs`) so every filename is guaranteed portable across **both Windows and Linux**.

```rust
// crates/filesmate-core/src/safety/sanitize.rs

pub const MAX_FILENAME_BYTES: usize = 180;          // leaves headroom for " (999)" + temp suffix
pub const MAX_EXTENSION_BYTES: usize = 32;          // prevents pathological fake extensions from starving stem
pub const MAX_WINDOWS_PATH_UTF16: usize = 240;      // safe margin under Win32 MAX_PATH (260)
pub const MAX_LINUX_PATH_BYTES: usize = 4_000;      // safe margin under PATH_MAX (4096)

const WINDOWS_RESERVED_STEMS: &[&str] = &[
    "CON", "PRN", "AUX", "NUL",
    "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9",
    "COM¹", "COM²", "COM³",
    "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    "LPT¹", "LPT²", "LPT³",
];
```

**Deterministic Sanitization Pipeline (exact order):**

1. **UTF-8 Validation:** Reject non-UTF-8 Linux `OsStr` names upfront with `SafetyBlockReason::InvalidUtf8Filename` (never panic or lossy-mangle).
2. **Extension Preservation & Oversized-Extension Clamping:** Extract and freeze the original file extension (preserving recognized compound extensions like `.tar.gz`, `.tar.xz`, `.tar.zst`, `.tar.bz2`). AI suggestions may **only** propose the stem — FilesMate never alters a valid file extension. If the candidate extension exceeds `MAX_EXTENSION_BYTES` (`32` UTF-8 bytes) or contains whitespace/control chars, treat it as stem text rather than letting an oversized pseudo-extension starve the stem budget.
3. **Unicode NFC Normalization:** Apply `unicode_normalization::UnicodeNormalization::nfc()`.
4. **Control & BiDi Stripping:** Remove ASCII/Unicode control characters (`U+0000..=U+001F`, `U+007F..=U+009F`) and Bidirectional override characters (`U+202A..=U+202E`, `U+2066..=U+2069`, `U+200E`, `U+200F` — blocks Right-to-Left Override extension spoofing).
5. **Forbidden Character Replacement:** Replace `< > : " / \ | ? *` with `-` (for `:` inside dates/times) or `_`, then collapse consecutive spaces/underscores/hyphens cleanly.
6. **Edge-Hazard Trimming & Reserved-Name Pass:**
   - Trim leading/trailing whitespace, strip leading dots `.` (prevents turning a visible file into a hidden dotfile), and strip trailing dots `.` and spaces from stem and extension.
   - Check `stem` (and the substring before any first `.` inside `stem`, e.g. `CON.backup.pdf`, `COM¹.txt`) case-insensitively against `WINDOWS_RESERVED_STEMS` (including Unicode superscripts `COM¹`–`COM³`, `LPT¹`–`LPT³`). If matched, prefix stem with `_` (e.g., `CON.pdf` → `_CON.pdf`, `COM².txt` → `_COM².txt`).
   - If empty, fall back to `"Untitled"`.
7. **Byte-Length Cap (`<= 180` UTF-8 bytes) & Full Destination Path Cap:**
   - If `stem.len() + ext_with_dot.len() > 180`, truncate `stem` on a valid UTF-8 char boundary.
   - Verify full destination path fits within `<= 240` UTF-16 code units on Windows and `<= 4_000` bytes on Linux, progressively trimming `stem` down to a minimum of `16` bytes if needed; if the parent path alone makes the limit impossible, fail with `SafetyBlockReason::PathTooLong`.
8. **Mandatory Post-Truncation Re-Validation (Critical):**
   - **After** byte truncation, full-path truncation, AND any collision-suffix adjustment (`" (2)"`), **re-run Step 6** (re-strip trailing dots/spaces, re-strip leading dots, re-check empty stem, and **re-validate `WINDOWS_RESERVED_STEMS`**) so truncation (e.g. `"CONSOLIDATION"` → `"CON"`) can never manufacture a reserved Windows device name or trailing-dot hazard.

---

### Invariant 7: Fail-Closed No-Clobber Collision & Cross-Volume Move Protocol

#### 7.1 Deterministic Never-Overwrite Collision Resolution (Fail Closed)

FilesMate **never** overwrites an existing file at `dest_path`.

- Probe candidate `stem.ext`. On collision, advance deterministically to `stem (2).ext`, `stem (3).ext`, …, up to `stem (999).ext` (re-running post-truncation re-validation whenever the suffix pushes the name past length limits).
- **Write-Ahead Rule on Every Collision Retry:** Before every OS rename attempt — **including every collision-suffix retry (`name (2).ext` → `name (3).ext`)** — update `journal_ops.dest_path` to the exact next candidate and commit SQLite WAL (`synchronous = FULL`) **before** executing the OS syscall.
- **OS-Atomic No-Clobber Syscalls (Never Raw `std::fs::rename`!):**
  - **Linux:** `renameat2(src_dirfd, src_name, dst_dirfd, dst_name, RENAME_NOREPLACE)`.
    - `EEXIST` → persist bumped `dest_path` in SQLite, retry up to 16 races.
    - `EXDEV` → enter Cross-Volume Verified Move Protocol (§7.2).
    - **`EINVAL` / `ENOSYS` / `EOPNOTSUPP` → FAIL CLOSED with `AppError::UnsupportedFilesystem`!**
  - **Windows:** Handle-based `SetFileInformationByHandle(handle, FileRenameInfoEx, ...)` with `FILE_RENAME_FLAG_REPLACE_IF_EXISTS` unset (no pathname `MoveFileExW` fallback).
    - `ERROR_ALREADY_EXISTS` / `ERROR_FILE_EXISTS` → persist bumped `dest_path` in SQLite, retry.
    - `ERROR_NOT_SAME_DEVICE` → enter Cross-Volume Verified Move Protocol (§7.2).
    - `ERROR_INVALID_FUNCTION` / `ERROR_NOT_SUPPORTED` (unsupported no-clobber or handle-rename semantics) → **FAIL CLOSED with `AppError::UnsupportedFilesystem`**.

> [!IMPORTANT]
> **Hard-Link Fallback Strictly Banned:** FilesMate does **NOT** fall back to `link(src, dest)` + `unlink(src)` when a filesystem lacks `RENAME_NOREPLACE`. Hard-link fallbacks introduce an unrecoverable crash window with duplicate directory entries and behave inconsistently across FUSE/network mounts. Any filesystem lacking atomic no-clobber rename fails closed cleanly with `AppError::UnsupportedFilesystem` and leaves the source file untouched.

#### 7.2 Cross-Volume (`EXDEV` / `ERROR_NOT_SAME_DEVICE`) Verified Move Protocol

When source and destination reside on different volumes/filesystems (e.g., `C:\Users\me\Downloads` → `D:\Archive` or `/home` → `/mnt/data`):

```mermaid
sequenceDiagram
    participant J as MoveJournal (SQLite WAL)
    participant S as Pinned Source Handle & Dir
    participant D as Pinned Dest Dir & Staging

    S->>S: 1. Open source via pinned src_dir handle (keep src_handle open; Windows: GENERIC_READ | DELETE, FILE_SHARE_READ)
    S->>S: 2. Capture (source_identity, size, mtime, source_blake3) from src_handle
    S->>D: 3. Check NTFS ADS (handle-based GetFileInformationByHandleEx/FileStreamInfo) & Linux flistxattr (hold if metadata loss)
    J->>J: 4. WAL commit: status='in_progress', is_cross_device=1, source_identity, source_blake3, staging_path=.filesmate-stage-{op_id}
    S->>D: 5. Create staging file (Linux: O_RDWR|O_CREAT|O_EXCL|O_NOFOLLOW|O_CLOEXEC / Windows: CREATE_NEW with GENERIC_READ|GENERIC_WRITE|DELETE) in pinned dest_dir; record staging_identity to WAL immediately
    S->>D: 6. Stream copy from src_handle -> staging_handle; apply preserved timestamps & permissions to staging_handle
    D->>D: 7. staging_handle.sync_all() (AFTER metadata update)
    D->>D: 8. Seek(0) & re-read staging_handle (assert identity == staging_identity, verify_blake3 == source_blake3, size matches)
    J->>J: 9. WAL commit candidate dest_path before each no-clobber publish attempt
    D->>D: 10. Atomic handle-based no-clobber rename(staging_handle/pinned_dir -> dest_path) [fail closed if unsupported]
    D->>D: 11. fsync(pinned dest_dir); open dest_path via pinned dest_dir & assert dest_identity == staging_identity
    J->>J: 12. WAL commit: staging_committed=1, dest_path, dest_identity (= staging_identity)
    S->>S: 13. Final Source Verification & Fail-Closed Retirement:
    Note over S,J: Windows: verify src_handle identity + BLAKE3 == source_blake3 -> FileDispositionInfoEx on src_handle<br/>Linux: WAL commit retire_path=.filesmate-retire-{op_id}.d/payload -> mkdirat(0o700) + verify st_uid==geteuid() & mode==0o700 (fail closed if unenforceable!) -> renameat2(src_name -> retire_dir/payload, RENAME_NOREPLACE) -> verify retired_fd identity + st_nlink==1 + BLAKE3 == source_blake3 + dir still 0o700
    alt Source modified, replaced, or retire namespace unprotected
        J->>J: 14a. DO NOT UNLINK! (Linux: restore payload -> src_name via RENAME_NOREPLACE if free) Preserve all files -> status='needs_manual_review'
    else Verified source retired cleanly inside protected namespace
        S->>S: 14b. Windows: FileDispositionInfoEx / Linux: unlinkat(retire_dir, payload) + rmdir(.filesmate-retire-{op_id}.d) + fsync(src_dir)
        J->>J: 15. WAL commit: status='committed', committed_at=now
    end
```

**Explicit Cross-Volume Extended Metadata Policy (NTFS ADS & Linux `xattr`):**
- Standard permissions and timestamps (`mtime`, POSIX mode bits / Windows basic attributes) are always applied to the staging file **before** calling `sync_all()`.
- **Windows NTFS Alternate Data Streams (ADS):** Enumerate streams strictly on the pinned open `src_handle` using **`GetFileInformationByHandleEx(src_handle, FileStreamInfo, ...)`** (NEVER pathname-based `FindFirstStreamW`). `Zone.Identifier` is safely captured in `DecisionTrace` / `index.db` and is non-blocking. If any **non-`Zone.Identifier` ADS** exists and the destination volume cannot preserve ADS (or stream inspection fails), FilesMate fails closed — it logs `SafetyWarning::MetadataLossRiskCrossVolume` and holds the op for manual review (`needs_manual_review` / `HoldForReview`).
- **Linux Extended Attributes (`xattr`):** Inspect `flistxattr(src_fd)`. Download-origin attributes (`user.xdg.origin.url`, `user.xdg.referrer.url`) are copied best-effort (non-blocking if destination FS omits xattrs because origin is already recorded). If any **other `user.*` or critical `security.*` xattr** exists and cannot be preserved on the destination filesystem, FilesMate warns and holds the op for manual review rather than silently stripping extended metadata.

**Durability Boundary Note:**
- Calling `sync_all()` after metadata application, re-reading the staging file to verify `BLAKE3`, and calling `fsync` on the destination directory provide **OS-level crash durability** and catch userspace/page-cache/partial-write anomalies. As with all user-space software, durability remains bounded by the underlying OS filesystem and storage hardware write-barrier semantics (it cannot defeat drive firmware that falsely acknowledges flush barriers while losing volatile cache on sudden power cut).

---

## 3. SQLite WAL `MoveJournal` Architecture (`crates/filesmate-core/src/journal/`)

All safety-critical move, directory-creation, recovery, and undo state lives in `<AppPaths::data_dir>/journal.db` — strictly isolated from the rebuildable search database `index.db`.

- **Mandatory SQLite Baseline:** **`rusqlite >= 0.39`** compiled with **`bundled`** SQLite **`>= 3.51.3`** (mandated to avoid the SQLite WAL-reset corruption bug, which affects versions `<= 3.51.2` including `3.49.1`).

### 3.1 Mandatory Connection Pragmas

Executed on every `journal.db` connection open:

```sql
PRAGMA journal_mode = WAL;
PRAGMA synchronous = FULL;     -- Guarantees committed WAL frames flush prior to OS mutation
PRAGMA foreign_keys = ON;
PRAGMA busy_timeout = 5000;
PRAGMA temp_store = MEMORY;
```

### 3.2 Complete SQLite Schema (`batches`, `entries`, `journal_ops`, `created_dirs`, `trash_audit_log`)

```sql
-- 1. Organization Batches (groups moves from one watcher burst, manual run, rule run, or PDF split)
CREATE TABLE IF NOT EXISTS batches (
    batch_id        TEXT PRIMARY KEY,          -- UUIDv7 (time-sortable)
    trigger_source  TEXT NOT NULL CHECK (trigger_source IN (
                        'watcher', 'manual_organize', 'rule_run', 'duplicate_cleanup', 'review_approve', 'pdf_split'
                    )),
    watched_root    TEXT NOT NULL,
    status          TEXT NOT NULL CHECK (status IN (
                        'planning', 'executing', 'completed', 'partially_failed',
                        'needs_manual_review', 'undone', 'partially_undone'
                    )),
    total_ops       INTEGER NOT NULL DEFAULT 0,
    committed_ops   INTEGER NOT NULL DEFAULT 0,
    failed_ops      INTEGER NOT NULL DEFAULT 0,
    review_ops      INTEGER NOT NULL DEFAULT 0,
    summary_json    TEXT NOT NULL DEFAULT '{}',
    created_at      TEXT NOT NULL,             -- RFC 3339 UTC
    completed_at    TEXT,
    undone_at       TEXT
);

CREATE INDEX IF NOT EXISTS idx_batches_created_at ON batches(created_at DESC);

-- 2. Logical Entries (records every evaluated file: auto-applied, held for review, untouched, or blocked)
CREATE TABLE IF NOT EXISTS entries (
    entry_id           TEXT PRIMARY KEY,       -- UUIDv7
    batch_id           TEXT NOT NULL REFERENCES batches(batch_id) ON DELETE CASCADE,
    original_path      TEXT NOT NULL,
    proposed_dest_path TEXT,
    category           TEXT NOT NULL,          -- FileCategory snake_case
    confidence         REAL NOT NULL,          -- [0.0, 1.0]
    routing_decision   TEXT NOT NULL CHECK (routing_decision IN (
                           'auto_apply', 'hold_for_review', 'leave_untouched', 'blocked_safety'
                       )),
    safety_block_json  TEXT,                   -- serialized SafetyBlockReason if blocked_safety
    proposal_json      TEXT NOT NULL,          -- serialized Proposal (camelCase JSON)
    reason_json        TEXT NOT NULL,          -- serialized DecisionTrace ("Why This Name?")
    created_at         TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_entries_batch ON entries(batch_id);
CREATE INDEX IF NOT EXISTS idx_entries_routing ON entries(routing_decision, created_at DESC);

-- 3. Physical Filesystem Operations (Strict Write-Ahead Journal for Crash Recovery & Undo)
CREATE TABLE IF NOT EXISTS journal_ops (
    op_id                   TEXT PRIMARY KEY,      -- UUIDv7 (OperationId)
    batch_id                TEXT NOT NULL REFERENCES batches(batch_id) ON DELETE CASCADE,
    entry_id                TEXT REFERENCES entries(entry_id) ON DELETE SET NULL,
    seq_no                  INTEGER NOT NULL,      -- strict execution order within batch (1, 2, 3...)
    op_kind                 TEXT NOT NULL CHECK (op_kind IN (
                                'move_rename', 'create_output', 'mkdir_created'
                            )),
    status                  TEXT NOT NULL CHECK (status IN (
                                'planned', 'in_progress', 'committed', 'undo_in_progress',
                                'undone', 'failed', 'needs_manual_review', 'undo_failed'
                            )),
    source_path             TEXT NOT NULL,         -- "" for mkdir_created; original path for move_rename / create_output
    dest_path               TEXT NOT NULL,         -- persisted write-ahead BEFORE every move & collision retry
    restored_path           TEXT,                  -- persisted write-ahead BEFORE every undo move
    staging_path            TEXT,                  -- strictly <dest_dir>/.filesmate-stage-<op_id> during cross-volume move/output
    retire_path             TEXT,                  -- Linux cross-volume fail-closed retire path: <src_dir>/.filesmate-retire-<op_id>.d/payload (or <dest_dir> on undo)
    staging_identity        TEXT,                  -- OS handle identity of staging file recorded immediately on create
    staging_committed       INTEGER NOT NULL DEFAULT 0 CHECK (staging_committed IN (0, 1)),
    undo_staging_committed  INTEGER NOT NULL DEFAULT 0 CHECK (undo_staging_committed IN (0, 1)),
    mkdir_owned_verified    INTEGER NOT NULL DEFAULT 0 CHECK (mkdir_owned_verified IN (0, 1)),
    source_blake3           TEXT,                  -- 64 lowercase hex BLAKE3; NULL allowed ONLY while status='planned' or op_kind='mkdir_created'
    undo_expected_blake3    TEXT,                  -- 64 lowercase hex BLAKE3 persisted BEFORE undo (source_blake3 OR user-approved modified digest)
    source_identity         TEXT,                  -- "<dev>:<ino>" (Linux) or "<vol>:<hi>:<lo>" (Windows)
    dest_identity           TEXT,                  -- "<dev>:<ino>" (Linux) or "<vol>:<hi>:<lo>" (Windows)
    restored_identity       TEXT,                  -- "<dev>:<ino>" (Linux) or "<vol>:<hi>:<lo>" (Windows) captured on Undo publish
    file_size               INTEGER,               -- bytes prior to move / output size
    file_mtime              INTEGER,               -- nanoseconds since UNIX_EPOCH
    is_cross_device         INTEGER NOT NULL DEFAULT 0 CHECK (is_cross_device IN (0, 1)),
    proposal_json           TEXT NOT NULL,         -- immutable snapshot of Proposal
    reason_json             TEXT NOT NULL,         -- immutable snapshot of DecisionTrace
    conflict_reason         TEXT,                  -- populated for needs_manual_review / undo_failed diagnostics
    error_code              TEXT,
    error_message           TEXT,
    created_at              TEXT NOT NULL,
    started_at              TEXT,
    committed_at            TEXT,
    undone_at               TEXT,
    UNIQUE(batch_id, seq_no),
    -- Strict lowercase 64-hex validation whenever a digest is present (rejects non-hex characters!)
    CHECK (source_blake3 IS NULL OR (length(source_blake3) = 64 AND source_blake3 NOT GLOB '*[^0-9a-f]*')),
    CHECK (undo_expected_blake3 IS NULL OR (length(undo_expected_blake3) = 64 AND undo_expected_blake3 NOT GLOB '*[^0-9a-f]*')),
    -- Active/committed/undone move_rename MUST carry valid source_blake3 and non-empty source_identity
    CHECK (
        op_kind != 'move_rename'
        OR status IN ('planned', 'failed')
        OR (source_blake3 IS NOT NULL AND source_identity IS NOT NULL AND length(source_identity) > 0)
    ),
    -- Committed/undoing/undone move_rename MUST carry non-empty dest_identity
    CHECK (
        op_kind != 'move_rename'
        OR status NOT IN ('committed', 'undo_in_progress', 'undone', 'undo_failed')
        OR (dest_identity IS NOT NULL AND length(dest_identity) > 0)
    ),
    -- Active undo_in_progress MUST persist write-ahead restored_path (and undo_expected_blake3 for move_rename)
    CHECK (
        status != 'undo_in_progress'
        OR op_kind != 'move_rename'
        OR (restored_path IS NOT NULL AND length(restored_path) > 0 AND undo_expected_blake3 IS NOT NULL)
    )
);

CREATE INDEX IF NOT EXISTS idx_journal_ops_status ON journal_ops(status);
CREATE INDEX IF NOT EXISTS idx_journal_ops_batch_seq ON journal_ops(batch_id, seq_no DESC);
CREATE INDEX IF NOT EXISTS idx_journal_ops_dest_path ON journal_ops(dest_path);
CREATE INDEX IF NOT EXISTS idx_journal_ops_blake3 ON journal_ops(source_blake3);

-- 4. FilesMate-Created Directories Ledger (O(1) authoritative ownership check for Undo dir cleanup)
CREATE TABLE IF NOT EXISTS created_dirs (
    dir_path             TEXT PRIMARY KEY,
    batch_id             TEXT NOT NULL REFERENCES batches(batch_id) ON DELETE CASCADE,
    op_id                TEXT NOT NULL UNIQUE REFERENCES journal_ops(op_id) ON DELETE CASCADE,
    dir_identity         TEXT NOT NULL CHECK (length(dir_identity) > 0), -- captured immediately after FilesMate's own mkdirat/CreateDirectoryW
    created_by_filesmate INTEGER NOT NULL DEFAULT 1 CHECK (created_by_filesmate = 1),
    status               TEXT NOT NULL CHECK (status IN ('active', 'removed')),
    created_at           TEXT NOT NULL,
    removed_at           TEXT
);

CREATE INDEX IF NOT EXISTS idx_created_dirs_batch ON created_dirs(batch_id);

-- 5. Explicit User-Confirmed Clean Up Trash Audit Log (non-journal_ops OS Trash history)
CREATE TABLE IF NOT EXISTS trash_audit_log (
    trash_id        TEXT PRIMARY KEY,          -- UUIDv7
    original_path   TEXT NOT NULL,
    blake3_hex      TEXT NOT NULL CHECK (length(blake3_hex) = 64 AND blake3_hex NOT GLOB '*[^0-9a-f]*'),
    file_size       INTEGER NOT NULL,
    cleanup_reason  TEXT NOT NULL,             -- e.g. 'used_installer', 'user_selected_duplicate', 'stale_large_file'
    trashed_at      TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_trash_audit_trashed_at ON trash_audit_log(trashed_at DESC);
```

### 3.3 `journal_ops` Status State Machine & Write-Ahead Rules

```mermaid
stateDiagram-v2
    [*] --> planned: Batch planned & inserted (source_blake3/identity may be NULL until pre-flight)
    planned --> in_progress: Pre-flight passes + 64-hex source_blake3 & source_identity persisted (WAL commit BEFORE syscall)
    planned --> failed: Pre-flight safety/settle/unsupported-FS refusal
    in_progress --> committed: Atomic no-clobber rename or verified EXDEV move succeeded (dest_identity persisted)
    in_progress --> failed: Pre-commit I/O error OR Case 2 crash rollback
    in_progress --> needs_manual_review: Concurrent source edit, hash mismatch, Case 3b, or ambiguous crash
    committed --> undo_in_progress: Write-ahead restored_path + undo_expected_blake3 committed BEFORE any Undo FS mutation
    undo_in_progress --> undone: Verified reverse move (restored_identity persisted) or safe empty-dir removal succeeded
    undo_in_progress --> undo_failed: Pre-mutation Undo I/O refusal or verified pre-commit crash interruption
    undo_in_progress --> needs_manual_review: Ambiguous or hash-mismatched Undo crash recovery
    undo_failed --> undo_in_progress: User retries Undo after resolving issue
```

**Strict Write-Ahead Invariants:**
1. Every directory that does not yet exist is planned as an `op_kind = 'mkdir_created'` row with a strictly lower `seq_no` than the `move_rename` or `create_output` rows targeting it (topological order: parent dir → child dir → files). Only **after** FilesMate's own `mkdirat`/`CreateDirectoryW` succeeds (not `EEXIST`!) does FilesMate capture `dir_identity`, set `mkdir_owned_verified = 1`, and insert the `created_dirs` row.
2. `planned` rows are inserted first; before transitioning any `move_rename` row from `planned` → `in_progress`, FilesMate MUST compute and persist its valid lowercase 64-hex `source_blake3` and non-empty `source_identity` and commit to SQLite (`synchronous = FULL`) **before** executing any OS mutation.
3. **Write-Ahead on Collision Retries:** Whenever an atomic no-clobber rename hits `EEXIST`/`ERROR_ALREADY_EXISTS`, FilesMate MUST persist the next candidate `dest_path` (`name (2).ext` → `name (3).ext`) to SQLite WAL **before** invoking the next OS rename syscall.
4. **Write-Ahead on Undo:** Before recreating any missing parent directory or executing any reverse move (or collision retry during `RestoreWithSuffix`), FilesMate MUST persist `restored_path`, `undo_expected_blake3` (`source_blake3`, or the user-approved `actual_blake3` when `allow_modified = true`), reset `undo_staging_committed = 0`, and transition `status = 'undo_in_progress'` in SQLite WAL **before** touching the filesystem.

---

## 4. Crash Recovery Protocol (`crates/filesmate-core/src/journal/recovery.rs`)

When `FilesMateCore::open()` starts — strictly before starting watchers or accepting UI commands — `recovery::reconcile_unfinished_ops(&conn)` runs under an exclusive recovery lock. All filesystem probes and mutations during recovery use **handle-relative traversal** (§2 Invariant 4).

```sql
SELECT * FROM journal_ops
WHERE status IN ('in_progress', 'undo_in_progress')
ORDER BY created_at ASC, seq_no ASC;
```

**Strict Ownership-Verified Staging Cleanup Guard:** Recovery may unlink `staging_path` **ONLY** when ALL of the following hold:
1. Its basename strictly matches `.filesmate-stage-<op_id>` and resides directly inside the pinned destination (or restore) directory handle;
2. It is a regular non-reparse file opened via no-follow/no-reparse handle; AND
3. `staging_identity` is recorded (`NOT NULL`) in `journal_ops` AND strictly equals the open handle's OS identity.
If `staging_identity` is `NULL` or mismatches the open handle, recovery **NEVER unlinks the file** — it preserves the artifact and transitions the op to `needs_manual_review`.

### 4.1 Forward `in_progress` Operations

#### Case A: `op_kind == 'mkdir_created'` (Zero Unproven Adoption)
- Open via pinned parent handle without following symlinks/reparse points.
- **If `dest_path` exists as a real directory:**
  - Commit **ONLY** if `mkdir_owned_verified == 1` AND a matching `created_dirs` row exists whose `dir_identity` equals the open directory handle's identity → mark `status = 'committed'`.
  - If `mkdir_owned_verified == 0` (crash occurred around `mkdir` before ownership was proven, so `dest_path` might have pre-existed independently): **DO NOT adopt `dest_path` into `created_dirs`!** Mark `status = 'needs_manual_review'` (`conflict_reason = 'recovery_unproven_dir_ownership'`) so future Undo can **never** delete an unrelated directory.
- **If `dest_path` does not exist:** Mark `status = 'failed'`, `error_code = 'CRASH_BEFORE_DIR_CREATE'`.

#### Case B: `op_kind == 'create_output'` (e.g., PDF Split Outputs — Zero Unproven Adoption)
- Never touch or delete `source_path` (the original input PDF).
- **If `dest_path` exists:**
  - Commit **ONLY** if `staging_committed == 1` AND `dest_identity` matches the open handle AND `source_blake3` is present and matches `BLAKE3(dest_path)` → clean identity-verified `.filesmate-stage-<op_id>` if present and mark `committed`.
  - If `staging_committed == 0` (even if hashes match — `dest_path` could be an independent user file!), OR `dest_identity` / `BLAKE3` mismatches → **DO NOT adopt `dest_path`!** Preserve `dest_path` and staging artifacts intact and mark **`needs_manual_review`** (`conflict_reason = 'recovery_unproven_output_ownership'`).
- **If `dest_path` is absent:** Clean identity-verified `.filesmate-stage-<op_id>` if present and mark `failed` (`CRASH_BEFORE_OUTPUT_COMMIT`).

#### Case C: `op_kind == 'move_rename'` (Conservative 4-Case Truth Table)

Probe `source_path` and `dest_path` via pinned parent directory handles (never following symlinks/reparse points):

| Case | `src_exists` | `dest_exists` | Exact Diagnosis & Verification | Exact Recovery Action | Final Op Status |
| :---: | :---: | :---: | :--- | :--- | :---: |
| **1** | `false` | `true` | Move may have completed before crash, or an unrelated file occupies `dest`. Compute `BLAKE3(dest)` and open-handle `actual_dest_identity` from pinned open handle. Also probe `retire_path` if recorded (Linux cross-volume). | **Mandatory Pre-Recorded Identity Proof:**<br>• **Same-volume (`is_cross_device == 0`):** Commit **ONLY** if `actual_dest_identity == source_identity` (atomic rename preserves inode/file-index) **AND** `BLAKE3(dest) == source_blake3`.<br>• **Cross-volume (`is_cross_device == 1`):** Commit **ONLY** if `staging_committed == 1` **AND** `actual_dest_identity == dest_identity` (bound from `staging_identity`) **AND** `BLAKE3(dest) == source_blake3` (and if `retire_path` still exists, complete retirement **ONLY** if ALL FOUR Linux retirement checks pass: parent `retire_dirfd` is `0o700` owned by `geteuid()`, `retired_fd` identity == `source_identity`, **`st_nlink == 1`**, and `BLAKE3(retired_fd) == source_blake3`; otherwise restore/preserve → `needs_manual_review`).<br>• **Any other case** (`is_cross_device == 1 && staging_committed == 0`, missing/mismatched identity, unprotected retire dir, `st_nlink != 1`, or hash mismatch): **NEVER adopt `dest` or unlink `retire_path`!** Preserve `dest`, `retire_path`, and staging artifacts; set `conflict_reason = 'recovery_unproven_dest_identity_or_hash'`. | `committed` (identity + hash proven) **or** `needs_manual_review` |
| **2** | `true` | `false` | Crash occurred prior to final rename/publish. Source is still present. | Clean `staging_path` **ONLY** if it passes the strict ownership-verified staging guard (`staging_identity` matches). Leave `source_path` untouched. | `failed` (`CRASH_BEFORE_COMMIT`) **or** `needs_manual_review` (unverified staging) |
| **3a** | `true` | `true` | **`staging_committed == 1`** (FilesMate proved it atomically published `dest` and bound `dest_identity == staging_identity` before crashing prior to retiring `source`). | Verify **all four** via pinned handles: (1) `dest` identity == recorded `dest_identity`, (2) `BLAKE3(dest) == source_blake3`, (3) `source` identity == recorded `source_identity`, (4) `BLAKE3(source) == source_blake3`. **Only if all 4 pass:** retire `source` via the complete fail-closed OS protocol (§2 Invariant 4: Windows `FileDispositionInfoEx` / Linux `0o700` owner-verified `retire_dirfd` + `RENAME_NOREPLACE` + `st_nlink == 1` + identity + `BLAKE3` check before unlink), `fsync(src_dir)`, clean identity-verified `.filesmate-stage-<op_id>` → commit. If **any** check fails (including unenforceable `0o700` or `st_nlink != 1`): preserve all files & staging artifacts. | `committed` (all checks pass) **or** `needs_manual_review` (any failure) |
| **3b** | `true` | `true` | **`staging_committed == 0`** (regardless of whether `BLAKE3(dest) == source_blake3`!). `dest` could be an independent user file with identical content. | **NEVER unlink `source`!** Preserve **both** `source` and `dest` **and** all staging artifacts; set `conflict_reason = 'recovery_both_exist_uncommitted'`. | **`needs_manual_review`** |
| **4** | `false` | `false` | Neither `source` nor `dest` exists (external removal, or Linux crash after moving `source` to `retire_path`). | **NEVER attempt a cross-volume rename during startup recovery.** Preserve `retire_path` and any staging artifacts intact; record `conflict_reason = 'recovery_missing_src_and_dest'` for guided manual inspection. | **`needs_manual_review`** |

### 4.2 Interrupted `undo_in_progress` Operations (Symmetric Reverse Recovery)

When an Undo operation is interrupted mid-flight (`status = 'undo_in_progress'`), recovery probes `dest_path` (pre-undo location), `restored_path` (persisted write-ahead restore target), and `retire_path` (if recorded) via pinned parent handles, comparing against **`undo_expected_blake3`** (which equals `source_blake3` for conservative undos OR the user-approved pre-undo digest when `allow_modified = true`), and **never** performs a cross-volume rename during recovery:

- **For `op_kind == 'mkdir_created'`:**
  - If directory no longer exists → mark `undone` and update `created_dirs.status = 'removed'`.
  - If directory still exists → revert op to `committed` (do not delete directories automatically during startup recovery).
- **For `op_kind == 'move_rename'`:**
  1. **`dest_path` absent, `restored_path` present (Mandatory Pre-Recorded Identity Proof):**
     - **Same-volume undo (`is_cross_device == 0`):** Mark **`undone`** **ONLY** if `restored_path`'s open-handle identity equals recorded **`dest_identity`** (preserved by atomic rename) **AND** `BLAKE3(restored_path) == undo_expected_blake3` (then persist `restored_identity` and clean identity-verified `.filesmate-stage-<op_id>` if present).
     - **Cross-volume undo (`is_cross_device == 1`):** Mark **`undone`** **ONLY** if **`undo_staging_committed == 1`** **AND** `restored_path`'s open-handle identity equals recorded **`restored_identity`** (bound from `staging_identity`) **AND** `BLAKE3(restored_path) == undo_expected_blake3` (and if `retire_path` still exists, complete retirement **ONLY** if ALL FOUR Linux retirement checks pass: parent `retire_dirfd` is `0o700` owned by `geteuid()`, `retired_fd` identity == `dest_identity`, **`st_nlink == 1`**, and `BLAKE3(retired_fd) == undo_expected_blake3`; otherwise restore/preserve → `needs_manual_review`).
     - **Any other case** (`restored_identity` absent on cross-volume undo, `undo_staging_committed == 0`, unprotected retire dir, `st_nlink != 1`, or identity/hash mismatch): **NEVER adopt `restored_path` or unlink `retire_path`!** Preserve file, `retire_path`, and staging artifacts and mark **`needs_manual_review`** (`conflict_reason = 'recovery_undo_unproven_restored_identity_or_hash'`).
  2. **`dest_path` present, `restored_path` absent:** Verify `dest` open-handle identity == `dest_identity` **AND** `BLAKE3(dest_path) == undo_expected_blake3`:
     - If **both match** → clean identity-verified `.filesmate-stage-<op_id>` (if staging guard passes) and mark **`undo_failed`** (`CRASH_BEFORE_UNDO_COMMIT`, safe for user to retry Undo).
     - If **hash or identity mismatches** (or staging identity cannot be verified) → preserve all files & staging artifacts and mark **`needs_manual_review`** (`conflict_reason = 'recovery_undo_dest_mismatch'`).
  3. **Both `dest_path` and `restored_path` present:** Require **`undo_staging_committed == 1`** AND verify **all four**: (1) `restored_path` identity == recorded `restored_identity`, (2) `BLAKE3(restored_path) == undo_expected_blake3`, (3) `dest_path` identity == recorded `dest_identity`, (4) `BLAKE3(dest_path) == undo_expected_blake3`. Only if all 4 pass → retire `dest_path` via the complete fail-closed OS protocol (§2 Invariant 4: Windows `FileDispositionInfoEx` / Linux `0o700` owner-verified `retire_dirfd` + `RENAME_NOREPLACE` + `st_nlink == 1` + identity + `BLAKE3` check before unlink), `fsync(dest_dir)`, mark **`undone`**. Otherwise (`undo_staging_committed == 0`, unenforceable `0o700`, `st_nlink != 1`, or any mismatch/ambiguity) → preserve **all** files & staging artifacts and mark **`needs_manual_review`**.
  4. **Neither present:** Preserve any `retire_path` and staging artifacts and mark **`needs_manual_review`**.
- **For `op_kind == 'create_output'`:** If output is absent → mark `undone`; if present and identity + hash match recorded output digest → mark `undo_failed` (safe retry); if hash/identity differs → preserve and mark **`needs_manual_review`**.

Finally, recalculate affected `batches.status` (`completed`, `partially_failed`, `needs_manual_review`, `undone`, or `partially_undone`) and return a `RecoveryReport` for logging and UI notification whenever any operation requires manual review.

---

## 5. Single-File & Full-Batch Undo Engine (`crates/filesmate-core/src/journal/undo.rs`)

FilesMate supports `undo_operation(op_id, options)` and `undo_batch(batch_id, options)`.

### 5.1 Reverse Topological Ordering

```sql
SELECT * FROM journal_ops
WHERE batch_id = ?1 AND status = 'committed'
ORDER BY seq_no DESC;
```

Because planning inserts `mkdir_created` ops (parent → child) **before** `move_rename` and `create_output` ops, `ORDER BY seq_no DESC` guarantees:
1. All `move_rename` and `create_output` ops are reversed first (emptying newly created category folders).
2. `mkdir_created` ops are evaluated last (deepest child directory → parent directory).

### 5.2 Conservative Pre-Flight Drift & Anti-Clobber Checks (`move_rename`)

Before restoring `dest_path` back to `source_path`, run all checks through **pinned parent directory handles**:

1. **Destination Presence & Type Check:**
   - Open `dest_path` via pinned parent handle (no-follow / fail-closed on reparse points).
   - Missing → record `UndoConflict::DestinationMissing` (do not mark `undone`).
   - Symlink or any Windows reparse point → record `UndoConflict::DestinationIsSymlinkOrReparse`.
   - Directory (file was replaced by a directory) → record `UndoConflict::DestinationReplacedByDirectory`.
2. **Mandatory Full BLAKE3 + Identity Drift Check (Never Skip Hashing!):**
   - Verify open-handle identity against recorded `dest_identity` **AND always stream-compute full `actual_blake3` from the open handle** and compare against `source_blake3`.
   - **Invariant:** FilesMate **never** skips BLAKE3 verification when `(size, mtime)` appear equal (timestamp granularity, `touch`, or in-place binary edits can preserve size and mtime while altering content).
   - If `actual_blake3 != source_blake3`:
     - Under default conservative policy (`allow_modified == false`) → **refuse silently moving**; record `UndoConflict::DestinationModified { expected_blake3, actual_blake3 }`.
     - Only under explicit user confirmation (`allow_modified == true`) → proceed, persist **`undo_expected_blake3 = actual_blake3`** write-ahead, and flag `was_modified_since_move = true` in `UndoReport`.
3. **Anti-Clobber Source Path Check (Critical):**
   - Probe `source_path` via pinned source parent handle (no-follow; if parent directory is missing, validate relative path containment beneath `watched_root` without creating any directories yet).
   - If `source_path` is occupied by **any file, symlink, reparse point, or directory**:
     - **NEVER overwrite `source_path`!**
     - Under default conservative policy (`SourceConflictPolicy::Skip`) → record `UndoConflict::SourceOccupied { existing_path }`.
     - Under explicit user opt-in (`SourceConflictPolicy::RestoreWithSuffix`) → compute non-colliding `original_stem (restored).ext` (through `sanitize_filename()` + post-truncation re-validation).
4. **Write-Ahead Transition BEFORE Any Filesystem Mutation:**
   - Persist `restored_path = target_restore_path`, `undo_expected_blake3 = expected_digest` (`source_blake3` or explicitly approved `actual_blake3`), `restored_identity = NULL`, reset `undo_staging_committed = 0`, and transition `status = 'undo_in_progress'` in SQLite (`synchronous = FULL`) **before recreating any missing parent directory or moving any file**.
5. **Recreate Missing Source Parent & Execute Reverse Move:**
   - Only **after** Step 4 commits: if `target_restore_path.parent()` does not exist, recreate the missing parent directory strictly inside `watched_root` via handle-relative traversal (`mkdirat`/`CreateDirectoryW`).
   - Execute `move_exec::move_no_clobber(dest_path, target_restore_path)` (persisting any suffix bump write-ahead before retry, using the same fail-closed handle-based no-clobber / verified cross-volume protocol with `undo_staging_committed = 1` and `restored_identity` recorded upon publish).
   - On completion, commit `status = 'undone'`, `restored_identity`, `undone_at = now`.

**Undo for `op_kind == 'create_output'` (e.g., PDF Splits):**
- Verify `dest_path` via pinned handle and check full `BLAKE3(dest_path)` against the recorded output digest; if missing → `DestinationMissing`; if modified by user → `DestinationModified` (never delete user-edited output); only if unmodified and user explicitly requested undo → write-ahead `undo_in_progress`, unlink via pinned handle, `fsync` parent dir, mark `undone`. The original source PDF is never altered.

### 5.3 Safe Empty Category Folder Cleanup

Directories are removed **ONLY** when **ALL** of the following hold:
1. A matching row exists in `created_dirs` with `created_by_filesmate = 1` and `status = 'active'` (linked to a `committed` `mkdir_created` op in `journal_ops`), and the open directory handle's identity matches `dir_identity` (when recorded).
2. No remaining `committed` `move_rename` or `create_output` op in `journal_ops` resides inside that directory.
3. The directory is **strictly empty** (zero files, zero hidden files, zero subdirectories).
4. Removal uses **`unlinkat(parent_dirfd, name, AT_REMOVEDIR)` / `RemoveDirectoryW` (`std::fs::remove_dir` equivalent) ONLY** — an atomic OS check that fails harmlessly if anything appeared concurrently. **`std::fs::remove_dir_all` is strictly banned.**

> **Single-File Undo Folder Cleanup:** After `undo_operation(op_id)` restores a file, walk upward from `dest_path.parent()` up to `watched_root` checking `created_dirs`; remove any newly emptied FilesMate-created directory via the rules above and mark both `created_dirs.status = 'removed'` and its `mkdir_created` op `undone`.

### 5.4 Canonical Domain & `UndoReport` Contracts (`camelCase` IPC)

```rust
// crates/filesmate-core/src/domain/records.rs & crates/filesmate-core/src/journal/undo.rs

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchRecord {
    pub batch_id: BatchId,                        // UUIDv7
    pub trigger_source: String,
    pub watched_root: String,
    pub status: String,
    pub total_ops: u32,
    pub committed_ops: u32,
    pub failed_ops: u32,
    pub review_ops: u32,
    pub created_at: String,
    pub completed_at: Option<String>,
    pub undone_at: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationRecord {
    pub op_id: OperationId,                       // UUIDv7
    pub batch_id: BatchId,
    pub seq_no: u32,
    pub op_kind: String,                          // "move_rename" | "create_output" | "mkdir_created"
    pub status: String,
    pub source_path: String,
    pub dest_path: String,
    pub restored_path: Option<String>,
    pub source_blake3: Option<String>,
    pub is_cross_device: bool,
    pub proposal: Proposal,
    pub decision_trace: DecisionTrace,
    pub conflict_reason: Option<String>,
    pub committed_at: Option<String>,
    pub undone_at: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoOptions {
    pub allow_modified: bool,                     // default: false (Conservative; full BLAKE3 always checked)
    pub on_source_conflict: SourceConflictPolicy, // default: Skip
}

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum SourceConflictPolicy {
    Skip,
    RestoreWithSuffix,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoReport {
    pub batch_id: BatchId,
    pub restored: Vec<UndoRestoredItem>,
    pub removed_empty_dirs: Vec<String>,
    pub conflicts: Vec<UndoConflictItem>,
    pub failed: Vec<UndoFailedItem>,
    pub batch_final_status: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoRestoredItem {
    pub op_id: OperationId,
    pub from_dest_path: String,
    pub restored_to_path: String,
    pub used_suffix_fallback: bool,
    pub was_modified_since_move: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoConflictItem {
    pub op_id: OperationId,
    pub source_path: String,
    pub dest_path: String,
    pub conflict: UndoConflict,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum UndoConflict {
    AlreadyUndone,
    DestinationMissing,
    DestinationIsSymlinkOrReparse,
    DestinationReplacedByDirectory,
    DestinationModified { expected_blake3: String, actual_blake3: String },
    SourceOccupied { existing_path: String },
    DirNotEmpty,
    DirNotCreatedByFilesMate,
    RequiresManualReview { reason: String },
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoFailedItem {
    pub op_id: OperationId,
    pub source_path: String,
    pub dest_path: String,
    pub error_message: String,
}
```

---

## 6. Durable Explainability (`DecisionTrace` & *"Why This Name?"*)

Every `journal_ops` row stores immutable snapshots of `Proposal` (`proposal_json`) and `DecisionTrace` (`reason_json`, schema defined in [`AI_PIPELINE.md` §7.2](./AI_PIPELINE.md#72-explainability-contract-decisiontrace-why-this-name)).

| Field in `journal_ops.reason_json` | Purpose for *"Why This Name?"* UI (Months Later) |
| :--- | :--- |
| `traceVersion` | Schema evolution safety (`1`); UI renders legacy traces cleanly across upgrades. |
| `pipelineTiersUsed` & `modelVersions` | Shows exact engine provenance (e.g., *"Bundled Tier 1 v1.0.0"* or *"Local LLM Qwen2.5-3B"*), even if models are later uninstalled. |
| `selectedCategory` & `categoryCandidates` | Explains chosen category vs. runner-ups (`Invoice 94% vs Receipt 4%`). |
| `calibratedConfidence` & `calibrationFactors` | Plain-English explanation of why FilesMate was confident or held the file for review. |
| `evidence[]` | Bounded (`<= 160` chars, PII/query-stripped) evidence cards (header matches, sanitized origin host, rule ID). |
| `extractedFields` & `namingTemplate` | Exact slot fill (`{date}`, `{vendor}`, `{ref}`) used to render the filename. |
| `sanitizationNotes` & `validationWarnings` | Discloses character replacements, truncations, reserved-name escaping, collision suffixes, or stripped ungrounded LLM fields. |

- **Zero Re-Inference Needed:** Clicking *"Why This Name?"* performs a single indexed SQLite lookup (`SELECT source_path, dest_path, proposal_json, reason_json, committed_at FROM journal_ops WHERE op_id = ?1`) in `< 1 ms`, completely offline.

---

## 7. Verification & Safety Test Matrix (`crates/filesmate-core`)

Every safety invariant ships with automated tests in CI on **both Windows (`windows-latest`) and Linux (`ubuntu-latest`)**:

| Test Suite | Required Test Cases |
| :--- | :--- |
| **`policy_tests`** | **Root-only vs. subtree:** refuses watching `/` and `C:\` as roots while allowing `/home/.../Downloads` and `C:\Users\...\Downloads`; prefix-blocks `C:\Windows`, `Program Files`, `ProgramData`, `/usr`, `/etc`, `/bin`, `/sbin`, `/lib`, `/lib64`, `/boot`, `/proc`, `/sys`, `/dev`, `/run`, `~/.ssh`, `~/.gnupg`, and resolved `AppPaths`; verifies Practice Folder lives outside `AppPaths`; **code projects:** detects strong markers (`.git` dir/file, `.hg`, `.svn`, `Cargo.toml` + `src/`, `.sln`) and expanded weak markers (`composer.json`, `Gemfile`, `mix.exs`, `deno.json`, `bun.lock*`, `pubspec.yaml`, `stack.yaml`, `Package.swift`); asserts a lone `package.json` / `Makefile` / `pyproject.toml` inside `Downloads` emits `UncertainProjectMarker` without disabling `Downloads`, while pairing it with `src/` or a lockfile blocks; verifies `$HOME/.git` does not falsely block `~/Downloads`; verifies `QueueOnly` overrides `auto_apply = true` rules; skips dotfiles, Windows `HIDDEN`/`SYSTEM`, depth > 1, and non-UTF-8 Linux `OsStr`. |
| **`reparse_tests`** | Linux `openat2` (`RESOLVE_NO_SYMLINKS \| RESOLVE_BENEATH`) & component fallback reject intermediate and leaf symlinks and detect simulated TOCTOU symlink swaps via `(st_dev, st_ino)`; Windows component walk rejects symlinks, NTFS junctions, mount points, dehydrated cloud placeholders, and unknown reparse tags fail-closed, verifying `(dwVolumeSerialNumber, nFileIndexHigh, nFileIndexLow)`. |
| **`settle_tests`** | Skips `.crdownload`, `.part`, `.tmp`, `.partial`, `.download`, `.opdownload`, `~$doc.docx`; skips newly created 0-byte files (`< 60s`); Windows exclusive write handle triggers `FileLockedOrUnsettled`; growing file resets settle timer until unchanged for unified default `settle_ms = 2000`. |
| **`sanitize_tests`** | Property tests (`proptest`): NFC normalization, strips BiDi RLO & control chars, replaces `<>:"/\|?*`, neutralizes `CON`, `NUL.pdf`, `com1.txt`, `LPT9`, and Unicode superscripts `COM¹`–`COM³` & `LPT¹`–`LPT³`, clamps oversized extensions, rejects non-UTF-8 Linux `OsStr` safely, enforces `<= 180` UTF-8 bytes & `<= 240` UTF-16 Windows paths, and **re-validates reserved names & trailing dots/spaces AFTER truncation** (e.g. `"CONSOLIDATION"` truncated to 3 chars → `"_CON"`). |
| **`move_exec_tests`** | Concurrent collision race persists each bumped `dest_path` write-ahead and produces `file (2).ext` with zero overwrites; simulated `EINVAL`/`ENOSYS`/`EOPNOTSUPP` on `RENAME_NOREPLACE` (Linux) or `FileRenameInfoEx` (Windows) fails closed with `AppError::UnsupportedFilesystem` (never hard-links, never uses pathname `MoveFileExW`, never clobbers); forced `EXDEV` cross-volume test verifies open-handle `O_RDWR` staging re-read BLAKE3 verification, `staging_identity == dest_identity` binding, metadata-before-`sync_all()`, non-`Zone.Identifier` ADS (`GetFileInformationByHandleEx(FileStreamInfo)`) / critical xattr hold-for-review, concurrent source modification aborting retirement (`needs_manual_review` with all files preserved); **Linux retirement regression tests:** (a) injects leaf replacement right before quarantine rename and asserts the unrelated file is restored back to `src_name` untouched (`needs_manual_review`), (b) simulates weakened/non-`0o700` retire directory mode or `st_nlink > 1` (including via a post-verification test seam) and asserts fail-closed preservation with zero unlinks (`retire_namespace_unprotected` / `needs_manual_review`), and (c) confirms clean verified retirement inside `0o700` owner-only `retire_dirfd` + `fsync(src_dir)`. |
| **`crash_recovery_tests`** | Simulates all 4 `in_progress` crash states AND interrupted `undo_in_progress` states against `journal.db` + filesystem fixtures: Case 1 hash mismatch → `needs_manual_review` (never `committed`); Case 2 cleans only `.filesmate-stage-<op_id>` → `failed`; Case 3a (`staging_committed == 1` + all 4 identity/hash checks pass) completes unlink → `committed`; Case 3b (`staging_committed == 0`, even with identical hashes!) NEVER unlinks source and preserves files + staging → `needs_manual_review`; Case 4 NEVER runs cross-volume rename → `needs_manual_review`; interrupted `undo_in_progress` recovers symmetrically without cross-volume renames. |
| **`undo_tests`** | Full batch undo reverses files before removing `created_dirs` empty dirs (`remove_dir` only); non-empty or pre-existing dir never removed; **always** runs full BLAKE3 even when `(size, mtime)` are forged equal (`DestinationModified`); `DestinationMissing` and `DestinationReplacedByDirectory` handled safely; occupied `source_path` (file or dir) NEVER clobbered (`SourceOccupied`, or explicit `RestoreWithSuffix`); write-ahead `undo_in_progress` persisted before mutation; single-file undo cleans up newly emptied FilesMate-created dirs; `create_output` undo refuses deleting user-modified split PDFs. |

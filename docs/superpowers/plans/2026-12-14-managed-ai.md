# Managed AI and content-based names Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Set up optional AI in one click, pause it, and get descriptive names before approving changes.

**Architecture:** Extend the Rust model manager with private verified engine installs and a shared pause controller. Expose tasks through Tauri, using the existing review, conflict, and undo paths. React never selects an executable or download URL.

**Tech Stack:** Rust, Tokio, ureq, zip, SHA-256, Tauri, React, Vitest.

**Spec:** [Managed AI design](../specs/2026-12-14-managed-ai-design.md)

## Global Constraints

Windows x64 CPU first; keep advanced external setup. Local inference only. No automatic downloads, no direct file writes by the model, no delegation. Use isolated storage and `CARGO_INCREMENTAL=0`, `CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_PROFILE_TEST_DEBUG=0`.

## Review Focus

1. Two models share one engine; removing one must not break the other.
2. Interrupted or invalid installs never replace a working engine.
3. Pause during startup, inference or indexing must not allow a delayed restart.
4. Changed files, duplicate names, unsafe characters and missing evidence cannot bypass review.
5. Leaving Settings mid-download must not lose progress or show a false Ready state.

### 1. Managed setup

Files: `crates/filesmate-core/src/ai/{packs/mod.rs,tier3/mod.rs,tier3/managed.rs}`, `apps/desktop/src-tauri/src/commands/search.rs`.

- [ ] Add offline fixture tests `shared_engine_survives_removal`, `failed_update_keeps_working_version` and `rejects_unlisted_archive_members`. Run `cargo test -p filesmate-core managed` before and after implementing.
- [ ] Inspect official Windows artifacts, pin release URLs, sizes and SHA-256 for archives, executable and companion libraries. Verify all using temporary storage. Do not rely on paths or digests supplied by the frontend.
- [ ] Implement `managed::ensure(paths, pack_id, cancel, progress) -> Result<(), AppError>` and `managed::resolve(paths, pack_id) -> Result<PathBuf, AppError>`. Serialize shared installs, check space, validate archive entries, extract only allowlisted files, verify before use and switch versions atomically. Respect existing external overrides. Repair missing engines without reinstalling valid models.
- [ ] Extend the existing download jobs with combined setup status, cancellation, retry and safe removal. Expose progress snapshots on reopening Settings. Check fresh, already-installed, interrupted and offline cases.

### 2. Pause and resume

Files: `crates/filesmate-core/src/ai/tier3/{mod.rs,llama_server.rs,whisper.rs}`, `crates/filesmate-core/src/{index/jobs.rs,pipeline.rs,config/mod.rs}`, `apps/desktop/src-tauri/src/{lib.rs,commands/assistant.rs}`.

- [ ] Add tests `pause_stops_running_and_queued_requests`, `pause_survives_restart`, `paused_index_keeps_existing_content` and run `cargo test -p filesmate-core pause`.
- [ ] Add persisted global, assistant and speech pause flags. Signal running tasks before acquiring the server lock. Cancel queued generations and transcription, terminate owned processes, and gate startup and optional OCR/embedding calls. Preserve existing index content on paused work. Resume lazily.
- [ ] Add `set_ai_paused(scope, paused)` and extend `assistant_status`. Register new commands in `build.rs`, `src/lib.rs` and `capabilities/default.json`. Test that pausing one service leaves others available and resuming global pause respects individual choices.

### 3. Descriptive rename previews

Files: `crates/filesmate-core/src/{insights/rename.rs,insights/mod.rs,ai/tier3/gbnf/mod.rs}`, `apps/desktop/src-tauri/src/commands/{assistant.rs,workspace.rs}`, `apps/desktop/src/features/{queue/Review.tsx,rename/Proposals.tsx}`.

- [ ] Add `content_name_preserves_extension`, `stale_preview_is_rejected`, `unclear_content_keeps_preview`, `duplicate_titles_require_resolution` and run `cargo test --workspace content_name` plus the named edge cases.
- [ ] Implement `suggest_content_name(file_id)` using the stored preview, checked file hash and supervised extraction. Use SmolVLM for images or a scanned page and Qwen for bounded readable text. Require a closed title/unclear response. Reject path fragments, instructions, generic labels, personal identifiers and invented metadata. Keep the original extension and existing folder.
- [ ] Recheck identity after inference, reuse conflict validation, flag the suggestion for review, and label its source. Process selected files sequentially with cancellation and per-file outcomes. Verify no filesystem changes before approval, then approve and undo in a sandbox.

### 4. Plain-language screens and release

Files: `apps/desktop/src/{App.tsx,App.test.tsx,lib/ipc.ts,lib/types.ts,features/settings/Settings.tsx,features/qa/Assistant.tsx,features/rename/SmartRename.tsx,features/search/Search.tsx,styles/desktop.css}`, `docs/plan/README.md`.

- [ ] Write failing Vitest flows for one-click setup, reconnecting to progress, pause/resume, missing setup and editable names. Run `pnpm --dir apps/desktop test`.
- [ ] Implement task-first cards, progress and controls, clear recovery text, and optional technical details. Explain file review, search, and folder monitoring in everyday language. Test keyboard use, narrow widths, stable tabs and the Clean Up seam.
- [ ] Run frontend test/lint/typecheck/build, `cargo fmt --all -- --check`, strict workspace Clippy and `cargo test --locked --workspace`. Verify real engines with disposable fixtures where available. Rebuild NSIS and MSIX and run `packaging/windows/check-worker.ps1` on unpacked payloads. Remove only temporary test downloads and rebuildable caches.

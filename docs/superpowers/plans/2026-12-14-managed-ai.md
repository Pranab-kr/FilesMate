# Managed AI and content-based names Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Set up optional AI in one click, pause it, and get descriptive names before approving changes.

**Architecture:** Extend the Rust model manager with private verified engine installs and a shared pause controller. Expose tasks through Tauri, using the existing review, conflict, and undo paths. React never selects an executable or download URL.

**Tech Stack:** Rust, Tokio, ureq, zip, SHA-256, Tauri, React, Vitest.

**Spec:** [Managed AI design](../specs/2026-12-14-managed-ai-design.md)

## Global Constraints

Windows x64 CPU first; keep advanced external setup. Local inference only. No automatic downloads, no direct file writes by the model, no delegation. Use isolated storage and `CARGO_INCREMENTAL=0`, `CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_PROFILE_TEST_DEBUG=0`.

## Review Focus

1. Each remaining media model owns its own engine; removing one must not break the other.
2. Interrupted or invalid installs never replace a working engine.
3. Pause during startup, inference or indexing must not allow a delayed restart.
4. Changed files, duplicate names, unsafe characters and missing evidence cannot bypass review.
5. Leaving Settings mid-download must not lose progress or show a false Ready state.

### 1. Managed setup

Files: `crates/filesmate-core/src/ai/{packs/mod.rs,tier3/mod.rs,tier3/managed.rs}`, `apps/desktop/src-tauri/src/commands/search.rs`.

- [x] Test independent removal, failed updates, corrupt installations and unexpected engine files.
- [x] Pin Windows archive URLs, sizes and SHA-256 for archives, executables and companion libraries. Verify with temporary storage.
- [x] Implement `managed::ensure` and `managed::resolve` with serialized setup, disk checks, allowlisted extraction, staged replacement and external overrides. Repair missing engines without downloading valid models again.
- [x] Extend download jobs with combined setup status, cancellation, retry, safe removal and progress snapshots.

### 2. Pause and resume

Files: `crates/filesmate-core/src/ai/tier3/{mod.rs,pause.rs,llama_server.rs,whisper.rs}`, `crates/filesmate-core/src/{index/jobs.rs,pipeline.rs}`, `apps/desktop/src-tauri/src/{lib.rs,commands/media.rs}`.

- [x] Test interruption, pause persistence, individual choices and keyword search while paused.
- [x] Add persisted global, vision, OCR, search and speech pause flags. Signal running tasks before acquiring the server lock. Cancel queued generations and transcription, terminate owned processes, and gate startup and optional OCR/embedding calls. Preserve existing index content on paused work. Resume lazily.
- [x] Add `set_ai_paused(scope, paused)` and `ai_status`. Register new commands in `build.rs`, `src/lib.rs` and `capabilities/default.json`. Test that pausing one service leaves others available and resuming global pause respects individual choices.

### 3. Descriptive rename previews

Files: `crates/filesmate-core/src/{insights/rename.rs,insights/mod.rs,ai/tier3/gbnf/mod.rs}`, `apps/desktop/src-tauri/src/commands/{media.rs,workspace.rs}`, `apps/desktop/src/features/{queue/Review.tsx,rename/Proposals.tsx}`.

- [x] Test preserved extensions, stale previews, unclear content, duplicate titles, approval and undo.
- [x] Implement `suggest_content_name(file_id)` using the stored preview, checked file hash and supervised extraction. Use SmolVLM for images or a scanned page and deterministic rules for readable text. Require a closed title/null response. Filter generic or unsafe names. Keep the original extension and existing folder.
- [x] Recheck identity after inference, reuse conflict validation, flag the suggestion for review, and label its source. Process selected files sequentially with cancellation and per-file outcomes. Verify no filesystem changes before approval, then approve and undo in a sandbox.

### 4. Plain-language screens and release

Files: `apps/desktop/src/{App.tsx,App.test.tsx,lib/ipc.ts,lib/types.ts,features/settings/Settings.tsx,features/rename/SmartRename.tsx,features/search/Search.tsx}`, `docs/plan/README.md`.

- [x] Test setup, reconnecting to progress, pause controls, PDF splitting without chat, template validation and editable content previews.
- [ ] Implement task-first cards, progress and controls, clear recovery text, and optional technical details. Explain file review, search, and folder monitoring in everyday language. Test keyboard use, narrow widths, stable tabs and the Clean Up seam.
- [x] Run frontend test/lint/typecheck/build, `cargo fmt --all -- --check`, strict workspace Clippy and `cargo test --locked --workspace`. Verify real engines with disposable fixtures where available. Rebuild NSIS and MSIX and run `packaging/windows/check-worker.ps1` on unpacked payloads. Remove only temporary test downloads and rebuildable caches.

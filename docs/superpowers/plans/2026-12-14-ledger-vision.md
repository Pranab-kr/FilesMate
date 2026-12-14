# Ledger and vision implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Delete finished history on confirmation and show reliable image naming feedback.

**Architecture:** Guard deletion under the journal lock. Send a per-file device event from the ready inference server.

**Tech Stack:** Rust, SQLite, Tauri, React.

**Spec:** `docs/superpowers/specs/2026-12-14-ledger-vision-design.md`

## Global Constraints

No changes to user files or live history. Preserve approval and recovery.

## Review Focus

- Cancel does nothing.
- Single deletion preserves unrelated history.
- Clear skips pending work.
- CPU fallback never reports the preferred GPU.
- Repeated phrases trigger retry.

### Task 1: Ledger

- [x] Test targeted deletion and protected rows in `crates/filesmate-core/tests/journal_schema_tests.rs`.
- [x] Add `delete_history(Option<BatchId>)` in `crates/filesmate-core/src/journal/store.rs` and expose explicit scope through `apps/desktop/src-tauri/src/commands/workspace.rs`.
- [x] Confirm both actions in `apps/desktop/src/features/history/Ledger.tsx`; verify cancellation and scope in `apps/desktop/src/App.test.tsx` with `pnpm test`.

### Task 2: Vision

- [x] Test device selection in `crates/filesmate-core/src/ai/tier3/llama_server.rs` and repeated phrases in `crates/filesmate-core/src/insights/rename.rs`.
- [x] Send the selected device to `apps/desktop/src/features/queue/Review.tsx` only for the current image.
- [x] Run Rust tests, frontend checks and verify Windows bundles.

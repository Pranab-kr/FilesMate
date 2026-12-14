# Ledger and image analysis

Approved scope: confirm deletion of one finished batch or all finished history, without touching files. Deleting the records removes undo. Keep active and unresolved work. Reject repetitive image names and show the inference device during Smart Rename.

## Approaches

Use guarded SQLite deletion rather than hiding rows: the existing foreign keys remove owned history and the journal lock serializes undo. Use the launched server's device instead of guessing from installed hardware. Retry an invalid description rather than trimming a hallucination into a plausible name.

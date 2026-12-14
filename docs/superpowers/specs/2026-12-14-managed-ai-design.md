# FilesMate: optional AI without manual setup

People want to find files by what they contain. They should be able to choose a task, see its cost in disk space, and try it without a terminal. AI should only change a preview, and the user must be able to stop it.

## Approaches

**Chosen: download on demand.** On Windows x64, install the selected model and its verified engine together (Vulkan with CPU fallback for pictures; CPU for speech). Keep the base installer small. Bundling both engines would help offline deployments but cost every user space. Manual configuration remains an advanced option for existing installations and platforms without a verified package.

## Experience

- Settings → **AI on this device** lists picture naming (SmolVLM), spoken-word search (Whisper), scanned text (RapidOCR) and search by meaning (BGE). Show where to use each and the download size. Explain Whisper's English and three-minute limit. Document titles use rules and extracted text. Remove chat, summaries and generated rules. Keep manual rules and a separate Split PDF tab.
- **Set up** → Downloading → Checking files → Ready. Show progress, cancel, retry, repair, update when a newer verified version ships, and remove. Avoid duplicate downloads for shared engines. Setup never scans a folder or starts a permanent service.
- **Pause AI** stops picture and transcription processes and prevents new optional inference, including OCR and semantic search, until resumed. Also allow pausing each feature independently. Keep settings across restarts. Existing downloads have a separate cancel button. Keyword search, ordinary naming, undo and review remain available.
- Smart Rename → select files → **Suggest names from content**. Look at a photo or screenshot, read a document's text, or inspect a scanned page. Prefer a short subject in plain words: `Red bicycle by the lake.jpg`, `Acme office supplies invoice.pdf`. These are illustrative; do not force dates, dimensions, or camera metadata into descriptions. Preserve extensions and folders. Offer setup if needed. Leave the original preview intact when the content is unclear, unsupported or changed. Show a per-file reason and allow editing before approval. Never auto-apply AI suggestions.
- Replace jargon on common screens with actions and examples. Use **Advanced details** for model versions, memory tiers, executable paths, hashes, and diagnostics. Retain precise warnings where user files could change.

## Constraints

The Rust host controls executable sources, supported versions, checksums, isolation, and activation. Verify archive and extracted files, use private staging, and retain the previous working version on interruption. Do not modify external installations. Keep file content on the device. Only explicit setup or update actions initiate downloads. No further delegation. Use disposable test files and separate test storage.

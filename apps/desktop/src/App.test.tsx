import "@testing-library/jest-dom/vitest"
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"
import App from "./App"
import { previewSafetyCheck } from "./lib/preview"
import type { AppPingResponse, BatchSummary, SafetyCheckResult } from "./lib/types"

const health: AppPingResponse = {
  appVersion: "0.1.9",
  coreVersion: "0.1.8",
  platform: "linux",
  journalReady: true,
}

const batch: BatchSummary = {
  batchId: "018e517a-736d-7929-bae3-3be6754695e6",
  watchedRoot: "/home/me/Downloads",
  triggerSource: "manual_organize",
  status: "completed",
  totalOps: 2,
  committedOps: 2,
  failedOps: 0,
  reviewOps: 0,
  createdAt: "2026-02-19T12:00:00Z",
  completedAt: "2026-02-19T12:00:01Z",
  undoneAt: null,
}

function native(overrides: Record<string, (args: Record<string, unknown>) => unknown> = {}) {
  const invoke = vi.fn(async (command: string, args: Record<string, unknown>) => {
    const handler = overrides[command]
    if (handler) return handler(args)
    if (command === "app_ping") return health
    if (command === "list_history_batches") return { batches: [batch], total: 1 }
    if (command === "check_path_safety") return { allowed: true, warnings: [] }
    throw new Error("Unexpected command " + command)
  })
  vi.stubGlobal("__TAURI_INTERNALS__", {
    invoke: (command: string, args: Record<string, unknown>) => invoke(command, args),
  })
  return invoke
}

beforeEach(() => {
  localStorage.clear()
  vi.spyOn(console, "error")
  vi.spyOn(console, "warn")
})

afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
  expect(console.error).not.toHaveBeenCalled()
  expect(console.warn).not.toHaveBeenCalled()
})

describe("FilesMate desktop", () => {
  it("keeps chart drill-down scoped to the displayed currency and opens its receipt", async () => {
    const user = userEvent.setup()
    const invoice = (currency: string, vendor: string) => ({
      currency, total: "12.34", months: { "2026-03": "12.34" }, vendors: { [vendor]: "12.34" }, categories: { invoice: "12.34" },
      receipts: [{ date: "2026-03-04", sourcePath: `/${vendor}.pdf`, vendor, category: "invoice", amount: "12.34" }],
    })
    const invoke = native({
      get_spending_insights: () => ({ receiptCount: 2, skipped: 0, byCurrency: [invoice("USD", "Alpine"), invoice("EUR", "Café")] }),
      get_file_inspector: () => ({ metadata: { fields: {}, size: 100, modifiedMs: 0 }, history: [], extractedSummary: "Original invoice" }),
    })
    render(<App />)
    await user.click(screen.getByRole("tab", { name: "Insights" }))
    await user.click(await screen.findByRole("button", { name: /EUR 12.34 · 1/ }))
    await user.click(screen.getByRole("button", { name: /2026-03 12.34/ }))
    expect(screen.queryByText("/Alpine.pdf")).toBeNull()
    await user.click(screen.getByText("/Café.pdf"))
    expect(await screen.findByText("Original invoice")).toBeVisible()
    expect(invoke.mock.calls.some(([cmd]) => cmd === "export_tax_pack_zip")).toBe(false)
  })
  it("requires a second explicit confirmation for cleanup and allows cancellation", async () => {
    const user = userEvent.setup()
    const invoke = native({
      pick_folder: () => "/Downloads",
      scan_cleanup_candidates: () => ({ scanId: "scan", skipped: 0, totalReclaimableBytes: 1048576,
        groups: [{ kind: "installer", items: [{ path: "/Downloads/app.msi", size: 1048576, ageDays: 100 }] }] }),
      trash_cleanup_items: () => ({ trashedCount: 1, failed: [] }),
    })
    render(<App />)
    await user.click(screen.getByRole("tab", { name: "Clean Up" }))
    await user.click(await screen.findByRole("button", { name: "Choose folder" }))
    await user.click(screen.getByRole("button", { name: "Analyze folder" }))
    await user.click(await screen.findByRole("checkbox", { name: /app.msi/ }))
    await user.click(screen.getByRole("button", { name: "Review trash" }))
    await user.click(screen.getByRole("button", { name: "Cancel" }))
    expect(invoke.mock.calls.some(([cmd]) => cmd === "trash_cleanup_items")).toBe(false)
    await user.click(screen.getByRole("button", { name: "Review trash" }))
    await user.click(await screen.findByRole("button", { name: "Move to Trash" }))
    expect(invoke).toHaveBeenCalledWith("trash_cleanup_items", { scanId: "scan", paths: ["/Downloads/app.msi"], confirmed: true })
  })
  it("offers a PDF preview without downloads and publishes only after explicit approval", async () => {
    const user = userEvent.setup()
    const segments = [{ startPage: 1, endPage: 3, outputFilename: "scan-01.pdf" }]
    const invoke = native({
      pick_files: () => ["/docs/scan.pdf"],
      split_pdf_preview: () => ({ sourceHash: "hash", pageCount: 3, segments }),
      split_pdf_execute: () => ({ batchId: "b1", createdPaths: ["/docs/scan-01.pdf", "/docs/scan-02.pdf"] }),
    })
    render(<App />)
    expect(screen.queryByRole("tab", { name: "Ask FilesMate" })).toBeNull()
    await user.click(screen.getByRole("tab", { name: "Split PDF" }))
    expect(await screen.findByText("Split a PDF")).toBeVisible()
    await user.click(screen.getByRole("button", { name: "Choose PDF" }))
    await user.click(await screen.findByRole("button", { name: "Add split" }))
    expect(invoke.mock.calls.some(([cmd]) => ["split_pdf_execute", "download_model_pack"].includes(cmd))).toBe(false)
    await user.click(screen.getByRole("button", { name: "Create 2 PDFs" }))
    expect(await screen.findByText("/docs/scan-02.pdf")).toBeInTheDocument()
    expect(invoke).toHaveBeenCalledWith("split_pdf_execute", expect.objectContaining({
      pdfPath: "/docs/scan.pdf", sourceHash: "hash", pageCount: 3,
      segments: [expect.objectContaining({ startPage: 1, endPage: 1 }), expect.objectContaining({ startPage: 2, endPage: 3 })],
    }))
  })

  it("shows evidence in the live queue and only approves selected proposal IDs", async () => {
    const proposal = {
      fileId: "p1", sourcePath: "/docs/report.txt", proposedDestPath: "/docs/Trips/Boarding.txt",
      category: "ticket", confidenceBand: "high", confidence: 1, warnings: [],
      decisionTrace: { tokens: [{ tokenName: "subject", renderedValue: "Boarding", source: "userRule",
        matchedSnippet: "Boarding pass" }], evidence: [], validationWarnings: [], sanitizationNotes: [] },
    }
    let pending = [proposal, { ...proposal, fileId: "p2", sourcePath: "/docs/other.txt" }]
    const invoke = native({
      list_review_queue: () => ({ proposals: pending }),
      execute_batch: () => {
        pending = pending.slice(1)
        return { succeeded: [{ proposal }], failed: [] }
      },
      reject_proposals: () => { pending = [] },
    })
    const user = userEvent.setup()
    render(<App />)
    await user.click(screen.getByRole("tab", { name: "Queue" }))
    await user.click((await screen.findAllByRole("button", { name: /Why this name/ }))[0]!)
    expect(screen.getByText("Boarding pass")).toBeVisible()
    await user.click(screen.getByLabelText("Select /docs/report.txt"))
    await user.click(screen.getByRole("button", { name: /Approve 1/ }))
    expect(invoke).toHaveBeenCalledWith("execute_batch", { items: ["p1"] })
    await user.click(await screen.findByLabelText("Select all (1)"))
    await user.click(screen.getByRole("button", { name: "Reject selected" }))
    expect(invoke).toHaveBeenCalledWith("reject_proposals", { items: ["p2"] })
    expect(await screen.findByText(/Your queue is clear/)).toBeVisible()
  })

  it("keeps edited PDF parts in place without offering to move them over the original", async () => {
    const op = { opId: "split", opKind: "create_output", status: "committed", sourcePath: "/scan.pdf", destPath: "/part.pdf" }
    native({
      list_history_batches: () => ({ batches: [{ ...batch, triggerSource: "pdf_split" }], total: 1 }),
      get_batch_details: () => ({ operations: [op] }),
      undo_batch: () => ({ restored: [], failed: [], batchId: batch.batchId,
        conflicts: [{ ...op, conflict: { kind: "destinationModified" } }] }),
    })
    const user = userEvent.setup()
    render(<App />)
    await user.click(screen.getByRole("tab", { name: "Undo Ledger" }))
    await user.click(await screen.findByRole("button", { name: /Downloads/ }))
    await user.click(await screen.findByRole("button", { name: "Undo batch" }))
    expect(await screen.findByRole("dialog")).toHaveTextContent(/edited PDF/i)
    expect(screen.queryByRole("button", { name: "Restore modified file" })).toBeNull()
  })

  it("confirms single and bulk history deletion separately without undoing files", async () => {
    const invoke = native({ get_batch_details: () => ({ operations: [] }), delete_history: () => 1 })
    const user = userEvent.setup()
    render(<App />)
    await user.click(screen.getByRole("tab", { name: "Undo Ledger" }))
    await user.click(await screen.findByRole("button", { name: /Downloads/ }))
    await user.click(await screen.findByRole("button", { name: "Delete history" }))
    expect(await screen.findByRole("dialog")).toHaveTextContent("Files stay in place")
    await user.click(screen.getByRole("button", { name: "Cancel" }))
    expect(invoke.mock.calls.some(([name]) => name === "delete_history")).toBe(false)
    await user.click(await screen.findByRole("button", { name: "Delete history" }))
    await user.click(await screen.findByRole("button", { name: "Delete permanently" }))
    expect(invoke).toHaveBeenCalledWith("delete_history", { scope: { batch: batch.batchId } })
    await user.click(await screen.findByRole("button", { name: "Clear history" }))
    await user.click(await screen.findByRole("button", { name: "Delete permanently" }))
    expect(invoke).toHaveBeenCalledWith("delete_history", { scope: "all" })
    expect(invoke.mock.calls.some(([name]) => name.startsWith("undo_"))).toBe(false)
  })

  it("requires an explicit choice to restore an occupied path and retries only that operation", async () => {
    const op = { opId: "op1", opKind: "move_rename", status: "committed", sourcePath: "/first", destPath: "/last" }
    const invoke = native({
      get_batch_details: () => ({ operations: [op] }),
      undo_batch: () => ({ restored: [], failed: [], batchId: batch.batchId,
        conflicts: [{ ...op, conflict: { kind: "sourceOccupied", existingPath: op.sourcePath } }] }),
      undo_operation: () => ({ restored: [op], failed: [], conflicts: [] }),
    })
    const user = userEvent.setup()
    render(<App />)
    await user.click(screen.getByRole("tab", { name: "Undo Ledger" }))
    await user.click(await screen.findByRole("button", { name: /Downloads/ }))
    await user.click(await screen.findByRole("button", { name: "Undo batch" }))
    expect(await screen.findByRole("dialog")).toHaveTextContent("Source occupied")
    expect(invoke.mock.calls.some(([name]) => name === "undo_operation")).toBe(false)
    await user.click(screen.getByRole("button", { name: "Restore with suffix" }))
    expect(invoke).toHaveBeenCalledWith("undo_operation", {
      operationId: "op1", options: { allowModified: false, onSourceConflict: "restoreWithSuffix" },
    })
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull())
  })

  it("windows a 5000-file folder and shows hybrid fallback with the selected scope", async () => {
    const entries = Array.from({ length: 5000 }, (_, i) => ({ path: "/docs/" + i, name: "File " + i, directory: false }))
    const invoke = native({
      pick_folder: () => "/docs",
      list_directory: () => ({ entries, breadcrumb: ["/", "/docs"] }),
      search_files: () => ({ hits: [], tookMs: 8, semanticAvailable: false }),
    })
    const user = userEvent.setup()
    render(<App />)
    await user.click(screen.getByRole("tab", { name: "File Search" }))
    await user.click(screen.getByRole("button", { name: "Browse folder" }))
    const list = await screen.findByRole("region", { name: "Files" })
    expect(list.querySelectorAll("button").length).toBeLessThan(25)
    fireEvent.scroll(list, { target: { scrollTop: 5000 * 62 - 450 } })
    expect(screen.getByText("File 4999")).toBeVisible()
    await user.type(screen.getByRole("searchbox"), "rail")
    expect(await screen.findByText(/Using keywords/)).toBeVisible()
    expect(invoke).toHaveBeenCalledWith("search_files", expect.objectContaining({
      query: "rail", mode: "Hybrid", filters: expect.objectContaining({ scopePaths: ["/docs"] }),
    }))
  })

  it("starts in review mode and never downloads a pack just by opening settings", async () => {
    const invoke = native({
      list_watched_folders: () => ({ folders: [], status: { active: [], paused: false } }),
      get_settings: () => ({ settings: { defaultSettleMs: 2000, minimizeToTray: true } }),
      get_worker_health: () => ({ status: "Healthy", restarts: 0, quarantinedCount: 0 }),
      get_hardware_profile: () => ({ cpuCores: 8, totalRamMb: 16000, recommendedTier: 2 }),
      ai_status: () => ({ paused: { all: false } }),
      set_ai_paused: () => ({}),
      download_model_pack: () => ({ downloadJobId: "1" }),
      list_model_packs: () => ({ packs: [{ packId: "rapidocr", version: "1", totalBytes: 100, diskBytes: 0 }] }),
      pick_folder: () => "/inbox", add_watched_folder: () => ({}),
    })
    const user = userEvent.setup()
    render(<App />)
    await user.click(screen.getByRole("tab", { name: "Settings" }))
    expect(await screen.findByText(/Scanned text · RapidOCR/)).toBeVisible()
    expect(await screen.findByText(/Tier 2.*OCR and semantic search/)).toBeVisible()
    expect(await screen.findByRole("button", { name: "Pause AI" })).toBeVisible()
    expect(screen.getByRole("button", { name: /Set up/ })).toBeVisible()
    await user.click(screen.getByRole("button", { name: "Watch folder" }))
    expect(invoke).toHaveBeenCalledWith("add_watched_folder", { folderPath: "/inbox", mode: "queueOnly", settleMs: 2000 })
    expect(invoke.mock.calls.some(([name]) => name === "download_model_pack")).toBe(false)
    await user.click(screen.getByRole("button", { name: "Pause AI" }))
    expect(invoke).toHaveBeenCalledWith("set_ai_paused", { scope: "all", paused: true })
    await user.click(screen.getByRole("button", { name: /Set up/ }))
    expect(invoke).toHaveBeenCalledWith("download_model_pack", { packId: "rapidocr" })
    expect(await screen.findByRole("button", { name: "Cancel download" })).toBeVisible()
  })

  it("restores a download in Settings and keeps it cancellable across tab changes", async () => {
    const invoke = native({
      list_watched_folders: () => ({ folders: [], status: { active: [], paused: false } }),
      get_settings: () => ({ settings: { defaultSettleMs: 2000, minimizeToTray: true } }),
      get_worker_health: () => ({ status: "Healthy", restarts: 0, quarantinedCount: 0 }),
      get_hardware_profile: () => ({ cpuCores: 4, totalRamMb: 16000, recommendedTier: 2 }),
      ai_status: () => ({ paused: { all: true } }),
      list_model_packs: () => ({
        packs: [{ packId: "smolvlm", version: "1", totalBytes: 100, diskBytes: 0 }],
        progress: { smolvlm: { packId: "smolvlm", stage: "Downloading", downloadedBytes: 45, totalBytes: 100 } },
      }),
      cancel_model_download: () => ({ cancelled: true }),
    })
    const user = userEvent.setup()
    render(<App />)
    await user.click(screen.getByRole("tab", { name: "Settings" }))
    expect(await screen.findByRole("progressbar")).toHaveAttribute("value", "45")
    expect(screen.getByRole("button", { name: "Resume AI" })).toBeVisible()
    await user.click(screen.getByRole("tab", { name: "Split PDF" }))
    await user.click(screen.getByRole("tab", { name: "Settings" }))
    await user.click(screen.getByRole("button", { name: "Cancel download" }))
    expect(invoke).toHaveBeenCalledWith("cancel_model_download", { packId: "smolvlm" })
  })

  it("explains the sample receipt without exposing native actions in a browser", async () => {
    const user = userEvent.setup()
    render(<App />)
    await user.click(await screen.findByRole("button", { name: "Open Smart Rename" }))
    expect(screen.getByRole("tab", { name: "Smart Rename" })).toHaveFocus()
    expect(screen.queryByLabelText("Folder path")).toBeNull()
    expect(screen.getByText("Paid on 14 May 2026")).toBeVisible()
    await user.click(screen.getByRole("button", { name: "Fern-Co" }))
    expect(screen.getByText(/Document pattern/)).toHaveTextContent("Vendor · Document pattern")
    expect(screen.queryByText("Paid on 14 May 2026")).toBeNull()
  })

  it("scans only on request, explains suggestions and previews templates without moving files", async () => {
    const proposal = {
      fileId: "sample", sourcePath: "/docs/raw.txt", proposedDestPath: "/docs/Invoices/Acme.txt",
      category: "invoice", confidenceBand: "high", confidence: 0.93, warnings: [],
      decisionTrace: {
        tokens: [{ renderedValue: "Acme", source: "knownDocumentPattern", tokenName: "vendor",
          matchedSnippet: "Supplier ACME" }],
        evidence: [], validationWarnings: [], sanitizationNotes: ["Replaced an invalid character."],
      },
    }
    const invoke = native({
      pick_folder: () => "/docs",
      scan_folder: () => ({ scanId: "1", proposals: [proposal],
        skipped: [{ path: "/docs/test.tmp", reason: "Still downloading" }] }),
      preview_rename: () => ({ previews: [{ ...proposal, proposedDestPath: "/docs/Acme.txt" }] }),
      suggest_content_name: () => ({ ...proposal, proposedDestPath: "/docs/Acme Invoice.txt" }),
    })
    const user = userEvent.setup()
    render(<App />)
    await user.click(screen.getByRole("tab", { name: "Smart Rename" }))
    await user.click(screen.getByRole("button", { name: "Browse" }))
    expect(await screen.findByDisplayValue("/docs")).toBeVisible()
    await user.click(screen.getByLabelText("Include subfolders"))
    expect(invoke.mock.calls.some(([name]) => name === "scan_folder")).toBe(false)
    await user.click(screen.getByRole("button", { name: "Scan folder" }))
    expect(invoke).toHaveBeenCalledWith("scan_folder", { folderPath: "/docs", recursive: true })
    await user.click(await screen.findByText("1 skipped"))
    expect(screen.getByText(/Still downloading/)).toBeVisible()
    await user.click(screen.getByRole("button", { name: /Why this name/ }))
    expect(screen.getByText("Supplier ACME")).toBeVisible()
    expect(screen.getByText("Replaced an invalid character.")).toBeVisible()
    await user.click(screen.getByText("Customize the name template"))
    await user.clear(screen.getByLabelText("Name template"))
    await user.paste("{invalid}.{ext}")
    expect(await screen.findByText(/Unknown field/)).toBeVisible()
    expect(screen.getByRole("button", { name: "Preview template" })).toBeDisabled()
    expect(screen.getByRole("button", { name: "Suggest names from content" })).toBeDisabled()
    await user.clear(screen.getByLabelText("Name template"))
    await user.paste("{vendor}.{ext}")
    await user.click(screen.getByRole("button", { name: "Preview template" }))
    expect(invoke).toHaveBeenCalledWith("preview_rename", { paths: ["/docs/raw.txt"], template: "{vendor}.{ext}" })
    expect(await screen.findByText("Acme.txt")).toBeVisible()
    await user.click(screen.getByRole("checkbox", { name: /Select all/ }))
    await user.click(screen.getByRole("button", { name: "Suggest names from content" }))
    expect(await screen.findByText("Acme Invoice.txt")).toBeVisible()
    expect(screen.getByRole("button", { name: "Approve 0 files" })).toBeDisabled()
    expect(invoke).toHaveBeenCalledWith("suggest_content_name", { fileId: "sample" })
    await user.click(screen.getByRole("button", { name: "Reset to scan" }))
    expect(screen.getByText("Invoices/Acme.txt")).toBeVisible()
    await user.clear(screen.getByLabelText("Folder path"))
    expect(screen.queryByText("Invoices/Acme.txt")).toBeNull()
    expect(invoke.mock.calls.some(([name]) => name === "execute_batch")).toBe(false)
  })

  it("keeps the created practice path and shows a failed scan for retry", async () => {
    const folderPath = "/samples/FilesMate Practice"
    const invoke = native({
      create_practice_folder: () => ({ folderPath, createdFiles: ["receipt.txt", "notes.txt"] }),
      scan_folder: () => Promise.reject({ code: "WorkerTimeout", message: "Please retry" }),
    })
    const user = userEvent.setup()
    render(<App />)
    await user.click(screen.getByRole("tab", { name: "Smart Rename" }))
    await user.click(screen.getByText("Try a practice folder"))
    await user.type(screen.getByLabelText("Practice parent folder"), "/samples")
    expect(invoke.mock.calls.some(([name]) => name === "create_practice_folder")).toBe(false)
    await user.click(screen.getByRole("button", { name: "Create and scan" }))
    expect(await screen.findByRole("alert")).toHaveTextContent("WorkerTimeout · Please retry")
    expect(invoke).toHaveBeenCalledWith("create_practice_folder", { parentDir: "/samples" })
    expect(invoke).toHaveBeenCalledWith("scan_folder", { folderPath, recursive: false })
    expect(screen.getByText(/Created 2 sample files/)).toBeVisible()
    expect(screen.getByLabelText("Folder path")).toHaveValue(folderPath)
    expect(screen.getByRole("button", { name: "Scan folder" })).toBeEnabled()
  })

  it("keeps rule tests separate from saving and requires confirmation to delete a rule", async () => {
    let rules: unknown[] = []
    const invoke = native({
      list_rules: () => ({ rules }),
      test_rule_against_folder: () => ({ matches: [] }),
      upsert_rule: ({ rule }) => {
        rules = [{ ...(rule as object), ruleId: "r1", enabled: true }]
        return { rule: rules[0] }
      },
      delete_rule: () => ({ deleted: true }),
    })
    const user = userEvent.setup()
    render(<App />)
    await user.click(screen.getByRole("tab", { name: "Smart Rename" }))
    await user.type(screen.getByLabelText("Folder path"), "/docs")
    await user.click(screen.getByRole("button", { name: "Rules" }))
    expect(await screen.findByRole("dialog")).toBeVisible()
    await user.type(screen.getByLabelText("Rule name"), "Trips")
    await user.type(screen.getByLabelText("Target subfolder"), "Travel")
    expect(screen.getByRole("button", { name: "Test rule" })).toBeDisabled()
    await user.type(screen.getByLabelText("Extensions"), ".PDF, txt")
    await user.click(screen.getByRole("button", { name: "Test rule" }))
    expect(await screen.findByText("No files matched this rule.")).toBeVisible()
    expect(invoke).toHaveBeenCalledWith("test_rule_against_folder", { folderPath: "/docs", rule: {
      name: "Trips", conditions: { matchMode: "all", extIn: ["pdf", "txt"], textContainsAny: [] },
      action: { targetFolderTemplate: "Travel", renameTemplate: null, autoApply: false },
    } })
    expect(invoke.mock.calls.some(([cmd]) => cmd === "upsert_rule")).toBe(false)
    await user.click(screen.getByRole("button", { name: "Save rule" }))
    await user.click(await screen.findByRole("button", { name: "Delete Trips" }))
    expect(invoke.mock.calls.some(([cmd]) => cmd === "delete_rule")).toBe(false)
    await user.click(screen.getByRole("button", { name: "Confirm delete" }))
    expect(invoke).toHaveBeenCalledWith("delete_rule", { ruleId: "r1" })
    await user.keyboard("{Escape}")
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull())
  })

  it("labels browser results, runs the sample chips and clears a previous verdict", async () => {
    const user = userEvent.setup()
    render(<App />)
    expect(screen.getByText("Browser preview")).toBeVisible()
    expect(await screen.findByText("No moves recorded yet")).toBeVisible()
    await user.click(screen.getByRole("button", { name: /System32/ }))
    expect(await screen.findByText("Blocked")).toBeVisible()
    expect(screen.getByText("protectedOsSubtree")).toBeVisible()
    expect(screen.getByText(/No filesystem checks/)).toBeVisible()
    await user.click(screen.getByRole("button", { name: /passwd/ }))
    expect(await screen.findByText(/“\/etc”/)).toBeVisible()
    await user.click(screen.getByRole("button", { name: /\.git/ }))
    expect(await screen.findByText("insideCodeProject")).toBeVisible()
    await user.click(screen.getByRole("button", { name: /invoice.pdf/ }))
    expect(await screen.findByText("Allowed")).toBeVisible()
    await user.click(screen.getByRole("button", { name: "Clear path" }))
    expect(screen.queryByText("Allowed")).toBeNull()
    expect(screen.getByRole("textbox", { name: "File or folder path" })).toHaveFocus()
  })

  it("persists theme and motion preferences and supports keyboard navigation", async () => {
    const user = userEvent.setup()
    const app = render(<App />)
    await user.click(screen.getByRole("button", { name: "Dark theme" }))
    await user.click(screen.getByRole("switch", { name: /Reduce motion/ }))
    expect(document.documentElement).toHaveAttribute("data-theme", "dark")
    expect(document.documentElement).toHaveAttribute("data-motion", "reduced")
    app.unmount()
    render(<App />)
    expect(screen.getByRole("switch")).toBeChecked()
    expect(screen.getByRole("button", { name: "Dark theme" })).toHaveAttribute("aria-pressed", "true")
    await user.click(screen.getByRole("button", { name: "Light theme" }))
    expect(document.documentElement).toHaveAttribute("data-theme", "light")
    await user.click(screen.getByRole("tab", { name: "Overview" }))
    await user.keyboard("{ArrowDown}")
    expect(await screen.findByRole("heading", { level: 1, name: "Safety Inspector" })).toBeVisible()
  })

  it("uses native health, latency and journal data and re-pings on demand", async () => {
    const invoke = native()
    const user = userEvent.setup()
    render(<App />)
    expect(await screen.findByText("Engine connected")).toBeVisible()
    expect(invoke).toHaveBeenCalledWith("app_ping", {})
    expect(screen.getByText("v0.1.9")).toBeVisible()
    expect(screen.getByText("v0.1.8")).toBeVisible()
    expect(screen.getByText("Linux")).toBeVisible()
    expect(screen.getByLabelText("Ping latency")).toHaveTextContent(/ms/)
    expect(await screen.findByText(batch.watchedRoot)).toBeVisible()
    expect(invoke).toHaveBeenCalledWith("list_history_batches", { limit: 3, offset: 0 })
    await user.click(screen.getByRole("button", { name: /Re-ping Engine/ }))
    expect(invoke.mock.calls.filter(([name]) => name === "app_ping")).toHaveLength(2)
  })

  it("shows a degraded journal separately from connection failures", async () => {
    native({ app_ping: () => ({ ...health, journalReady: false }) })
    render(<App />)
    expect(await screen.findByText("Journal unavailable")).toBeVisible()
    expect(screen.queryByText("Ready")).toBeNull()
    expect(screen.queryByText("Browser preview")).toBeNull()
  })

  it("sends flat path and watchedRoot arguments and displays native reason fields", async () => {
    const invoke = native({
      check_path_safety: () => ({
        allowed: false,
        reason: { kind: "pathTooLong", length: 4999, limit: 4000 },
        warnings: [],
      }),
    })
    const user = userEvent.setup()
    render(<App />)
    await user.click(screen.getByRole("button", { name: /Open inspector/ }))
    await user.type(screen.getByLabelText(/Watched folder/), "/home/me")
    await user.type(screen.getByLabelText("File or folder path"), "/home/me/demo.txt")
    expect(await screen.findByText("pathTooLong")).toBeVisible()
    expect(screen.getByText(/4999.*4000/)).toBeVisible()
    expect(invoke).toHaveBeenCalledWith("check_path_safety", { path: "/home/me/demo.txt", watchedRoot: "/home/me" })
    await user.click(screen.getByRole("tab", { name: "Overview" }))
    expect(screen.getByLabelText(/Watched folder/)).toHaveValue("/home/me")
  })

  it("does not let a slow success overwrite the latest blocked path", async () => {
    let finish!: (result: SafetyCheckResult) => void
    const pending = new Promise<SafetyCheckResult>(resolve => { finish = resolve })
    const invoke = native({
      check_path_safety: ({ path }) => path === "/etc/passwd"
        ? { allowed: false, reason: { kind: "protectedOsSubtree", matchedSubtree: "/etc" }, warnings: [] }
        : pending,
    })
    const user = userEvent.setup()
    render(<App />)
    await user.click(screen.getByRole("button", { name: /invoice/ }))
    await waitFor(() => expect(invoke).toHaveBeenCalledWith("check_path_safety", {
      path: "C:\\Users\\me\\Downloads\\invoice.pdf",
    }))
    await user.click(screen.getByRole("button", { name: /passwd/ }))
    expect(await screen.findByText("Blocked")).toBeVisible()
    await act(async () => finish({ allowed: true, warnings: [] }))
    expect(screen.getByText("Blocked")).toBeVisible()
    expect(screen.queryByText("Allowed")).toBeNull()
  })

  it("shows an engine-reported project marker outside the path and clears it on recheck", async () => {
    native({
      check_path_safety: ({ path }) => path === "/home/me/work/report.pdf" ? {
        allowed: false,
        reason: { kind: "insideCodeProject", projectRoot: "/home/me/work", marker: ".hg" },
        warnings: [],
      } : {
        allowed: true,
        warnings: [{ kind: "metadataLossRiskCrossVolume", detail: "Review the destination volume." }],
      },
    })
    const user = userEvent.setup()
    render(<App />)
    await user.click(screen.getByRole("tab", { name: "Overview" }))
    await user.keyboard("{ArrowRight}")
    expect(screen.getByRole("tab", { name: "Safety Inspector" })).toHaveFocus()
    const input = screen.getByLabelText("File or folder path")
    await user.type(input, "/home/me/work/report.pdf{Enter}")
    expect(await screen.findByText("Blocked")).toBeVisible()
    expect(input).toHaveFocus()
    expect(screen.getByRole("button", { name: "Root details" })).toHaveTextContent("/")
    expect(screen.getByRole("button", { name: "Subtree details" })).toHaveTextContent("home/me/work")
    expect(screen.getByRole("button", { name: "Leaf details" })).toHaveTextContent("report.pdf")
    await user.click(screen.getByRole("button", { name: "Marker details" }))
    expect(screen.getByText("/home/me/work · .hg")).toBeVisible()
    await user.click(screen.getByRole("button", { name: /invoice.pdf/ }))
    expect(await screen.findByText("Review the destination volume.")).toBeVisible()
    expect(screen.queryByText(/\.hg/)).toBeNull()
    expect(screen.getByRole("button", { name: "Root details" })).toHaveTextContent("C:\\")
  })

  it("opens a ledger entry and reads a fresh page on refresh", async () => {
    const invoke = native()
    const user = userEvent.setup()
    render(<App />)
    await user.click(screen.getByRole("button", { name: "Open ledger" }))
    await user.click(await screen.findByRole("button", { name: /Downloads/ }))
    expect(screen.getByText(batch.batchId)).toBeVisible()
    expect(screen.getByText(/0 failed · 0 for review/)).toBeVisible()
    await user.click(screen.getByRole("button", { name: "Refresh" }))
    await waitFor(() => expect(invoke.mock.calls.filter(([name, args]) =>
      name === "list_history_batches" && args.limit === 12)).toHaveLength(2))
    expect(await screen.findByText(batch.watchedRoot)).toBeVisible()
  })

  it("limits journal pages and restarts pagination for a search", async () => {
    const invoke = native({
      list_history_batches: ({ query }) => query ? { batches: [], total: 0 } : { batches: [batch], total: 13 },
    })
    const user = userEvent.setup()
    render(<App />)
    await user.click(screen.getByRole("tab", { name: "Undo Ledger" }))
    await user.click(await screen.findByRole("button", { name: "Next page" }))
    await waitFor(() => expect(invoke).toHaveBeenCalledWith("list_history_batches", { offset: 12, limit: 12 }))
    await user.type(screen.getByRole("searchbox"), "receipts")
    expect(await screen.findByText(/No batches match/)).toBeVisible()
    expect(invoke).toHaveBeenCalledWith("list_history_batches", { limit: 12, offset: 0, query: "receipts" })
  })

  it("surfaces every native rejection without switching to the browser simulation", async () => {
    native({
      app_ping: () => Promise.reject({ code: "Internal", message: "Engine stopped" }),
      list_history_batches: () => Promise.reject(new Error("Journal locked")),
      check_path_safety: () => Promise.reject("Inspection failed"),
    })
    const user = userEvent.setup()
    render(<App />)
    expect(await screen.findByText("Internal · Engine stopped")).toBeVisible()
    expect(await screen.findByText("Journal locked")).toBeVisible()
    await user.click(screen.getByRole("button", { name: /invoice/ }))
    expect(await screen.findByText("Inspection failed")).toBeVisible()
    expect(screen.getAllByRole("alert")).toHaveLength(3)
    expect(screen.queryByText("Browser preview")).toBeNull()
    expect(screen.queryByText("Allowed")).toBeNull()
  })

  it("blocks nested subfolder files beneath a watched root in browser preview parity", async () => {
    const user = userEvent.setup()
    render(<App />)
    await user.click(screen.getByRole("tab", { name: "Safety Inspector" }))
    await user.type(screen.getByLabelText(/Watched folder/), "/home/u/Downloads")
    await user.type(screen.getByLabelText("File or folder path"), "/home/u/Downloads/sub/file.pdf")
    expect(await screen.findByText("notTopLevelLooseFile")).toBeVisible()
    expect(screen.getByText("Blocked")).toBeVisible()
  })

  it("blocks root-only and protected watched roots in browser preview parity", () => {
    expect(previewSafetyCheck({ path: "/foo.pdf", watchedRoot: "/" })).toEqual({
      allowed: false,
      reason: { kind: "rootDirectoryNotWatchable", matchedRoot: "/" },
      warnings: [],
    })
    expect(previewSafetyCheck({ path: "C:\\foo.pdf", watchedRoot: "C:\\" })).toEqual({
      allowed: false,
      reason: { kind: "rootDirectoryNotWatchable", matchedRoot: "C:\\" },
      warnings: [],
    })
    expect(
      previewSafetyCheck({ path: "\\\\server\\share\\foo.pdf", watchedRoot: "\\\\server\\share" }),
    ).toEqual({
      allowed: false,
      reason: { kind: "rootDirectoryNotWatchable", matchedRoot: "\\\\server\\share" },
      warnings: [],
    })
    expect(previewSafetyCheck({ path: "/etc/hosts", watchedRoot: "/etc" })).toEqual({
      allowed: false,
      reason: { kind: "protectedOsSubtree", matchedSubtree: "/etc" },
      warnings: [],
    })
  })
})

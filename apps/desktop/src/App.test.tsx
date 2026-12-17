import "@testing-library/jest-dom/vitest"
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"
import App from "./App"
import { checkPathSafety } from "./lib/ipc"
import { previewSafetyCheck } from "./lib/preview"
import type { AppPingResponse, BatchSummary } from "./lib/types"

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
    await user.click(screen.getByRole("button", { name: "More tools" }))
    await user.click(screen.getByRole("button", { name: "Receipts" }))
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
    await user.click(screen.getByRole("button", { name: "More tools" }))
    await user.click(screen.getByRole("button", { name: "Clean up" }))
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
    await user.click(screen.getByRole("button", { name: "More tools" }))
    await user.click(screen.getByRole("button", { name: "Split PDF" }))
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
    await user.click(screen.getByRole("button", { name: /^Inbox/ }))
    await user.click((await screen.findAllByRole("button", { name: /Why this name/ }))[0]!)
    expect(screen.getByText("Boarding pass")).toBeVisible()
    await user.click(screen.getByLabelText("Select /docs/report.txt"))
    await user.click(screen.getByRole("button", { name: /Apply to 1/ }))
    expect(invoke).toHaveBeenCalledWith("execute_batch", { items: ["p1"] })
    await user.click(await screen.findByLabelText("Select all (1)"))
    await user.click(screen.getByRole("button", { name: "Skip" }))
    expect(invoke).toHaveBeenCalledWith("reject_proposals", { items: ["p2"] })
    expect(await screen.findByText(/all caught up/)).toBeVisible()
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
    await user.click(screen.getByRole("button", { name: "History" }))
    await user.click(await screen.findByRole("button", { name: /Downloads/ }))
    await user.click(await screen.findByRole("button", { name: "Undo group" }))
    expect(await screen.findByRole("dialog")).toHaveTextContent(/edited PDF/i)
    expect(screen.queryByRole("button", { name: "Restore modified file" })).toBeNull()
  })

  it("confirms single and bulk history deletion separately without undoing files", async () => {
    const invoke = native({ get_batch_details: () => ({ operations: [] }), delete_history: () => 1 })
    const user = userEvent.setup()
    render(<App />)
    await user.click(screen.getByRole("button", { name: "History" }))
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
    await user.click(screen.getByRole("button", { name: "History" }))
    await user.click(await screen.findByRole("button", { name: /Downloads/ }))
    await user.click(await screen.findByRole("button", { name: "Undo group" }))
    expect(await screen.findByRole("dialog")).toHaveTextContent("The original name is taken")
    expect(invoke.mock.calls.some(([name]) => name === "undo_operation")).toBe(false)
    await user.click(screen.getByRole("button", { name: "Restore with a new name" }))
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
    await user.click(screen.getByRole("button", { name: "Search" }))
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

  it("lets people turn year folders on and back off in Settings", async () => {
    const settings = { defaultSettleMs: 2000, minimizeToTray: true, organizeByYear: false }
    const invoke = native({
      get_settings: () => ({ settings }),
      update_settings: ({ patch }) => ({ settings: { ...settings, ...(patch as object) } }),
      list_watched_folders: () => ({ folders: [], status: { active: [], paused: false } }),
      get_hardware_profile: () => ({ totalRamMb: 16000 }),
      ai_status: () => ({ paused: { all: false } }),
      list_model_packs: () => ({ packs: [] }),
    })
    const user = userEvent.setup()
    render(<App />)
    await user.click(screen.getByRole("button", { name: "Settings" }))
    const toggle = await screen.findByRole("switch", { name: "Organize by year" })
    expect(toggle).not.toBeChecked()
    await user.click(toggle)
    expect(invoke).toHaveBeenCalledWith("update_settings", { patch: { organizeByYear: true } })
    expect(toggle).toBeChecked()
    await user.click(toggle)
    expect(invoke).toHaveBeenCalledWith("update_settings", { patch: { organizeByYear: false } })
    expect(toggle).not.toBeChecked()
  })

  it("starts in review mode and never downloads a pack just by opening settings", async () => {
    const invoke = native({
      list_watched_folders: () => ({ folders: [], status: { active: [], paused: false } }),
      get_settings: () => ({ settings: { defaultSettleMs: 2000, minimizeToTray: true, organizeByYear: false } }),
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
    await user.click(screen.getByRole("button", { name: "Settings" }))
    expect(await screen.findByText(/Read scanned documents/)).toBeVisible()
    expect(screen.queryByText(/Tier 2|Worker health/)).toBeNull()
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
      get_settings: () => ({ settings: { defaultSettleMs: 2000, minimizeToTray: true, organizeByYear: false } }),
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
    await user.click(screen.getByRole("button", { name: "Settings" }))
    expect(await screen.findByRole("progressbar")).toHaveAttribute("value", "45")
    expect(screen.getByRole("button", { name: "Resume AI" })).toBeVisible()
    await user.click(screen.getByRole("button", { name: "More tools" }))
    await user.click(screen.getByRole("button", { name: "Split PDF" }))
    await user.click(screen.getByRole("button", { name: "Settings" }))
    await user.click(screen.getByRole("button", { name: "Cancel download" }))
    expect(invoke).toHaveBeenCalledWith("cancel_model_download", { packId: "smolvlm" })
  })

  it("keeps native actions disabled in a browser and leaves diagnostic controls out", () => {
    render(<App />)
    expect(screen.getByRole("button", {name:"Choose folder"})).toBeDisabled()
    expect(screen.queryByText(/practice folder|Safety Inspector|Engine connected|Re-ping/)).toBeNull()
    expect(screen.queryByRole("button", {name:"Split PDF"})).toBeNull()
  })

  it("scans only on request, explains suggestions and previews templates without moving files", async () => {
    const proposal = {
      fileId: "sample", sourcePath: "/docs/raw.txt", proposedDestPath: "/docs/Acme.txt",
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
    await user.click(screen.getByRole("button", { name: "Rename" }))
    await user.click(screen.getByText("Options"))
    await user.click(screen.getByLabelText(/Include subfolders/))
    expect(invoke.mock.calls.some(([name]) => name === "scan_folder")).toBe(false)
    await user.click(screen.getByRole("button", { name: "Choose folder" }))
    expect(invoke).toHaveBeenCalledWith("scan_folder", { folderPath: "/docs", recursive: true, previewMode: "rename" })
    expect(screen.queryByRole("region", { name: "Destination folders" })).toBeNull()
    await user.click(await screen.findByText("1 skipped"))
    expect(screen.getByText(/Still downloading/)).toBeVisible()
    await user.click(screen.getByRole("button", { name: /Why this name/ }))
    expect(screen.getByText("Supplier ACME")).toBeVisible()
    expect(screen.getByText("Replaced an invalid character.")).toBeVisible()
    await user.click(screen.getByText("Customize names"))
    await user.clear(screen.getByLabelText("Name template"))
    await user.paste("{invalid}.{ext}")
    expect(await screen.findByText(/Unknown field/)).toBeVisible()
    expect(screen.getByRole("button", { name: "Preview template" })).toBeDisabled()
    expect(screen.getByRole("checkbox", { name: /Select all/ })).toBeDisabled()
    await user.clear(screen.getByLabelText("Name template"))
    await user.paste("{vendor}.{ext}")
    await user.click(screen.getByRole("button", { name: "Preview template" }))
    expect(invoke).toHaveBeenCalledWith("preview_rename", { paths: ["/docs/raw.txt"], template: "{vendor}.{ext}" })
    expect(await screen.findByText("Acme.txt")).toBeVisible()
    await user.click(screen.getByRole("checkbox", { name: /Select all/ }))
    await user.click(screen.getByRole("button", { name: "Name from content" }))
    expect(await screen.findByText("Acme Invoice.txt")).toBeVisible()
    expect(screen.getByRole("button", { name: "Apply changes" })).toBeDisabled()
    expect(invoke).toHaveBeenCalledWith("suggest_content_name", { fileId: "sample" })
    await user.click(screen.getByRole("button", { name: "Use automatic names" }))
    expect(screen.getByText("Acme.txt")).toBeVisible()
    await user.click(screen.getByRole("button", {name:"Start over"}))
    expect(screen.queryByText("Acme.txt")).toBeNull()
    expect(invoke.mock.calls.some(([name]) => name === "execute_batch")).toBe(false)
  })

  it("shows a failed scan and lets you retry without creating practice files", async () => {
    const invoke = native({
      pick_folder: () => "/docs",
      scan_folder: () => Promise.reject({ code: "WorkerTimeout", message: "Please retry" }),
    })
    const user = userEvent.setup()
    render(<App />)
    await user.click(screen.getByRole("button", {name:"Choose folder"}))
    expect(await screen.findByRole("alert")).toHaveTextContent("Please retry")
    expect(invoke).not.toHaveBeenCalledWith("create_practice_folder", expect.anything())
    expect(screen.getByRole("button", {name:"Choose folder"})).toBeEnabled()
  })

  it("keeps the original name in Organize and excludes conflicting suggestions from approval", async () => {
    const items = ["photo.jpg", "photo (2).jpg"].map((name, i) => ({
      fileId: String(i), sourcePath: `/inbox/${i}/photo.jpg`, proposedDestPath: `/inbox/Photos/${name}`,
      confidenceBand: "high", warnings: [],
      decisionTrace: { tokens: [], evidence: [], validationWarnings: [], sanitizationNotes: [] },
    }))
    const invoke = native({
      pick_folder: () => "/inbox",
      scan_folder: () => ({ scanId: "1", proposals: items, skipped: [] }),
      execute_batch: () => ({ succeeded: [{ proposal: items[0] }], failed: [] }),
    })
    const user = userEvent.setup()
    render(<App />)
    await user.click(screen.getByRole("button", { name: "Choose folder" }))
    expect(invoke).toHaveBeenCalledWith("scan_folder", { folderPath: "/inbox", recursive: false, previewMode: "organize" })
    await user.click(await screen.findByLabelText("Select all (1)"))
    expect(screen.queryByRole("button", { name: /Edit name|Name from content/ })).toBeNull()
    await user.click(screen.getByRole("button", { name: "Apply to 1 file" }))
    expect(invoke).toHaveBeenCalledWith("execute_batch", { items: ["0"] })
  })

  it("dismisses file options on Escape or when switching actions", async () => {
    native()
    const user = userEvent.setup()
    render(<App />)
    const trigger = screen.getByText("Options")
    await user.click(trigger)
    const recursive = screen.getByLabelText(/Include subfolders/)
    await user.click(recursive)
    await user.keyboard("{Escape}")
    expect(recursive).not.toBeVisible()
    expect(trigger).toHaveFocus()
    await user.click(trigger)
    await user.click(screen.getByRole("button", { name: "Rename" }))
    expect(recursive).not.toBeVisible()
  })

  it("groups actual destinations and limits approval to the chosen folder", async () => {
    const files = ["Travel", "Photos", "Travel"].map((dir,i) => ({
      fileId: String(i), sourcePath: "/inbox/"+i+".txt", proposedDestPath: "/inbox/"+dir+"/New"+i+".txt",
      confidenceBand:"high", decisionTrace: {tokens:[], evidence:[], validationWarnings:[], sanitizationNotes:[]}, warnings:[]
    }))
    const invoke = native({
      pick_files: () => files.map(f=>f.sourcePath),
      preview_shell_selection: () => files,
      execute_batch: () => ({succeeded:[{proposal:files[1],destPath:"/inbox/Photos/New1.txt"}], failed:[]})
    })
    const user = userEvent.setup()
    render(<App/>)
    await user.click(screen.getByRole("button",{name:"Both"}))
    await user.click(screen.getByRole("button",{name:"Select files"}))
    expect(invoke).toHaveBeenCalledWith("preview_shell_selection", { paths: files.map(f=>f.sourcePath), previewMode: "both" })
    await user.click(await screen.findByLabelText("Select all (3)"))
    await user.click(screen.getByRole("button",{name:/Photos 1 file/}))
    expect(screen.getByRole("button",{name:"Apply changes"})).toBeDisabled()
    expect(screen.queryByText("New0.txt")).toBeNull()
    await user.click(screen.getByLabelText("Select all (1)"))
    await user.click(screen.getByRole("button",{name:"Apply to 1 file"}))
    expect(invoke).toHaveBeenCalledWith("execute_batch",{items:["1"]})
    expect(await screen.findByText("1 file organized")).toBeVisible()
    expect(screen.getByText("New0.txt")).toBeVisible()
  })

  it("leaves failed changes for review and shows the actual saved name on success", async () => {
    const items = ["one", "two"].map((fileId) => ({
      fileId, sourcePath: "/docs/" + fileId + ".pdf", proposedDestPath: "/docs/Bills/2026/" + fileId + ".pdf",
      confidenceBand: "high", warnings: [],
      decisionTrace: { tokens: [], evidence: [], validationWarnings: [], sanitizationNotes: [] },
    }))
    const invoke = native({
      pick_folder: () => "/docs",
      scan_folder: () => ({ scanId: "1", proposals: items, skipped: [] }),
      execute_batch: ({ items: ids }) => (ids as string[]).length === 2
        ? { succeeded: [{ proposal: items[0] }], failed: ["File two is busy"] }
        : { succeeded: [{ proposal: items[1], destPath: "/docs/Bills/2026/two-1.pdf" }], failed: [] },
    })
    const user = userEvent.setup()
    render(<App />)
    await user.click(screen.getByRole("button", { name: "Choose folder" }))
    expect(await screen.findByText("Bills / 2026")).toBeVisible()
    await user.click(screen.getByLabelText("Select all (2)"))
    await user.click(screen.getByRole("button", { name: "Apply to 2 files" }))
    expect(await screen.findByRole("alert")).toHaveTextContent("File two is busy")
    expect(screen.queryByLabelText("Select /docs/one.pdf")).toBeNull()
    await user.click(screen.getByLabelText("Select /docs/two.pdf"))
    await user.click(screen.getByRole("button", { name: "Apply to 1 file" }))
    expect(invoke).toHaveBeenCalledWith("execute_batch", { items: ["two"] })
    expect(await screen.findByText("two-1.pdf")).toBeVisible()
    expect(screen.queryByRole("alert")).toBeNull()
  })

  it("keeps rule tests separate from saving and requires confirmation to delete a rule", async () => {
    let rules: unknown[] = []
    const invoke = native({
      pick_folder: () => "/docs",
      scan_folder: () => ({scanId: "scan", proposals: [], skipped: []}),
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
    await user.click(screen.getByRole("button", { name: "Choose folder" }))
    await user.click(screen.getByRole("button", { name: "Rules" }))
    expect(await screen.findByRole("dialog")).toBeVisible()
    await user.type(screen.getByLabelText("Rule name"), "Trips")
    await user.type(screen.getByLabelText("Target subfolder"), "Travel")
    expect(screen.getByRole("button", { name: "Preview rule" })).toBeDisabled()
    await user.type(screen.getByLabelText("Extensions"), ".PDF, txt")
    await user.click(screen.getByRole("button", { name: "Preview rule" }))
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

  it("persists theme and motion preferences and supports keyboard navigation", async () => {
    const user = userEvent.setup()
    const app = render(<App />)
    await user.click(screen.getByRole("button", { name: "Dark theme" }))
    await user.click(screen.getByRole("button", {name:"Settings"}))
    await user.click(screen.getByRole("switch", { name: /Reduce motion/ }))
    app.unmount()
    render(<App />)
    expect(document.documentElement).toHaveAttribute("data-theme", "dark")
    expect(document.documentElement).toHaveAttribute("data-motion", "reduced")
    await user.click(screen.getByRole("button", { name: "Light theme" }))
    expect(document.documentElement).toHaveAttribute("data-theme", "light")
    await user.click(screen.getByRole("button", {name:"Files"}))
    await user.keyboard("{ArrowDown}")
    expect(screen.getByRole("button", {name:"Inbox"})).toHaveFocus()
  })

  it("checks availability quietly and displays recent changes", async () => {
    const invoke = native()
    render(<App />)
    expect(await screen.findByText("Downloads")).toBeVisible()
    expect(invoke).toHaveBeenCalledWith("app_ping", {})
    expect(invoke).toHaveBeenCalledWith("list_history_batches", {limit:3, offset:0})
    expect(screen.queryByText(/Engine connected|Ping latency/)).toBeNull()
  })

  it("warns if undo is unavailable", async () => {
    native({app_ping:()=>({...health,journalReady:false})})
    render(<App/>)
    expect(await screen.findByRole("alert")).toHaveTextContent("History is unavailable")
  })

  it("retains native path protections without displaying path test controls", async () => {
    const invoke = native({check_path_safety: () => ({
      allowed:false, reason:{kind:"pathTooLong",length:4999,limit:4000},warnings:[]
    })})
    const request={path:"/home/me/demo.txt",watchedRoot:"/home/me"}
    expect((await checkPathSafety(request)).reason).toMatchObject({kind:"pathTooLong",length:4999})
    expect(invoke).toHaveBeenCalledWith("check_path_safety", request)
  })

  it("opens a ledger entry and reads a fresh page on refresh", async () => {
    const invoke = native()
    const user = userEvent.setup()
    render(<App />)
    await user.click(screen.getByRole("button", { name: "History" }))
    await user.click(await screen.findByRole("button", { name: /Downloads/ }))
    expect(screen.queryByText(batch.batchId)).toBeNull()
    expect(screen.getByText(/0 failed · 0 for review/)).toBeVisible()
    await user.click(screen.getByRole("button", { name: "Refresh" }))
    await waitFor(() => expect(invoke.mock.calls.filter(([name, args]) =>
      name === "list_history_batches" && args.limit === 12)).toHaveLength(2))
    expect((await screen.findAllByText(batch.watchedRoot))[0]).toBeVisible()
  })

  it("limits journal pages and restarts pagination for a search", async () => {
    const invoke = native({
      list_history_batches: ({ query }) => query ? { batches: [], total: 0 } : { batches: [batch], total: 13 },
    })
    const user = userEvent.setup()
    render(<App />)
    await user.click(screen.getByRole("button", { name: "History" }))
    await user.click(await screen.findByRole("button", { name: "Next page" }))
    await waitFor(() => expect(invoke).toHaveBeenCalledWith("list_history_batches", { offset: 12, limit: 12 }))
    await user.type(screen.getByRole("searchbox"), "receipts")
    expect(await screen.findByText(/No changes match/)).toBeVisible()
    expect(invoke).toHaveBeenCalledWith("list_history_batches", { limit: 12, offset: 0, query: "receipts" })
  })

  it("surfaces every native rejection without switching to the browser simulation", async () => {
    native({
      app_ping: () => Promise.reject({ code: "Internal", message: "Engine stopped" }),
      list_history_batches: () => Promise.reject(new Error("Journal locked")),
      check_path_safety: () => Promise.reject("Inspection failed"),
    })
    render(<App />)
    expect(await screen.findByText("Engine stopped")).toBeVisible()
    expect(await screen.findByText("Journal locked")).toBeVisible()
    await expect(checkPathSafety({path:"/invoice.pdf"})).rejects.toBe("Inspection failed")
    expect(screen.getAllByRole("alert")).toHaveLength(2)
  })

  it("blocks nested files beneath a watched folder in browser preview", () => {
    expect(previewSafetyCheck({path:"/home/u/Downloads/sub/file.pdf",watchedRoot:"/home/u/Downloads"}).reason?.kind).toBe("notTopLevelLooseFile")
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

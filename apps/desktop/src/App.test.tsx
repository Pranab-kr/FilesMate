import "@testing-library/jest-dom/vitest"
import { act, cleanup, render, screen, waitFor } from "@testing-library/react"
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

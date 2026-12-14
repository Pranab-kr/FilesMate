import { invoke } from "@tauri-apps/api/core"
import type { AnalyzedDocument, AssistantStatus, PdfPreview, Summary } from "./types"
import { previewSafetyCheck } from "./preview"
import type {
  AppPingResponse,
  CheckPathSafetyRequest,
  ListHistoryBatchesRequest,
  ListHistoryBatchesResponse,
  PracticeFolder,
  Proposal,
  Rule,
  RuleDraft,
  SafetyCheckResult,
  ScanResult,
  SearchFilters,
  SearchResponse,
  ModelPackStatus,
  DirectoryEntry, Inspector, OperationRecord, Settings, UndoOptions, UndoReport,
  WatchFolder, WatchMode, WatchStatus, WorkerHealth,
} from "./types"

export function isBrowserPreview() {
  return typeof window !== "undefined" && !("__TAURI_INTERNALS__" in window)
}

// Select the transport before dispatch. A native rejection must always reach the UI.
export async function appPing(): Promise<AppPingResponse> {
  if (!isBrowserPreview()) return invoke<AppPingResponse>("app_ping", {})
  return {
    appVersion: "0.1.0",
    coreVersion: "0.1.0",
    platform: /Linux/i.test(navigator.userAgent) ? "linux" : "windows",
    journalReady: true,
  }
}

export async function checkPathSafety(request: CheckPathSafetyRequest): Promise<SafetyCheckResult> {
  if (!isBrowserPreview()) return invoke<SafetyCheckResult>("check_path_safety", { ...request })
  return previewSafetyCheck(request)
}

export async function listHistoryBatches(
  request: ListHistoryBatchesRequest,
): Promise<ListHistoryBatchesResponse> {
  if (!isBrowserPreview()) {
    return invoke<ListHistoryBatchesResponse>("list_history_batches", { ...request })
  }
  return { batches: [], total: 0 }
}

export function scanFolder(folderPath: string, recursive: boolean) {
  return invoke<ScanResult>("scan_folder", { folderPath, recursive })
}

export function pickFolder() {
  return invoke<string | null>("pick_folder", {})
}

export type ShellRequest = { action: "ask" | "smart-rename" | "organize"; paths: string[] }
export const takeShellRequests = () => invoke<ShellRequest[]>("take_shell_requests")
export const previewShell = (paths: string[], template?: string) =>
  invoke<Proposal[]>("preview_shell_selection", { paths, template })
export const setContextMenu = (manager: string, enabled: boolean) =>
  invoke<void>("set_context_menu", { manager, enabled })

type Totals = Record<string, string>
export type Spending = {
  receiptCount: number; skipped: number
  byCurrency: {
    currency: string; total: string; categories: Totals; months: Totals; vendors: Totals
    receipts: { sourcePath: string; date: string; vendor: string; category: string; amount: string }[]
  }[]
}
export type Filter = { fromDate?: string; toDate?: string; folderFilter?: string }
export const spending = (filter: Filter) => invoke<Spending>("get_spending_insights", filter)
export async function exportSpending(filter: Filter, zip: boolean, includeUtf8Bom: boolean) {
  const destinationPath = await invoke<string | null>("pick_export_path", { zip })
  if (!destinationPath) return
  if (zip) await invoke("export_tax_pack_zip", { ...filter, destinationPath })
  else await invoke("export_receipts_csv", { ...filter, destinationPath, includeUtf8Bom })
  return destinationPath
}
export type CleanupScan = {
  scanId: string; skipped: number; totalReclaimableBytes: number
  groups: { kind: "duplicates" | "photos" | "installer" | "large"
    items: { path: string; size: number; ageDays: number; pixels: number; sharpness: number }[] }[]
}
export const scanCleanup = (folder: string, ageDays: number, minBytes: number) =>
  invoke<CleanupScan>("scan_cleanup_candidates", { folderPaths: [folder], ageDays, minBytes })
export const trashCleanup = (scanId: string, paths: string[]) =>
  invoke<{ trashedCount: number; failed: string[] }>("trash_cleanup_items", { scanId, paths, confirmed: true })
export const organizeDuplicates = (scanId: string, paths: string[]) =>
  invoke<{ moved: number; failed: number }>("organize_duplicates", { scanId, paths })

export function createPracticeFolder(parentDir?: string) {
  return invoke<PracticeFolder>("create_practice_folder", parentDir ? { parentDir } : {})
}

export function previewRename(paths: string[], template: string) {
  return invoke<{ previews: Proposal[] }>("preview_rename", { paths, template })
}

export function listRules() {
  return invoke<{ rules: Rule[] }>("list_rules", {})
}

export function testRule(rule: RuleDraft, folderPath: string) {
  return invoke<{ matches: Proposal[] }>("test_rule_against_folder", { rule, folderPath })
}

export function saveRule(rule: RuleDraft) {
  return invoke<{ rule: Rule }>("upsert_rule", { rule })
}

export function deleteRule(ruleId: string) {
  return invoke<{ deleted: boolean }>("delete_rule", { ruleId })
}

export function reorderRules(orderedRuleIds: string[]) {
  return invoke<{ rules: Rule[] }>("reorder_rules", { orderedRuleIds })
}

export function searchFiles(query: string, mode: "Keyword" | "Semantic" | "Hybrid" = "Hybrid", filters?: SearchFilters, limit?: number) {
  return invoke<SearchResponse>("search_files", { query, mode, filters, limit })
}

export function reindexFolder(folderPath: string, fullRebuild = false) {
  return invoke<{ jobId: string }>("reindex_folder", { folderPath, fullRebuild })
}

export function getHardwareProfile() {
  return invoke<{ cpuCores: number; totalRamMb: number; gpuBackend: "None"; recommendedTier: 1 | 2 }>("get_hardware_profile")
}

export function listModelPacks() {
  return invoke<{ packs: ModelPackStatus[] }>("list_model_packs")
}

export function downloadModelPack(packId: string) {
  return invoke<{ downloadJobId: string }>("download_model_pack", { packId })
}

export function cancelModelDownload(packId: string) {
  return invoke<{ cancelled: boolean }>("cancel_model_download", { packId })
}

export function deleteModelPack(packId: string) {
  return invoke<{ freedBytes: number }>("delete_model_pack", { packId })
}

export const pickFiles = () => invoke<string[]>("pick_files")
export const cancelJob = (jobId: string) => invoke<{ cancelled: boolean }>("cancel_job", { jobId })
export const reviewQueue = () => invoke<{ proposals: Proposal[] }>("list_review_queue")
export const rejectProposals = (items: string[]) => invoke<void>("reject_proposals", { items })
export const executeBatch = (items: string[]) =>
  invoke<{ succeeded: OperationRecord[]; failed: string[] }>("execute_batch", { items })
export const resolveConflict = (operationId: string, customName?: string) =>
  invoke<{ updatedProposal: Proposal }>("resolve_conflict", {
    operationId, strategy: customName === undefined ? "KeepBoth" : "RenameCustom", customName,
  })
export const batchDetails = (batchId: string) => invoke<{ operations: OperationRecord[] }>("get_batch_details", { batchId })
export const undoBatch = (batchId: string, options?: UndoOptions) => invoke<UndoReport>("undo_batch", { batchId, options })
export const undoOperation = (operationId: string, options?: UndoOptions) =>
  invoke<UndoReport>("undo_operation", { operationId, options })
export const listDirectory = (path: string, sortDesc = false) =>
  invoke<{ entries: DirectoryEntry[]; breadcrumb: string[] }>("list_directory", { path, sortDesc })
export const inspectFile = (path: string) => invoke<Inspector>("get_file_inspector", { path })
export const watchedFolders = () => invoke<{ folders: WatchFolder[]; status: WatchStatus }>("list_watched_folders")
export const watcherStatus = () => invoke<{ status: WatchStatus }>("get_watcher_status")
export const watchFolder = (folderPath: string, mode: WatchMode, settleMs: number) =>
  invoke<{ folder: WatchFolder }>("add_watched_folder", { folderPath, mode, settleMs })
export const removeWatch = (folderId: string) => invoke("remove_watched_folder", { folderId })
export const pauseWatcher = (paused: boolean, folderId?: string) =>
  invoke<{ status: WatchStatus }>("set_watcher_paused", { paused, folderId })
export const getSettings = () => invoke<{ settings: Settings }>("get_settings")
export const updateSettings = (patch: Partial<Settings>) => invoke<{ settings: Settings }>("update_settings", { patch })
export const workerHealth = () => invoke<WorkerHealth>("get_worker_health")
export const restartWorker = () => invoke("restart_worker")
export const assistantStatus = () => invoke<AssistantStatus>("assistant_status")
export const askFiles = (question: string, scopePaths: string[]) =>
  invoke<{ requestId: string }>("ask_files_qa", { question, scopePaths })
export const summarizeFiles = (paths: string[]) => invoke<{ summary: Summary }>("summarize_files", { paths })
export const analyzeDocument = (path: string, page: number) => invoke<AnalyzedDocument>("analyze_document", { path, page })
export const parseRule = (prompt: string) =>
  invoke<{ draftRule: RuleDraft; explanation: string; confidence: number }>("parse_nl_rule", { prompt })
export const previewPdf = (pdfPath: string) => invoke<PdfPreview>("split_pdf_preview", { pdfPath })
export const splitPdf = (pdfPath: string, outputDir: string, preview: PdfPreview) =>
  invoke<{ batchId: string; createdPaths: string[] }>("split_pdf_execute", { pdfPath, outputDir, ...preview })

import { invoke } from "@tauri-apps/api/core"
import { previewSafetyCheck } from "./preview"
import type {
  AppPingResponse,
  CheckPathSafetyRequest,
  ListHistoryBatchesRequest,
  ListHistoryBatchesResponse,
  SafetyCheckResult,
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

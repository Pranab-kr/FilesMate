// Tauri DTOs use lower camel case. UUIDv7 identifiers and timestamps are strings.
export interface ApiError {
  code:
    | "PathProtected"
    | "FileNotFound"
    | "FileLocked"
    | "CollisionUnresolved"
    | "UndoConflict"
    | "UnsupportedFilesystem"
    | "ManualReviewRequired"
    | "WorkerTimeout"
    | "WorkerCrashed"
    | "ModelNotInstalled"
    | "InsufficientHardware"
    | "ValidationError"
    | "Cancelled"
    | "Internal"
  message: string
  details?: Record<string, unknown>
}

export interface AppPingResponse {
  appVersion: string
  coreVersion: string
  platform: string
  journalReady: boolean
}

export interface CheckPathSafetyRequest {
  path: string
  watchedRoot?: string
}

export interface SafetyCheckResult {
  allowed: boolean
  reason?: SafetyBlockReason
  warnings: SafetyWarning[]
}

export type SafetyWarning =
  | { kind: "uncertainProjectMarker"; path: string; marker: string }
  | { kind: "metadataLossRiskCrossVolume"; detail: string }

export type SafetyBlockReason =
  | { kind: "rootDirectoryNotWatchable"; matchedRoot: string }
  | { kind: "protectedOsSubtree"; matchedSubtree: string }
  | { kind: "appDataSubtree"; matchedSubtree: string }
  | { kind: "insideCodeProject"; projectRoot: string; marker: string }
  | { kind: "hiddenOrSystemFile" }
  | { kind: "notTopLevelLooseFile" }
  | { kind: "symlinkOrReparsePoint"; detail: string }
  | { kind: "cloudPlaceholderDehydrated" }
  | { kind: "activeDownloadOrTempFile"; pattern: string }
  | { kind: "fileLockedOrUnsettled" }
  | { kind: "zeroByteNewFile" }
  | { kind: "pathEscapesAuthorizedRoot" }
  | { kind: "pathTooLong"; length: number; limit: number }
  | { kind: "invalidUtf8Filename" }
  | { kind: "notRegularFile" }

export interface ListHistoryBatchesRequest {
  limit: number
  offset: number
  query?: string
}

export interface ListHistoryBatchesResponse {
  batches: BatchSummary[]
  total: number
}

export interface BatchRecord {
  batchId: string
  triggerSource: string
  watchedRoot: string
  status: string
  totalOps: number
  committedOps: number
  failedOps: number
  reviewOps: number
  createdAt: string
  completedAt: string | null
  undoneAt: string | null
}

export type BatchSummary = BatchRecord

export interface OperationRecord {
  opId: string
  batchId: string
  seqNo: number
  opKind: string
  status: string
  sourcePath: string
  destPath: string
  restoredPath: string | null
  sourceBlake3: string | null
  isCrossDevice: boolean
  proposal: Proposal
  decisionTrace: DecisionTrace
  conflictReason: string | null
  committedAt: string | null
  undoneAt: string | null
}

export interface UndoOptions {
  allowModified: boolean
  onSourceConflict: "skip" | "restoreWithSuffix"
}

export interface UndoReport {
  batchId: string
  restored: UndoRestoredItem[]
  removedEmptyDirs: string[]
  conflicts: UndoConflictItem[]
  failed: UndoFailedItem[]
  batchFinalStatus: string
}

export interface UndoRestoredItem {
  opId: string
  fromDestPath: string
  restoredToPath: string
  usedSuffixFallback: boolean
  wasModifiedSinceMove: boolean
}

export interface UndoConflictItem {
  opId: string
  sourcePath: string
  destPath: string
  conflict: UndoConflict
}

export type UndoConflict =
  | { kind: "alreadyUndone" }
  | { kind: "destinationMissing" }
  | { kind: "destinationIsSymlinkOrReparse" }
  | { kind: "destinationReplacedByDirectory" }
  | { kind: "destinationModified"; expectedBlake3: string; actualBlake3: string }
  | { kind: "sourceOccupied"; existingPath: string }
  | { kind: "dirNotEmpty" }
  | { kind: "dirNotCreatedByFilesMate" }
  | { kind: "requiresManualReview"; reason: string }

export interface UndoFailedItem {
  opId: string
  sourcePath: string
  destPath: string
  errorMessage: string
}

export type FileCategory =
  | "invoice" | "receipt" | "bankStatement" | "taxDocument" | "contract"
  | "idDocument" | "ticket" | "resume" | "studyMaterial" | "document"
  | "screenshot" | "photo" | "graphic" | "spreadsheet" | "presentation"
  | "ebook" | "installer" | "archive" | "audio" | "video" | "code" | "other"

export type RoutingDecision = "autoApply" | "holdForReview" | "leaveUntouched" | "blockedSafety"
export type EvidenceSource =
  | "userRule" | "learnedHabit" | "knownDocumentPattern" | "downloadOrigin"
  | "onnxClassifier" | "ocrText" | "semanticNeighbor" | "localLlm" | "fileMetadata"

export interface TraceToken {
  tokenName: string
  rawValue: string
  renderedValue: string
  source: EvidenceSource
  matchedSnippet: string | null
  ruleId: string | null
}

export interface DecisionTrace {
  traceVersion: number
  pipelineTiersUsed: number[]
  modelVersions: { packId: string; version: string; backend: string }[]
  selectedCategory: FileCategory
  categoryCandidates: { category: FileCategory; score: number }[]
  calibratedConfidence: number
  routingDecision: RoutingDecision
  evidence: { source: EvidenceSource; label: string; detail: string; weight: number }[]
  calibrationFactors: { feature: string; impact: number; explanation: string }[]
  extractedFields: {
    vendorOrSender: string | null
    documentDate: string | null
    referenceId: string | null
    amountCurrency: string | null
  }
  namingTemplate: string
  tokens: TraceToken[]
  sanitizationNotes: string[]
  validationWarnings: string[]
  totalElapsedMs: number
}

export type ConfidenceBand = "high" | "medium" | "low"

export interface Proposal {
  fileId: string
  sourcePath: string
  proposedDestPath: string
  category: FileCategory
  confidence: number
  confidenceBand: ConfidenceBand
  routingDecision: RoutingDecision
  decisionTrace: DecisionTrace
  warnings: SafetyWarning[]
  ruleId: string | null
}

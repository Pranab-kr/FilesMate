import type { CheckPathSafetyRequest, SafetyBlockReason, SafetyCheckResult } from "./types"

function isWindowsStylePath(raw: string): boolean {
  return /^(?:[a-z]:[\\/]|\\\\)/i.test(raw)
}

function normalizePath(raw: string, windows: boolean): string {
  const cleaned = windows ? raw.replaceAll("\\", "/").toLowerCase() : raw
  return cleaned.replace(/\/+$/, "")
}

function isRootOnlyPath(raw: string): boolean {
  const windows = isWindowsStylePath(raw)
  const trimmed = raw.trim()
  if (!trimmed) return true
  const value = normalizePath(trimmed, windows)
  return (
    !value ||
    /^\/(?:\.(?:\/|$))+$|^[a-z]:(?:\/\.)*?$|^\/\/[^/]+\/[^/]+(?:\/\.)*$/i.test(value)
  )
}

function checkProtectedSubtrees(raw: string, value: string, windows: boolean): SafetyBlockReason | null {
  const system = windows
    ? /^[a-z]:\/(?:windows|program files(?: \(x86\))?|programdata|recovery|\$recycle\.bin|system volume information|users\/default|perflogs)(?=\/|$)/
    : /^\/(?:bin|sbin|usr|etc|lib|lib64|boot|proc|sys|dev|run|var|opt|srv|root|snap|nix|lost\+found)(?=\/|$)/
  const match = value.match(system)
  if (match) return { kind: "protectedOsSubtree", matchedSubtree: raw.slice(0, match[0].length) }
  const data = value.match(/\/(?:\.ssh|\.gnupg|\.config|\.cache|\.local\/(?:state|share)|appdata)(?=\/|$)/)
  if (data) return { kind: "appDataSubtree", matchedSubtree: raw.slice(0, data.index! + data[0].length) }
  const project = value.match(/\/(\.git|\.hg|\.svn)(?=\/|$)/)
  if (project) return { kind: "insideCodeProject", projectRoot: raw.slice(0, project.index), marker: project[1]! }
  if (/\/\./.test(value)) return { kind: "hiddenOrSystemFile" }
  return null
}

// Illustrate a few lexical rules only. The browser has no access to native path metadata.
function previewBlock({ path, watchedRoot }: CheckPathSafetyRequest): SafetyBlockReason | null {
  const windows = isWindowsStylePath(path)
  const value = normalizePath(path, windows)
  if (isRootOnlyPath(path)) {
    return { kind: "rootDirectoryNotWatchable", matchedRoot: path }
  }

  let normRoot: string | null = null
  if (watchedRoot && watchedRoot.trim().length > 0) {
    const rootRaw = watchedRoot.trim()
    if (isRootOnlyPath(rootRaw)) {
      return { kind: "rootDirectoryNotWatchable", matchedRoot: rootRaw }
    }
    const rootWindows = isWindowsStylePath(rootRaw)
    normRoot = normalizePath(rootRaw, rootWindows)
    if ((!rootWindows && !normRoot.startsWith("/")) || normRoot.split("/").includes("..")) {
      return { kind: "pathEscapesAuthorizedRoot" }
    }
    const rootProtected = checkProtectedSubtrees(rootRaw, normRoot, rootWindows)
    if (rootProtected) return rootProtected
  }

  if ((!windows && !value.startsWith("/")) || value.split("/").includes("..")
    || (normRoot && value !== normRoot && !value.startsWith(normRoot + "/"))) {
    return { kind: "pathEscapesAuthorizedRoot" }
  }
  if (normRoot) {
    const rel = value === normRoot ? "" : value.slice(normRoot.length + 1)
    const relSegments = rel.split("/").filter((seg) => seg.length > 0 && seg !== ".")
    if (relSegments.length === 0) {
      return { kind: "notRegularFile" }
    }
    if (relSegments.length > 1) {
      return { kind: "notTopLevelLooseFile" }
    }
  }
  const protectedBlock = checkProtectedSubtrees(path, value, windows)
  if (protectedBlock) return protectedBlock
  const partial = value.match(/\.(?:part|tmp|crdownload|download|opdownload)$/i)
  if (partial) return { kind: "activeDownloadOrTempFile", pattern: partial[0] }
  return null
}

export function previewSafetyCheck(request: CheckPathSafetyRequest): SafetyCheckResult {
  const reason = previewBlock(request)
  return reason
    ? { allowed: false, reason, warnings: [] }
    : { allowed: true, warnings: [] }
}

import type { SafetyBlockReason } from "./types"

export function explainBlock(reason?: SafetyBlockReason | null): string {
  if (!reason) return "The engine blocked this path without providing a reason."
  switch (reason.kind) {
    case "rootDirectoryNotWatchable": return `Choose a folder below the root “${reason.matchedRoot}”.`
    case "protectedOsSubtree": return `“${reason.matchedSubtree}” and its contents are protected by the system policy.`
    case "appDataSubtree": return `“${reason.matchedSubtree}” contains protected application or private data.`
    case "insideCodeProject": return `The ${reason.marker} marker identifies “${reason.projectRoot}” as a code project.`
    case "hiddenOrSystemFile": return "The path contains a hidden or system file or folder."
    case "notTopLevelLooseFile": return "Only files directly inside the watched folder are eligible."
    case "symlinkOrReparsePoint": return `The path contains a symbolic link or reparse point. ${reason.detail}`
    case "cloudPlaceholderDehydrated": return "Download the file from cloud storage before checking it."
    case "activeDownloadOrTempFile": return `The name matches the active download or temporary file pattern “${reason.pattern}”.`
    case "fileLockedOrUnsettled": return "The file is locked or still changing. Try again when writing finishes."
    case "zeroByteNewFile": return "The new file is still empty. Wait for it to finish writing."
    case "pathEscapesAuthorizedRoot": return "Use an absolute path that stays inside the authorized folder."
    case "pathTooLong": return `The path length is ${reason.length}. The limit is ${reason.limit}.`
    case "invalidUtf8Filename": return "The file name contains invalid UTF-8."
    case "notRegularFile": return "This entry is not a regular file."
  }
}

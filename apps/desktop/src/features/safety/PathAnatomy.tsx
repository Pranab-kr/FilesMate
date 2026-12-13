import { useState } from "react"
import { Toggle } from "@base-ui/react/toggle"
import { ToggleGroup } from "@base-ui/react/toggle-group"
import { ChevronRight, File, Flag, FolderTree, HardDrive } from "lucide-react"
import type { SafetyBlockReason } from "../../lib/types"

// These are labels for the submitted text, not another safety policy. Only
// the engine can report a match, including markers outside the literal path.
function pathParts(path: string, reason?: SafetyBlockReason | null) {
  const root = path.match(/^(?:[a-z]:[\\/]|\\\\[^\\/]+[\\/][^\\/]+[\\/]?|\/)/i)?.[0] ?? ""
  const windows = root && root !== "/"
  const parts = path.slice(root.length).split(windows ? /[\\/]/ : "/").filter(Boolean)
  const marker = reason?.kind === "insideCodeProject"
    ? reason.marker : parts.find(part => /^(\.git|\.hg|\.svn)$/.test(part))
  const leaf = parts.pop()
  const subtree = parts.join(windows ? "\\" : "/")
  return [
    { label: "Root", Icon: HardDrive, value: root || "Relative", hint: "Drive, share or /",
      description: "The start of the path, such as a drive, network share or Linux root.",
      detail: reason?.kind === "rootDirectoryNotWatchable" ? reason.matchedRoot : root || "No absolute root" },
    { label: "Subtree", Icon: FolderTree, value: subtree || "—", hint: "Parent folders",
      description: "The folders leading to the final entry. Some system and private folders are protected.",
      detail: reason && "matchedSubtree" in reason ? reason.matchedSubtree : subtree || "No intermediate folders" },
    { label: "Marker", Icon: Flag, value: marker || "—", hint: "Project marker",
      description: "A project marker such as .git can protect the entire project from file moves.",
      detail: reason?.kind === "insideCodeProject"
        ? reason.projectRoot + " · " + reason.marker : marker || "No project marker in the path" },
    { label: "Leaf", Icon: File, value: leaf || "—", hint: "Final name",
      description: "The name of the file or folder. Temporary names can indicate unfinished downloads.",
      detail: leaf || "No final name" },
  ]
}

export function PathAnatomy({ path, reason }: { path: string; reason?: SafetyBlockReason | null }) {
  const [selection, setSelection] = useState<string[]>([])
  const parts = pathParts(path, reason)
  const selected = parts.find(part => part.label === selection[0])
  return (
    <div className="anatomy">
      <ToggleGroup aria-label="Path anatomy" value={selection} onValueChange={setSelection}>
        {parts.map(({ label, Icon, value, hint }, index) => (
          <Toggle key={label} value={label} aria-label={label + " details"}>
            <span><Icon size={14} />{label}</span>
            {path ? <code className="truncate">{value}</code> : <small>{hint}</small>}
            {index < parts.length - 1 && <ChevronRight className="step-arrow" size={14} />}
          </Toggle>
        ))}
      </ToggleGroup>
      {selected && <p role="status">
        {selected.description} {path && <code>{selected.detail}</code>}
      </p>}
    </div>
  )
}

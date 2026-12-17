import { useEffect, useRef, useState } from "react"
import {
  ArrowLeft,
  ChevronDown,
  FilePenLine,
  Files,
  FolderOpen,
  LoaderCircle,
  SlidersHorizontal,
  Sparkles,
} from "lucide-react"
import { Button, ErrorMessage } from "../../components/ui/controls"
import { errorMessage } from "../../lib/error"
import {
  pickFiles,
  pickFolder,
  previewRename,
  scanFolder,
  previewShell,
  type ShellRequest,
  type PreviewMode,
} from "../../lib/ipc"
import { useDesktopEvent } from "../../lib/events"
import type { Proposal, ScanResult } from "../../lib/types"
import { Review } from "../queue/Review"
import { Rules } from "./Rules"
import { Archive, Recent, basename, parent } from "./Archive"

const initialTemplate = "{date}_{vendor}_{doc_type}_{subject}.{ext}"
const modes = [
  { id: "organize", label: "Organize", Icon: FolderOpen, help: "Sort files into folders and keep their current names." },
  { id: "rename", label: "Rename", Icon: FilePenLine, help: "Give files clearer names without moving them." },
  { id: "both", label: "Both", Icon: Sparkles, help: "Preview new names and folders together." },
] as const

// The native planner also checks collisions and filename limits. Never offer
// a suffix, truncation or other name change in the move-only workflow.
function constrainPreview(scan: ScanResult, mode: PreviewMode) {
  const skipped = [...scan.skipped]
  const proposals = scan.proposals.filter(({sourcePath, proposedDestPath}) => {
    let reason = ""
    if (mode === "organize") {
      if (sourcePath === proposedDestPath) reason = "Already in the suggested folder."
      else if (basename(sourcePath) !== basename(proposedDestPath)) reason = "Moving this file would change its name. Choose Both to review it."
    } else if (mode === "rename" && parent(sourcePath) !== parent(proposedDestPath)) {
      reason = "This change would move the file."
    }
    if (reason) skipped.push({path:sourcePath, reason})
    return !reason
  })
  return { ...scan, proposals, skipped }
}
const fields = new Set(
  "date time year month day vendor sender doc_type category subject title ref reference amount currency camera origin original orig_name stem index counter ext".split(
    " ",
  ),
)

function templateError(value: string) {
  if (!value.trim()) return "Enter a template to enable approval."
  if (/[{}]/.test(value.replace(/\{[^{}]+\}/g, "")))
    return "Finish each field with matching braces, like {date}."
  for (const match of value.matchAll(/\{([^{}]+)\}/g)) {
    if (!fields.has(match[1]!.trim().toLowerCase())) return `Unknown field ${match[0]}. Choose a field below.`
  }
  if (/\{ext\}/i.test(value.replace(/\.\{ext\}$/i, ""))) return "Use .{ext} only at the end of the name."
  if (!value.replace(/\.\{ext\}$/i, "").trim()) return "Add a name before the extension."
}

type Props = {
  active: boolean
  preview: boolean
  unavailable: boolean
  shell?: ShellRequest
  onHistory: () => void
}

export function SmartRename({ active, preview, shell, unavailable, onHistory }: Props) {
  const [folder, setFolder] = useState("")
  const [rulesChanged, setRulesChanged] = useState(false)
  const [recursive, setRecursive] = useState(false)
  const [dragging, setDragging] = useState(false)
  const [busy, setBusy] = useState("")
  const [error, setError] = useState("")
  const [scan, setScan] = useState<ScanResult>()
  const [template, setTemplate] = useState(initialTemplate)
  const [custom, setCustom] = useState<{ template: string; previews: Proposal[] }>()
  const [draft, setDraft] = useState(false)
  const [mode, setMode] = useState<PreviewMode>("organize")
  const current = modes.find(item => item.id === mode)!
  const [reviewBusy, setReviewBusy] = useState(false)
  const lastRequest = useRef<ShellRequest | undefined>(undefined)
  const problem = templateError(template.trim())
  const changed = draft && !!scan && (!custom || template.trim() !== custom.template)
  const locked = !!busy || reviewBusy
  const home = !scan && !busy
  const options = useRef<HTMLDetailsElement>(null)

  useEffect(() => {
    const menu = options.current
    if (!active || !home || !menu) return
    function dismiss(event: Event) {
      const target = event.target as Element
      if (menu?.open && !menu.contains(target) && !target.closest('[role="dialog"]')) menu.open = false
    }
    document.addEventListener("pointerdown", dismiss)
    document.addEventListener("focusin", dismiss)
    return () => {
      document.removeEventListener("pointerdown", dismiss)
      document.removeEventListener("focusin", dismiss)
    }
  }, [active, home])

  function edit(value: string) {
    setTemplate(value)
    setDraft(true)
    setError("")
  }

  function reset() {
    setRulesChanged(false)
    setTemplate(initialTemplate)
    setDraft(false)
    setError("")
    setFolder("")
    setScan(undefined)
    setCustom(undefined)
  }

  async function open(source: "folder" | "rescan" | "files" | string[], action: PreviewMode = mode) {
    if (preview || locked) return
    setError("")
    setBusy("Choosing files…")
    try {
      if (source === "folder" || source === "rescan") {
        const path = source === "rescan" ? folder : await pickFolder()
        if (!path) return
        reset()
        setFolder(path)
        setBusy("Preparing your preview…")
        setScan(constrainPreview(await scanFolder(path, recursive, action), action))
      } else {
        const paths = source === "files" ? await pickFiles() : source
        if (!paths.length) return
        reset()
        setMode(action)
        setBusy("Preparing your preview…")
        const proposals = await previewShell(paths, action)
        setScan(constrainPreview({
          scanId: proposals[0]?.fileId ?? "",
          proposals,
          skipped: [],
          stats: { totalScanned: proposals.length, proposed: proposals.length, skipped: 0, elapsedMs: 0 },
        }, action))
      }
    } catch (err) {
      setError(errorMessage(err))
    } finally {
      setBusy("")
    }
  }

  // Let an in-progress approval finish before handling a file manager request.
  useEffect(() => {
    if (active && shell && shell !== lastRequest.current && !locked) {
      lastRequest.current = shell
      void open(shell.paths, shell.action === "smart-rename" ? "rename" : "organize")
    }
  }, [active, shell, locked])
  useDesktopEvent("tauri://drag-enter", () => setDragging(active && home))
  useDesktopEvent("tauri://drag-leave", () => setDragging(false))
  useDesktopEvent<{ paths: string[] }>("tauri://drag-drop", (event) => {
    setDragging(false)
    if (active && home) void open(event.paths)
  })

  async function applyTemplate() {
    if (!scan || busy || preview || problem || reviewBusy) return
    setBusy("Checking proposed names…")
    setError("")
    try {
      const paths = scan.proposals.map((item) => item.sourcePath)
      const { previews } = await previewRename(paths, template.trim())
      setCustom({ template: template.trim(), previews })
    } catch (err) {
      setError(errorMessage(err))
    } finally {
      setBusy("")
    }
  }

  return (
    <section className="tool expanded rename organizer" hidden={!active}>
      <div className="tool-heading">
        {scan && (
          <Button variant="quiet" size="icon" aria-label="Start over" disabled={locked} onClick={reset}>
            <ArrowLeft size={19} />
          </Button>
        )}
        <h1 title={folder}>{scan ? basename(folder) || "Selected files" : "Files"}</h1>
        {scan && <span className="mode-label"><current.Icon size={14}/>{mode === "both" ? "Organize & rename" : current.label}</span>}
        {!scan && (<div className="mode-picker" role="group" aria-label="Choose a file action" data-mode={mode}>
            {modes.map(({id,label,Icon}) =>
              <button key={id} disabled={locked} aria-pressed={mode === id} onClick={() => setMode(id)}>
                <Icon size={16}/>{label}
              </button>
            )}
          </div>)}
        {home && !preview && (
          <details
            className="organize-options"
            ref={options}
            onKeyDown={(event) => {
              if (event.key === "Escape" && event.currentTarget.contains(event.target as Node)) {
                event.currentTarget.open = false
                event.currentTarget.querySelector("summary")?.focus()
              }
            }}
          >
            <summary>
              <SlidersHorizontal size={16} />
              Options
            </summary>
            <div>
              <label className="recursive">
                <input type="checkbox" checked={recursive} onChange={(e) => setRecursive(e.target.checked)} />{" "}
                Include subfolders
              </label>
              {mode !== "rename" && <Rules folder="" onChange={() => setError("")} />}
            </div>
          </details>
        )}
        {scan && folder && !locked && mode !== "rename" && (
          <Rules folder={folder} onChange={() => setRulesChanged(true)} />
        )}
      </div>
      {error && <ErrorMessage error={error} />}
      {!scan ? (
        <>
          <div className={`drop-area ${dragging ? "dragging" : ""} ${busy ? "reading" : ""}`} data-mode={mode}>
            <Archive />
            {busy ? (
              <div className="reading-label" role="status">
                <LoaderCircle className="working" size={19} />
                {busy}
              </div>
            ) : (
              <>
                <h2 key={mode}>
                  {dragging ? (
                    "Drop to preview"
                  ) : mode === "rename" ? <>Names that <em>make sense.</em></> :
                    mode === "both" ? <>Name it. <em>File it.</em></> :
                    <>A place for <em>every file.</em></>}
                </h2>
                <p key={current.label}>
                  {preview
                    ? "Open the desktop app to organize local files."
                    : current.help}
                </p>
                <div className="flow justify-center">
                  <Button variant="solid" size="large" disabled={preview} onClick={() => void open("folder")}>
                    <FolderOpen size={18} />
                    Choose folder
                  </Button>
                  <Button size="large" disabled={preview} onClick={() => void open("files")}>
                    <Files size={17} />
                    Select files
                  </Button>
                </div>
                {!preview && <small>Or drop files or a folder here to preview</small>}
              </>
            )}
          </div>
          {active && !preview && home && <Recent onHistory={onHistory} />}
        </>
      ) : rulesChanged ? (
        <div className="result-notice flow">
          Rules changed. <Button onClick={() => void open("rescan")}>Refresh preview</Button>
        </div>
      ) : (
        <>
          <fieldset disabled={locked}>
            {mode === "rename" && scan.proposals.length > 0 && (
              <details className="template-editor">
                <summary>
                  <FilePenLine size={16} /> Customize names <ChevronDown size={15} />
                </summary>
                <p id="template-help">
                  Keep files in their current folders. Choose a name style and preview the results.
                </p>
                <div className="flow mt-3">
                  <Button size="small" onClick={() => edit("{date}_{original}.{ext}")}>
                    Date + current name
                  </Button>
                  <Button size="small" onClick={() => edit("{original}_{counter}.{ext}")}>
                    Current name + number
                  </Button>
                  <Button size="small" onClick={() => edit(initialTemplate)}>
                    Automatic
                  </Button>
                </div>
                <form
                  className="path-row flex gap-3"
                  onSubmit={(event) => {
                    event.preventDefault()
                    void applyTemplate()
                  }}
                >
                  <label className="field grow">
                    <input
                      aria-label="Name template"
                      aria-describedby="template-help"
                      value={template}
                      spellCheck={false}
                      onChange={(event) => edit(event.target.value)}
                    />
                  </label>
                  <Button type="submit" size="large" disabled={!!problem || !!busy}>
                    Preview template
                  </Button>
                </form>
                <details className="mt-3">
                  <summary>More name options</summary>
                  <div className="flex flex-wrap gap-2 mt-3">
                    {[
                      "date",
                      "time",
                      "year",
                      "vendor",
                      "camera",
                      "subject",
                      "original",
                      "ref",
                      "doc_type",
                      "counter",
                    ].map((token) => (
                      <Button
                        variant="chip"
                        size="small"
                        key={token}
                        onClick={() =>
                          edit(
                            template
                              .trim()
                              .replace(
                                /(\.\{ext\})?$/i,
                                (_, ext, index) =>
                                  (index && !/[\s_-]$/.test(template.slice(0, index)) ? "_" : "") +
                                  "{" +
                                  token +
                                  "}" +
                                  (ext ?? ".{ext}"),
                              ),
                          )
                        }
                      >
                        {"{" + token + "}"}
                      </Button>
                    ))}
                  </div>
                </details>
                {changed && problem && <p role="alert">{problem}</p>}
              </details>
            )}
            {changed && (
              <p role="status">
                Preview your edits to continue.{" "}
                <Button
                  size="small"
                  onClick={() => {
                    setTemplate(custom?.template ?? initialTemplate)
                    setDraft(false)
                    setError("")
                  }}
                >
                  Discard edits
                </Button>
              </p>
            )}
            {custom && scan.proposals.length > 0 && (
              <div className="template-applied">
                Custom names
                  <Button
                    variant="quiet"
                    size="small"
                    onClick={() => {
                      setDraft(false)
                      setCustom(undefined)
                      setTemplate(initialTemplate)
                      setError("")
                    }}
                  >
                    Use automatic names
                  </Button>
              </div>
            )}
          </fieldset>
          {busy && (
            <p role="status" className="reading-label">
              {busy}
            </p>
          )}
          <Review
            mode={mode}
            onHistory={onHistory}
            skipped={scan.skipped}
            folder={folder}
            proposals={custom?.previews ?? scan.proposals}
            setReviewBusy={setReviewBusy}
            disabled={!!busy || changed || unavailable}
            key={custom?.template ?? scan.scanId}
            onChange={(next) => {
              if (!custom) setScan({ ...scan, proposals: next })
              else {
                const remaining = new Set(next.map((p) => p.sourcePath))
                setScan({ ...scan, proposals: scan.proposals.filter((p) => remaining.has(p.sourcePath)) })
                setCustom({ ...custom, previews: next })
              }
            }}
          />
        </>
      )}
    </section>
  )
}

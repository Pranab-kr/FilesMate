import { useEffect, useState } from "react"
import { ChevronDown, Eye, FilePenLine, FolderOpen, FolderPlus, LoaderCircle, ScanSearch } from "lucide-react"
import { Button, ErrorMessage } from "../../components/ui/controls"
import { errorMessage } from "../../lib/error"
import { createPracticeFolder, pickFiles, pickFolder, previewRename, scanFolder, previewShell, type ShellRequest } from "../../lib/ipc"
import { useDesktopEvent } from "../../lib/events"
import type { Proposal, ScanResult } from "../../lib/types"
import { SampleReceipt } from "./NameTrace"
import { Review } from "../queue/Review"
import { Rules } from "./Rules"

const initialTemplate = "{date}_{time}_{vendor}_{doc_type}_{camera}_{subject}.{ext}"
const fields = new Set("date time year month day vendor sender doc_type category subject title ref reference amount currency camera origin original orig_name stem index counter ext".split(" "))

function templateError(value: string) {
  if (!value.trim()) return "Enter a template to enable approval."
  if (/[{}]/.test(value.replace(/\{[^{}]+\}/g, ""))) return "Finish each field with matching braces, like {date}."
  for (const match of value.matchAll(/\{([^{}]+)\}/g)) {
    if (!fields.has(match[1]!.trim().toLowerCase())) return `Unknown field ${match[0]}. Choose a field below.`
  }
  if (/\{ext\}/i.test(value.replace(/\.\{ext\}$/i, ""))) return "Use .{ext} only at the end of the name."
  if (!value.replace(/\.\{ext\}$/i, "").trim()) return "Add a name before the extension."
}

export function SmartRename({ active, preview, practice, shell, onSettings }: { active: boolean; preview: boolean; practice?: boolean; shell?: ShellRequest; onSettings: () => void }) {
  const [folder, setFolder] = useState("")
  const [recursive, setRecursive] = useState(false)
  const [parentDir, setParentDir] = useState("")
  const [notice, setNotice] = useState("")
  const [busy, setBusy] = useState("")
  const [error, setError] = useState("")
  const [scan, setScan] = useState<ScanResult>()
  const [template, setTemplate] = useState(initialTemplate)
  const [custom, setCustom] = useState<{ template: string; previews: Proposal[] }>()
  const [draft, setDraft] = useState(false)
  const [direct, setDirect] = useState(false)
  const [baseTemplate, setBaseTemplate] = useState(initialTemplate)
  const [reviewBusy, setReviewBusy] = useState(false)
  const problem = templateError(template.trim())
  const changed = draft && !!scan && (!custom || template.trim() !== custom.template)

  function edit(value: string) {
    setTemplate(value)
    setDraft(true)
    setError("")
  }

  async function selectFiles(dropped?: string[]) {
    if (!active || busy || preview || reviewBusy) return
    setBusy("Reading selected files…")
    try {
      const paths = dropped ?? await pickFiles()
      if (!paths.length) return
      const chosen = problem ? initialTemplate : template.trim()
      const { previews } = await previewRename(paths, chosen)
      clearResults()
      setFolder("")
      setDirect(true)
      setTemplate(chosen)
      setBaseTemplate(chosen)
      setScan({ scanId: previews[0]?.fileId ?? "", proposals: previews, skipped: [],
        stats: { totalScanned: paths.length, proposed: previews.length, skipped: 0, elapsedMs: 0 } })
    } catch (err) { setError(errorMessage(err)) } finally { setBusy("") }
  }
  useDesktopEvent<{ paths: string[] }>("tauri://drag-drop", event => void selectFiles(event.paths))
  useEffect(() => {
    if (!shell) return
    let live = true
    const rename = shell.action === "smart-rename"
    clearResults()
    setFolder("")
    setBusy("Reading selection…")
    void previewShell(shell.paths, rename ? initialTemplate : undefined).then(proposals => {
      if (!live) return
      setDirect(rename)
      setTemplate(initialTemplate)
      setScan({ scanId: proposals[0]?.fileId ?? "", proposals, skipped: [],
        stats: { totalScanned: proposals.length, proposed: proposals.length, skipped: 0, elapsedMs: 0 } })
    }).catch(err => { if (live) setError(errorMessage(err)) })
      .finally(() => { if (live) setBusy("") })
    return () => { live = false }
  }, [shell])

  function clearResults() {
    setTemplate(initialTemplate)
    setBaseTemplate(initialTemplate)
    setDraft(false)
    setDirect(false)
    setNotice("")
    setError("")
    setScan(undefined)
    setCustom(undefined)
  }

  async function browse(practice: boolean) {
    try {
      const path = await pickFolder()
      if (!path) return
      if (practice) {
        setParentDir(path)
      } else {
        clearResults()
        setFolder(path)
      }
    } catch (err) {
      setError(errorMessage(err))
    }
  }

  async function runScan(practice: boolean) {
    if (busy || preview) return
    clearResults()
    try {
      let path = folder.trim()
      if (practice) {
        setBusy("Creating practice files…")
        const created = await createPracticeFolder(parentDir.trim() || undefined)
        path = created.folderPath
        setFolder(path)
        setRecursive(false)
        const count = created.createdFiles.length
        setNotice(count ? `Created ${count} sample ${count === 1 ? "file" : "files"} in ${path}.`
          : `Using the existing practice files in ${path}.`)
      }
      setBusy("Reading files locally…")
      setScan(await scanFolder(path, practice ? false : recursive))
    } catch (err) {
      setError(errorMessage(err))
    } finally {
      setBusy("")
    }
  }

  async function applyTemplate() {
    if (!scan || busy || preview || problem || reviewBusy) return
    setBusy("Checking proposed names…")
    setError("")
    try {
      const paths = scan.proposals.map(item => item.sourcePath)
      const { previews } = await previewRename(paths, template.trim())
      setCustom({ template: template.trim(), previews })
    } catch (err) {
      setError(errorMessage(err))
    } finally {
      setBusy("")
    }
  }

  if (!active) return null
  return (
    <section className="tool expanded rename">
      <div className="tool-heading">
        <FilePenLine /><h1>Smart Rename</h1>
        <span className="preview-tag"><Eye size={15} /> {preview ? "Preview only" : "Review before applying"}</span>
      </div>
      <p className="description">{preview
        ? "Try the interactive example below. Open the desktop app to scan a folder or create practice files."
        : "Review proposed names and folders. Scanning leaves your files in place."}</p>
      {!preview && <fieldset disabled={!!busy || reviewBusy}>
        <form onSubmit={event => { event.preventDefault(); void runScan(false) }}>
          <label className="field-label" htmlFor="scan-folder">Folder path</label>
          <div className="path-row flex gap-3">
            <div className="field grow">
              <FolderOpen size={17} />
              <input id="scan-folder" placeholder="Paste a full folder path" spellCheck={false}
                value={folder} onChange={event => { clearResults(); setFolder(event.target.value) }} />
              <Button variant="quiet" size="small" onClick={() => void browse(false)}>Browse</Button>
            </div>
            <Button type="submit" variant="solid" size="large" disabled={!folder.trim() || !!busy}>
              <ScanSearch size={18} /> Scan folder
            </Button>
          </div>
        </form>
        <div className="flex items-center justify-between mt-3">
          <Button size="small" onClick={() => void selectFiles()}>Select files</Button>
          <span className="text-xs">or drop files here</span>
          <label className="recursive">
            <input type="checkbox" checked={recursive}
              onChange={event => { clearResults(); setRecursive(event.target.checked) }} />
            Include subfolders
          </label>
          <Rules folder={folder.trim()} onChange={() => {
            clearResults()
            setNotice("Rules updated. Scan again to see new suggestions.")
          }} />
        </div>
        <details className="practice" open={practice || undefined}>
          <summary><FolderPlus size={17} /> Try a practice folder <ChevronDown size={15} /></summary>
          <p>Add sample files to FilesMate Practice, then scan that folder. Existing files stay intact.</p>
          <form className="path-row flex gap-3" onSubmit={event => {
            event.preventDefault()
            void runScan(true)
          }}>
            <div className="field grow">
              <input aria-label="Practice parent folder" placeholder="Parent folder (defaults to Documents)"
                spellCheck={false} value={parentDir} onChange={event => setParentDir(event.target.value)} />
              <Button variant="quiet" size="small" aria-label="Browse for practice parent"
                onClick={() => void browse(true)}>Browse</Button>
            </div>
            <Button type="submit" size="large" disabled={!!busy}>Create and scan</Button>
          </form>
        </details>
        {scan && scan.proposals.length > 0 && <details className="template-editor" open={direct || undefined}>
          <summary><FilePenLine size={16} /> Customize the name template <ChevronDown size={15} /></summary>
          <p id="template-help">Choose Preview template to rename in the original folders. Missing fields are skipped. Use <code>{"{original}"}</code> to keep the current name. Extensions stay the same.</p>
          <form className="path-row flex gap-3" onSubmit={event => { event.preventDefault(); void applyTemplate() }}>
            <label className="field grow"><input aria-label="Name template" aria-describedby="template-help" value={template} spellCheck={false}
              onChange={event => edit(event.target.value)} /></label>
            <Button type="submit" size="large" disabled={!!problem || !!busy}>Preview template</Button>
          </form>
          <div className="flex flex-wrap gap-2 mt-3">
            {["date", "time", "year", "vendor", "camera", "subject", "original", "ref", "doc_type", "counter"].map(token =>
              <Button variant="chip" size="small" key={token} onClick={() =>
                edit(template.trim().replace(/(\.\{ext\})?$/i, (_, ext, index) => (index && !/[\s_-]$/.test(template.slice(0, index)) ? "_" : "") + "{" + token + "}" + (ext ?? ".{ext}")))}>
                {"{" + token + "}"}</Button>)}
          </div>
          {changed && problem && <p role="alert">{problem}</p>}
        </details>}
        {changed && <p role="status">Preview your edits before approving. <Button size="small" onClick={() => {
          setTemplate(custom?.template ?? baseTemplate)
          setDraft(false)
          setError("")
        }}>Discard edits</Button></p>}
        {custom && <div className="template-applied">
          Showing <code>{custom.template}</code>
          {!direct && <Button variant="quiet" size="small" onClick={() => {
            setDraft(false)
            setCustom(undefined)
            setTemplate(initialTemplate)
            setError("")
          }}>Reset to scan</Button>}
        </div>}
      </fieldset>}
      {notice && <p className="practice-notice" role="status">{notice}</p>}
      {busy && <p role="status" className="flex items-center gap-2 mt-4 positive">
        <LoaderCircle size={16} className="working" /> {busy}
      </p>}
      {error && <ErrorMessage error={error} />}
      {scan && scan.proposals.length > 0 && <p className="description">Select files to suggest names from document text or pictures. <Button size="small" variant="quiet" onClick={onSettings}>Set up picture analysis</Button></p>}
      {scan ? <Review skipped={scan.skipped} folder={folder.trim()} proposals={custom?.previews ?? scan.proposals}
         setReviewBusy={setReviewBusy} disabled={!!busy || changed} key={custom?.template ?? scan.scanId} onChange={next => {
          if (!custom) setScan({ ...scan, proposals: next })
          else {
            const remaining = new Set(next.map(p => p.sourcePath))
            setScan({ ...scan, proposals: scan.proposals.filter(p => remaining.has(p.sourcePath)) })
            setCustom({ ...custom, previews: next })
          }
        }} /> : !busy && !error && <SampleReceipt />}
    </section>
  )
}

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

export function SmartRename({ active, preview, practice, shell }: { active: boolean; preview: boolean; practice?: boolean; shell?: ShellRequest }) {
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
  const [working, setWorking] = useState(false)
  const changed = draft && !!scan && (!custom || template.trim() !== custom.template)

  function edit(value: string) {
    setTemplate(value)
    setDraft(true)
    setError("")
  }

  useEffect(() => {
    if (!active || !changed || !scan || !template.trim() || busy || preview) return
    let live = true
    const timer = window.setTimeout(async () => {
      setWorking(true)
      try {
        const { previews } = await previewRename(scan.proposals.map(item => item.sourcePath), template.trim())
        if (live) setCustom({ template: template.trim(), previews })
      } catch (err) { if (live) setError(errorMessage(err)) }
      finally { if (live) setWorking(false) }
    }, 450)
    return () => { live = false; window.clearTimeout(timer); setWorking(false) }
  }, [active, changed, scan, template, busy, preview])

  async function selectFiles(dropped?: string[]) {
    if (!active || busy || preview) return
    setBusy("Reading selected files…")
    try {
      const paths = dropped ?? await pickFiles()
      if (!paths.length) return
      const { previews } = await previewRename(paths, template.trim() || initialTemplate)
      clearResults()
      setFolder("")
      setDirect(true)
      setTemplate(template.trim() || initialTemplate)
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
    if (!scan || busy || preview) return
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
      {!preview && <fieldset disabled={!!busy}>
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
          <p id="template-help">Preview names in their original folders. Try <code>{"{ref}"}</code> for an invoice number or <code>{"{year}"}</code> for a shorter date. Extensions stay the same.</p>
          <form className="path-row flex gap-3" onSubmit={event => { event.preventDefault(); void applyTemplate() }}>
            <label className="field grow"><input aria-label="Name template" aria-describedby="template-help" value={template} spellCheck={false}
              onChange={event => edit(event.target.value)} /></label>
            <Button type="submit" size="large" disabled={!template.trim() || !!busy}>Preview template</Button>
          </form>
          <div className="flex flex-wrap gap-2 mt-3">
            {["date", "time", "year", "vendor", "camera", "subject", "original", "ref", "doc_type"].map(token =>
              <Button variant="chip" size="small" key={token} onClick={() =>
                edit(template.replace(/(\.\{ext\})?$/, (_, ext) => (template ? "_" : "") + "{" + token + "}" + (ext ?? ".{ext}")))}>
                {"{" + token + "}"}</Button>)}
          </div>
          {working && <p role="status">Checking names…</p>}
          {changed && !working && !template.trim() && <p>Enter a template to enable approval.</p>}
        </details>}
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
      {scan ? <Review skipped={scan.skipped} folder={folder.trim()} proposals={custom?.previews ?? scan.proposals}
        disabled={!!busy || changed} key={custom?.template ?? scan.scanId} onChange={next => {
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

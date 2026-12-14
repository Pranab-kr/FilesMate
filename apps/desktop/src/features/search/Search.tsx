import { useEffect, useState } from "react"
import { FileText, Folder, FolderSearch } from "lucide-react"
import { Button, ErrorMessage } from "../../components/ui/controls"
import { useDesktopEvent } from "../../lib/events"
import { errorMessage } from "../../lib/error"
import { cancelJob, inspectFile, listDirectory, pickFolder, reindexFolder, searchFiles } from "../../lib/ipc"
import type { DirectoryEntry, FileCategory, Inspector, SearchResponse } from "../../lib/types"
import { readable } from "../rename/NameTrace"

const categories: FileCategory[] = ["invoice", "receipt", "bankStatement", "taxDocument", "contract", "idDocument",
  "ticket", "resume", "studyMaterial", "document", "screenshot", "photo", "graphic", "spreadsheet",
  "presentation", "ebook", "installer", "archive", "audio", "video", "code", "other"]

export function FileList({ rows, choose, selected }: {
  rows: DirectoryEntry[]; choose: (entry: DirectoryEntry) => void; selected?: string
}) {
  const [top, setTop] = useState(0)
  const height = 62
  const start = Math.max(0, Math.min(rows.length - 14, Math.floor(top / height) - 4))
  return <div className="file-scroll" role="region" aria-label="Files" onScroll={e => setTop(e.currentTarget.scrollTop)}>
    <div style={{ height: rows.length * height, paddingTop: start * height }}>
      {rows.slice(start, start + 18).map(entry => <button type="button" key={entry.path}
        className="file-row" style={{ height }} onClick={() => choose(entry)} aria-pressed={selected === entry.path}>
        {entry.directory ? <Folder size={18} /> : <FileText size={17} />}
        <span><strong>{entry.name}</strong><small>{entry.snippet || entry.path}</small></span>
      </button>)}
    </div>
  </div>
}

export function Details({ path }: { path: string }) {
  const [file, setFile] = useState<Inspector>()
  const [error, setError] = useState("")
  useEffect(() => {
    let live = true
    inspectFile(path).then(result => { if (live) setFile(result) })
      .catch(err => { if (live) setError(errorMessage(err)) })
    return () => { live = false }
  }, [path])
  return <aside className="metadata">
    <h2 className="eyebrow">File inspector</h2><code>{path}</code>
    {error ? <ErrorMessage error={error} /> : file ? <>
      <p>{file.metadata.mime} · {file.metadata.size.toLocaleString()} bytes</p>
      <p>{new Date(file.metadata.modifiedMs).toLocaleString()}</p>
      {Object.entries(file.metadata.fields).map(([key, value]) => <p key={key}>{readable(key)} · {value}</p>)}
      <h3 className="eyebrow mt-5">Extracted text</h3>
      <p className="whitespace-pre-wrap">{file.extractedSummary || "No text available."}</p>
      {file.history.map(op => <p key={op.opId}>{readable(op.status)} · {op.sourcePath} → {op.destPath}</p>)}
    </> : <p>Reading file…</p>}
  </aside>
}

export function Search() {
  const [folder, setFolder] = useState("")
  const [directory, setDirectory] = useState<Awaited<ReturnType<typeof listDirectory>>>()
  const [descending, setDescending] = useState(false)
  const [query, setQuery] = useState("")
  const [mode, setMode] = useState<"Keyword" | "Semantic" | "Hybrid">("Hybrid")
  const [category, setCategory] = useState<FileCategory | "">("")
  const [ext, setExt] = useState("")
  const [after, setAfter] = useState("")
  const [before, setBefore] = useState("")
  const [selected, setSelected] = useState("")
  const [result, setResult] = useState<SearchResponse>()
  const [error, setError] = useState("")
  const [progress, setProgress] = useState("")
  const [job, setJob] = useState("")
  const [revision, setRevision] = useState(0)
  const searching = !!query.trim()

  useDesktopEvent<{ jobId: string; indexed: number; total: number; phase: string }>("index:progress", event => {
    if (event.jobId === job || job === "starting") setProgress(`${event.phase} · ${event.indexed} / ${event.total}`)
  })
  useDesktopEvent<{ jobId: string; skipped: number; error?: string }>("index:completed", event => {
    if (event.jobId !== job && job !== "starting") return
    setProgress(event.error || `Index updated · ${event.skipped} skipped`)
    setJob("")
    setRevision(n => n + 1)
  })

  useEffect(() => {
    let live = true
    setSelected("")
    setError("")
    setResult(undefined)
    setDirectory(undefined)
    const timer = window.setTimeout(async () => {
      try {
        if (query.trim()) {
          const response = await searchFiles(query, mode, {
            category: category || undefined, extension: ext.trim() || undefined,
            modifiedAfterNs: after ? new Date(after + "T00:00:00").getTime() * 1e6 : undefined,
            modifiedBeforeNs: before ? new Date(before + "T23:59:59.999").getTime() * 1e6 : undefined,
            scopePaths: folder ? [folder] : [],
          }, 200)
          if (live) setResult(response)
        } else if (folder) {
          const data = await listDirectory(folder, descending)
          if (live) setDirectory(data)
        }
      } catch (err) { if (live) setError(errorMessage(err)) }
    }, query ? 200 : 0)
    return () => { live = false; window.clearTimeout(timer) }
  }, [folder, query, category, ext, after, before, mode, revision, descending])

  async function index() {
    setJob("starting")
    setProgress("Preparing index…")
    try {
      const { jobId } = await reindexFolder(folder)
      setJob(current => current ? jobId : "")
    } catch (err) { setJob(""); setProgress(errorMessage(err)) }
  }

  const rows = searching ? result?.hits.map(hit => ({
    path: hit.path, directory: false, name: hit.filename, snippet: readable(hit.category) + " · " +
      (hit.startMs != null ? `${hit.startMs / 1000}s · ` : "") + hit.snippet,
  })) : directory?.entries
  return <section className="tool expanded desk-panel">
    <div className="tool-heading"><FolderSearch /><h1>File Search</h1>
      <Button onClick={() => void pickFolder().then(path => { if (path) setFolder(path) })
        .catch(err => setError(errorMessage(err)))}>Browse folder</Button>
    </div>
    <p className="description">Browse files directly, or index a folder to search its contents locally. Reindex after moving files or changing model packs.</p>
    <div className="flow">
      <div className="field grow"><input type="search" aria-label="Search files" placeholder={folder ? "Search in this folder…" : "Search all indexed files…"}
        value={query} onChange={e => setQuery(e.target.value)} /></div>
      <select aria-label="Search mode" value={mode} onChange={e => setMode(e.target.value as typeof mode)}>
        <option value="Hybrid">Words and meaning</option><option value="Keyword">Exact words</option><option value="Semantic">Similar meanings</option>
      </select>
    </div>
    {folder && <div className="flow mt-3">
      <code className="grow min-w-0">{folder}</code>
      <Button size="small" onClick={() => setFolder("")}>All folders</Button>
      {!searching && <Button size="small" onClick={() => setDescending(!descending)}>{descending ? "Z–A" : "A–Z"}</Button>}
      {job ? <Button disabled={job === "starting"} onClick={() => void cancelJob(job).catch(err => setError(errorMessage(err)))}>Cancel indexing</Button>
        : <Button size="small" variant="solid" onClick={() => void index()}>Index folder</Button>}
    </div>}
    {directory && <div className="flow mt-3">{directory.breadcrumb.slice(1, -1).map(path =>
      <Button key={path} variant="chip" size="small" onClick={() => setFolder(path)}>{path.split(/[\\/]/).pop()}</Button>)}</div>}
    {progress && <p className="practice-notice" role="status">{progress}</p>}
    {searching && <div className="flow filters">
      <select aria-label="Category" value={category} onChange={e => setCategory(e.target.value as FileCategory)}>
        <option value="">All categories</option>
        {categories.map(c => <option value={c} key={c}>{readable(c)}</option>)}
      </select>
      <input aria-label="Extension" placeholder="Extension" value={ext} onChange={e => setExt(e.target.value)} />
      <label>From <input type="date" value={after} onChange={e => setAfter(e.target.value)} /></label>
      <label>To <input type="date" value={before} onChange={e => setBefore(e.target.value)} /></label>
    </div>}
    {error ? <ErrorMessage error={error} /> : rows ? <>
      <p className="practice-notice" role="status">{rows.length} results {result && `· ${result.tookMs} ms`}
        {result && mode !== "Keyword" && !result.semanticAvailable && " · Using keywords until embeddings are indexed"}</p>
      {rows.length > 0 && <div className={selected ? "file-split" : ""}>
        <FileList key={folder + query} rows={rows} selected={selected} choose={row => row.directory ? setFolder(row.path) : setSelected(row.path)} />
        {selected && <Details key={selected} path={selected} />}
      </div>}
    </> : <p className="empty-state">{folder || searching ? "Reading local files…" : "Choose a folder to start browsing."}</p>}
  </section>
}

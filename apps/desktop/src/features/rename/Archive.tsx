import { useEffect, useState } from "react"
import { ArrowUpRight, ChevronRight, FolderClosed, History, ShieldCheck } from "lucide-react"
import { listHistoryBatches } from "../../lib/ipc"
import type { BatchSummary } from "../../lib/types"
import { errorMessage } from "../../lib/error"
import { ErrorMessage } from "../../components/ui/controls"

export function basename(path: string) {
  return path.split(/[\\/]/).pop() || path
}

export function parent(path: string) {
  return path.slice(0, path.length - basename(path).length)
}

export function FileIcon({ path }: { path: string }) {
  const ext = basename(path).split(".").pop()?.toUpperCase().slice(0, 4) ?? ""
  const kind = /^(PNG|JPEG|JPG|GIF|WEBP|HEIC)$/.test(ext)
    ? "photo"
    : /^(CSV|XLS|XLSX)$/.test(ext)
      ? "sheet"
      : ext === "PDF"
        ? "pdf"
        : "doc"
  return (
    <span className={`paper-icon ${kind}`} aria-hidden="true">
      <i />
      {kind !== "photo" && <b>{ext}</b>}
    </span>
  )
}

export function Archive({ small = false }: { small?: boolean }) {
  return (
    <span className={`archive ${small ? "small" : "large"}`} aria-hidden="true">
      <span className="board" />
      {!small && (
        <>
          <span className="print">
            <svg viewBox="0 0 92 70">
              <rect width="92" height="70" fill="#b0d4d6" />
              <circle cx="64" cy="18" r="10" fill="#ffefbf" />
              <path fill="#799994" d="m0 44 28-33 22 27 22-16 20 21v27H0" />
              <path fill="#fffbeb" d="m13 29 15-18 12 15-10-4-5 5-2-4" />
              <path fill="#35685a" d="m0 30 15 6 27 18 50-21v37H0" />
              <path fill="#79aaa6" d="m0 53 92-4v21H0" />
            </svg>
          </span>
          <span className="slip">
            <b>PDF</b>
          </span>
          <span className="note-card">
            <i />
          </span>
          <span className="spark">✦</span>
          <span className="spark second">✦</span>
        </>
      )}
      <span className="sheets" />
      <span className="cover">
        <span className="plate">
          <i />
        </span>
      </span>
    </span>
  )
}

export function Recent({ onHistory }: { onHistory: () => void }) {
  const [items, setItems] = useState<BatchSummary[]>()
  const [error, setError] = useState("")
  useEffect(() => {
    let live = true
    listHistoryBatches({ limit: 3, offset: 0 })
      .then((page) => {
        if (live) setItems(page.batches)
      })
      .catch((reason) => {
        if (live) setError(errorMessage(reason))
      })
    return () => {
      live = false
    }
  }, [])
  if (error) return <ErrorMessage error={error} />
  if (!items) return null
  if (!items.length)
    return (
      <p className="reassurance">
        <ShieldCheck size={17} /> You choose what changes. Undo moves in History.
      </p>
    )
  return (
    <div className="recent">
      <div className="flow">
        <History size={17} />
        <h2>Recent changes</h2>
        <button className="ml-auto flow" onClick={onHistory}>
          View history <ArrowUpRight size={15} />
        </button>
      </div>
      {items.map((item) => (
        <button className="recent-row" key={item.batchId} onClick={onHistory} title={item.watchedRoot}>
          <FolderClosed size={18} />
          <bdi>{basename(item.watchedRoot)}</bdi>
          <span>
            {item.undoneAt ? "Undone" : item.committedOps + (item.committedOps === 1 ? " file" : " files")}
          </span>
          <time>{new Date(item.createdAt).toLocaleDateString()}</time>
          <ChevronRight size={16} />
        </button>
      ))}
    </div>
  )
}

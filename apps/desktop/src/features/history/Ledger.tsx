import { useEffect, useState } from "react"
import { Collapsible } from "@base-ui/react/collapsible"
import { Dialog } from "@base-ui/react/dialog"
import { Input } from "@base-ui/react/input"
import { ArrowUpRight, BookOpen, ChevronDown, ChevronLeft, ChevronRight, RefreshCw, Search } from "lucide-react"
import { Button, ErrorMessage } from "../../components/ui/controls"
import { errorMessage } from "../../lib/error"
import { batchDetails, deleteHistory, isBrowserPreview, listHistoryBatches, undoBatch, undoOperation } from "../../lib/ipc"
import { useDesktopEvent } from "../../lib/events"
import type { BatchSummary, ListHistoryBatchesResponse, UndoReport, UndoOptions } from "../../lib/types"
import { Operations, UndoFeedback } from "./Undo"

function EmptyLedger() {
  return (
    <div className="empty-ledger">
      <svg viewBox="0 0 112 84" width="96" fill="none" aria-hidden="true">
        <ellipse cx="55" cy="70" rx="43" ry="6" fill="currentColor" opacity=".08" />
        <g transform="translate(28 6) rotate(-9 28 35)" strokeLinejoin="round">
          <path d="M6 4h44v62H6a6 6 0 0 1-6-6V10a6 6 0 0 1 6-6Z" fill="#A45D37" stroke="#824F33" />
          <path d="M7 54h41v9H7a4.5 4.5 0 0 1 0-9Z" fill="#FFF6DB" stroke="#A77749" />
          <path d="M8 58h38M13 61h29" stroke="#D5B990" />
          <path d="M6 2h44v53H6a6 6 0 0 0-6 5V8a6 6 0 0 1 6-6Z" fill="#D49D65" stroke="#9F6234" />
          <path d="M9 3v51" stroke="#AF7746" strokeWidth="3" />
          <rect x="17" y="13" width="26" height="16" rx="1.5" fill="#FFFAE9" stroke="#A66F3E" />
          <path d="M21 19h18m-17 4h11" stroke="#B2946A" />
          <path d="M14 58v14l4-3 4 3V58" fill="#346E5D" />
        </g>
        <path d="M17 43q-12-18 8-29M81 10q19 8 15 29" stroke="currentColor" strokeDasharray="3 4" />
        <circle cx="79" cy="55" r="16" fill="#EDF4E7" stroke="#6C917F" />
        <path d="M71 53a8 8 0 1 1 2 8m-2-13v6h6" stroke="#37725C" strokeWidth="2" strokeLinecap="round" />
      </svg>
      <div>
        <h3>No moves recorded yet</h3>
        <p>Your file moves and undo history will appear here.</p>
      </div>
    </div>
  )
}

function BatchRow({ batch, undo, busy, remove }: { batch: BatchSummary; undo?: (id?: string) => void; busy: boolean; remove: () => void }) {
  const date = new Date(batch.createdAt)
  const tone = batch.failedOps || batch.reviewOps ? "caution" : batch.undoneAt ? "undone" : "positive"
  return (
    <li className="batch-row">
      <Collapsible.Root>
        <Collapsible.Trigger className="batch">
          <span className="batch-path">
            <code className="truncate">{batch.watchedRoot}</code>
            <time dateTime={batch.createdAt}>
              {Number.isNaN(date.valueOf()) ? batch.createdAt : date.toLocaleString()}
            </time>
          </span>
          <span className="committed">{batch.committedOps} / {batch.totalOps} committed</span>
          <span className={tone}>{batch.status.replaceAll("_", " ")}</span>
          <ChevronDown size={15} />
        </Collapsible.Trigger>
        <Collapsible.Panel className="batch-detail">
          <code>{batch.watchedRoot}</code>
          <p>{batch.triggerSource.replaceAll("_", " ")} · {batch.committedOps} of {batch.totalOps} committed
            {" · "}{batch.failedOps} failed · {batch.reviewOps} for review</p>
          {batch.undoneAt && <p>Undone <time dateTime={batch.undoneAt}>{batch.undoneAt}</time></p>}
          <code>{batch.batchId}</code>
          {undo && <Operations batchId={batch.batchId} undo={undo} busy={busy} />}
          {undo && !batch.reviewOps && ["completed", "undone"].includes(batch.status) &&
            <Button size="small" disabled={busy} onClick={remove}>Delete history</Button>}
        </Collapsible.Panel>
      </Collapsible.Root>
    </li>
  )
}

export function Ledger({ expanded, onOpen, trayReport }: { expanded: boolean; onOpen: () => void; trayReport?: UndoReport }) {
  const limit = expanded ? 12 : 3
  const [query, setQuery] = useState("")
  const [offset, setOffset] = useState(0)
  const [revision, setRevision] = useState(0)
  const [page, setPage] = useState<ListHistoryBatchesResponse>()
  const [error, setError] = useState<string>()
  const [report, setReport] = useState<UndoReport>()
  const [splitBatch, setSplitBatch] = useState("")
  const [modified, setModified] = useState(new Set<string>())
  const [busy, setBusy] = useState(false)
  const [deleting, setDeleting] = useState<BatchSummary | "all">()
  const [notice, setNotice] = useState("")
  async function removeHistory() {
    if (!deleting || busy) return
    setBusy(true)
    setNotice("")
    try {
      const count = await deleteHistory(deleting === "all" ? "all" : { batch: deleting.batchId })
      if (deleting === "all" || report?.batchId === deleting.batchId) setReport(undefined)
      setNotice(count ? `Deleted history for ${count} ${count === 1 ? "batch" : "batches"}. Files stayed in place.` : "No completed or undone batches to clear.")
      setRevision(n => n + 1)
    } catch (err) { setError(errorMessage(err)) }
    finally { setDeleting(undefined); setBusy(false) }
  }
  useDesktopEvent("watcher:auto_applied", () => setRevision(n => n + 1))
  useEffect(() => {
    if (!trayReport) return
    let active = true
    void batchDetails(trayReport.batchId).then(({ operations }) => {
      if (active && operations.some(op => op.opKind === "create_output")) setSplitBatch(trayReport.batchId)
    }).catch(() => undefined).finally(() => {
      if (active) { setModified(new Set()); setReport(trayReport); setRevision(n => n + 1) }
    })
    return () => { active = false }
  }, [trayReport])

  async function undo(batchId: string, opId?: string, options?: UndoOptions) {
    setBusy(true)
    if (page?.batches.some(b => b.batchId === batchId && b.triggerSource === "pdf_split")) setSplitBatch(batchId)
    try {
      const result = opId ? await undoOperation(opId, options) : await undoBatch(batchId)
      if (!options) setModified(new Set())
      else if (opId && options.allowModified) setModified(previous => new Set(previous).add(opId))
      if (options && report) {
        result.conflicts.push(...report.conflicts.filter(item => item.opId !== opId))
        result.restored.push(...report.restored)
        result.failed.push(...report.failed)
      }
      setReport(result)
      setRevision(n => n + 1)
    } catch (err) { setReport(undefined); setError(errorMessage(err)) }
    finally { setBusy(false) }
  }

  useEffect(() => {
    let active = true
    setError(undefined)
    setPage(undefined)

    async function load() {
      try {
        const result = await listHistoryBatches({
          limit, offset, ...(query.trim() && { query: query.trim() }),
        })
        if (!active) return
        if (offset && offset >= result.total) setOffset(0)
        else setPage(result)
      } catch (failure) {
        if (active) setError(errorMessage(failure))
      }
    }

    const timer = window.setTimeout(load, query ? 200 : 0)
    return () => {
      active = false
      window.clearTimeout(timer)
    }
  }, [offset, limit, query, revision])

  const Heading = expanded ? "h1" : "h2"
  return (
    <section className={`tool ledger ${expanded ? "expanded" : ""}`} aria-labelledby="ledger-title">
      <div className="tool-heading">
        <BookOpen />
        <Heading id="ledger-title">{expanded ? "Undo Ledger" : "Move Journal"}</Heading>
        {expanded && <Button disabled={busy || !page?.total || !!query.trim()} onClick={() => setDeleting("all")}>Clear history</Button>}
        {expanded
          ? <Button onClick={() => setRevision(value => value + 1)} disabled={!page && !error}>
              <RefreshCw size={14} /> Refresh
            </Button>
          : <Button variant="quiet" size="small" onClick={onOpen}>
              Open ledger <ArrowUpRight size={15} />
            </Button>}
      </div>
      {expanded && (
        <>
          <p className="description">{isBrowserPreview()
            ? "Browser preview shows an empty ledger. Open FilesMate on desktop to read your local journal."
            : "Expand a batch to restore all files or undo one move. FilesMate checks for changes first."}</p>
          <div className="field">
            <Search size={17} />
            <Input type="search" aria-label="Search batches" placeholder="Search batches…"
              value={query} autoComplete="off" spellCheck={false}
              onValueChange={value => { setQuery(value); setOffset(0) }} />
          </div>
        </>
      )}
      {notice && <p role="status">{notice}</p>}
      <Dialog.Root open={!!deleting} onOpenChange={open => { if (!open && !busy) setDeleting(undefined) }}>
        <Dialog.Portal><Dialog.Backdrop className="rules-backdrop" />
          <Dialog.Popup className="rules-popup">
            <Dialog.Title>{deleting === "all" ? "Clear history across all pages?" : "Delete this batch’s history?"}</Dialog.Title>
            <Dialog.Description>
              {deleting === "all" && "Only completed and undone batches will be removed. Active and unresolved batches stay in the ledger. "}
              Files stay in place. You permanently lose the ability to undo these changes in FilesMate.
            </Dialog.Description>
            {deleting && deleting !== "all" && <p className="break-all">{deleting.watchedRoot} · {new Date(deleting.createdAt).toLocaleString()}</p>}
            <div className="flow">
              <Button disabled={busy} onClick={() => setDeleting(undefined)}>Cancel</Button>
              <Button disabled={busy} variant="solid" onClick={() => void removeHistory()}>Delete permanently</Button>
            </div>
          </Dialog.Popup>
        </Dialog.Portal>
      </Dialog.Root>
      {report && <UndoFeedback report={report} split={report.batchId === splitBatch} modified={modified} busy={busy} close={() => setReport(undefined)}
        retry={item => void undo(report.batchId, item.opId, {
          allowModified: item.conflict.kind === "destinationModified" || modified.has(item.opId),
          onSourceConflict: item.conflict.kind === "sourceOccupied" ? "restoreWithSuffix" : "skip",
        })} />}
      {error ? <ErrorMessage error={error}>
        <Button size="small" onClick={() => setRevision(value => value + 1)}>Retry</Button>
      </ErrorMessage> : !page ? <p className="description" role="status">Reading journal…</p>
        : page.total === 0 ? query.trim()
          ? <p className="description" role="status">No batches match this search.</p>
          : <EmptyLedger />
        : (
          <>
            <ul className="batches">
              {page.batches.map(batch => <BatchRow batch={batch} key={batch.batchId} busy={busy}
                remove={() => setDeleting(batch)}
                undo={expanded ? id => void undo(batch.batchId, id) : undefined} />)}
            </ul>
            {expanded && (
              <div className="pagination flex items-center justify-end gap-2">
                <span className="mr-auto">{offset + 1}–{offset + page.batches.length} of {page.total}</span>
                <Button aria-label="Previous page" size="icon" disabled={!offset}
                  onClick={() => setOffset(offset - limit)}><ChevronLeft size={16} /></Button>
                <Button aria-label="Next page" size="icon" disabled={offset + limit >= page.total}
                  onClick={() => setOffset(offset + limit)}><ChevronRight size={16} /></Button>
              </div>
            )}
          </>
        )}
    </section>
  )
}

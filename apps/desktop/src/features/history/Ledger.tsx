import { useEffect, useState } from "react"
import { Collapsible } from "@base-ui/react/collapsible"
import { Input } from "@base-ui/react/input"
import { ArrowUpRight, BookOpen, ChevronDown, ChevronLeft, ChevronRight, RefreshCw, Search } from "lucide-react"
import { Button, ErrorMessage } from "../../components/ui/controls"
import { errorMessage } from "../../lib/error"
import { isBrowserPreview, listHistoryBatches } from "../../lib/ipc"
import type { BatchSummary, ListHistoryBatchesResponse } from "../../lib/types"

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

function BatchRow({ batch }: { batch: BatchSummary }) {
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
        </Collapsible.Panel>
      </Collapsible.Root>
    </li>
  )
}

export function Ledger({ expanded, onOpen }: { expanded: boolean; onOpen: () => void }) {
  const limit = expanded ? 12 : 3
  const [query, setQuery] = useState("")
  const [offset, setOffset] = useState(0)
  const [revision, setRevision] = useState(0)
  const [page, setPage] = useState<ListHistoryBatchesResponse>()
  const [error, setError] = useState<string>()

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
            : "Read-only history from the local SQLite write-ahead journal."}</p>
          <div className="field">
            <Search size={17} />
            <Input type="search" aria-label="Search batches" placeholder="Search batches…"
              value={query} autoComplete="off" spellCheck={false}
              onValueChange={value => { setQuery(value); setOffset(0) }} />
          </div>
        </>
      )}
      {error ? <ErrorMessage error={error}>
        <Button size="small" onClick={() => setRevision(value => value + 1)}>Retry</Button>
      </ErrorMessage> : !page ? <p className="description" role="status">Reading journal…</p>
        : page.total === 0 ? query.trim()
          ? <p className="description" role="status">No batches match this search.</p>
          : <EmptyLedger />
        : (
          <>
            <ul className="batches">
              {page.batches.map(batch => <BatchRow batch={batch} key={batch.batchId} />)}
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

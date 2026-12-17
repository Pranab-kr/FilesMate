import { useState, type ReactNode } from "react"
import { ArrowRight, ChevronDown, ChevronLeft, ChevronRight } from "lucide-react"
import { Button } from "../../components/ui/controls"
import type { Proposal, ScanResult } from "../../lib/types"
import type { PreviewMode } from "../../lib/ipc"
import { FileIcon, basename, parent } from "./Archive"
import { NameTrace } from "./NameTrace"

const pageSize = 12

function relative(path: string, root: string) {
  const base = root.replace(/[\\/]+$/, "")
  return base && path.startsWith(base) && /^[\\/]/.test(path.slice(base.length))
    ? path.slice(base.length + 1)
    : path
}

function ProposalRow({
  mode,
  item,
  folder,
  children,
  outcome,
}: {
  mode?: PreviewMode
  item: Proposal
  folder: string
  children?: ReactNode
  outcome?: string
}) {
  const trace = item.decisionTrace
  const [expanded, setExpanded] = useState(false)
  const notes = [
    ...trace.sanitizationNotes,
    ...trace.validationWarnings,
    ...item.warnings.map((warning) =>
      warning.kind === "uncertainProjectMarker"
        ? `Check project marker ${warning.marker} in ${warning.path}.`
        : warning.detail,
    ),
  ]
  const source = relative(item.sourcePath, folder)
  const destination = relative(item.proposedDestPath, folder)
  const moveOnly = mode === "organize"
  const details = moveOnly ? "View destination" : "Why this name?"
  return (
    <li className="proposal" data-file={item.fileId}>
      {children}
      <button
        type="button"
        title={details}
        aria-label={`${details} ${source} → ${destination}`}
        className="proposal-summary"
        aria-expanded={expanded}
        onClick={() => setExpanded(!expanded)}
      >
        <FileIcon path={item.sourcePath} />
        <span className="file-name">
          <bdi>{basename(source)}</bdi>
          <small>{parent(source)}</small>
        </span>
        <ArrowRight size={16} />
        <span className="file-name">
          <bdi key={destination}>{moveOnly ? parent(destination).replace(/[\\/]+$/, "") || basename(folder) : basename(destination)}</bdi>
          {!moveOnly && mode !== "rename" && <small>
            {parent(item.sourcePath) === parent(item.proposedDestPath)
              ? "Same folder"
              : parent(destination) || basename(folder)}
          </small>}
          {(notes.length > 0 || item.confidenceBand === "low") && (
            <small className="caution">Check details</small>
          )}
        </span>
        <span className="trace-toggle">
          <ChevronDown size={16} />
        </span>
      </button>
      {outcome && <p className="col-span-full text-sm">{outcome}</p>}
      {expanded && (
        <div className="proposal-detail">
          <p>
            <bdi>{item.sourcePath}</bdi> → <bdi>{item.proposedDestPath}</bdi>
          </p>
          {!moveOnly && <NameTrace tokens={trace.tokens} />}
          {notes.map((note, index) => (
            <p className="caution" key={index}>
              {note}
            </p>
          ))}
        </div>
      )}
    </li>
  )
}

export function Proposals({
  mode,
  skipped = [],
  folder,
  proposals,
  actions,
  outcomes,
}: {
  mode?: PreviewMode
  outcomes?: Record<string, string>
  actions?: (item: Proposal) => ReactNode
  skipped?: ScanResult["skipped"]
  folder: string
  proposals: Proposal[]
}) {
  const [page, setPage] = useState(0)
  const pages = Math.ceil(proposals.length / pageSize)
  const current = Math.min(page, Math.max(0, pages - 1))
  const start = current * pageSize
  return (
    <section className="proposals" aria-label="Preview results">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <h2 role="status">{`${proposals.length} ${proposals.length === 1 ? "suggestion" : "suggestions"}`}</h2>
        {pages > 1 && (
          <div className="flex items-center gap-3">
            <Button
              size="icon"
              aria-label="Previous suggestions"
              disabled={!current}
              onClick={() => setPage(current - 1)}
            >
              <ChevronLeft size={16} />
            </Button>
            {current + 1} / {pages}
            <Button
              size="icon"
              aria-label="Next suggestions"
              disabled={current + 1 >= pages}
              onClick={() => setPage(current + 1)}
            >
              <ChevronRight size={16} />
            </Button>
          </div>
        )}
      </div>
      {skipped.length > 0 && (
        <details className="skipped">
          <summary>{skipped.length} skipped</summary>
          <ul>
            {skipped.map(({ path, reason }, index) => (
              <li key={index}>
                <bdi>{relative(path, folder)}</bdi> · {reason}
              </li>
            ))}
          </ul>
        </details>
      )}
      {!proposals.length && <p className="description">No changes to preview.</p>}
      <ul>
        {proposals.slice(start, start + pageSize).map((item) => (
          <ProposalRow mode={mode} item={item} key={item.fileId} folder={folder} outcome={outcomes?.[item.fileId]}>
            {actions?.(item)}
          </ProposalRow>
        ))}
      </ul>
    </section>
  )
}

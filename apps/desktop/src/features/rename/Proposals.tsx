import { useState, type ReactNode } from "react"
import { ArrowRight, ChevronDown, ChevronLeft, ChevronRight, FileText } from "lucide-react"
import { Button } from "../../components/ui/controls"
import type { Proposal, ScanResult } from "../../lib/types"
import { NameTrace, readable } from "./NameTrace"

const pageSize = 12

function relative(path: string, root: string) {
  const base = root.replace(/[\\/]+$/, "")
  return path.startsWith(base) && /^[\\/]/.test(path.slice(base.length))
    ? path.slice(base.length + 1) : path
}

function ProposalRow({ item, folder, children, outcome }: { item: Proposal; folder: string; children?: ReactNode; outcome?: string }) {
  const trace = item.decisionTrace
  const [expanded, setExpanded] = useState(false)
  const notes = [...trace.sanitizationNotes, ...trace.validationWarnings,
    ...item.warnings.map(warning => warning.kind === "uncertainProjectMarker"
      ? `Check project marker ${warning.marker} in ${warning.path}.` : warning.detail)]
  return (
    <li className="proposal">
      {children}
      <button type="button" className="proposal-summary" aria-expanded={expanded}
        onClick={() => setExpanded(!expanded)}>
        <FileText size={17} />
        <bdi>{relative(item.sourcePath, folder)}</bdi>
        <ArrowRight size={15} />
        <bdi>{relative(item.proposedDestPath, folder)}</bdi>
        <span className={item.confidenceBand === "high" && !notes.length ? "positive" : "caution"}>
          {readable(item.category)} · {Math.round(100 * item.confidence)}%
          {notes.length > 0 && " · Check details"}
        </span>
        <span className="trace-toggle">Why this name? <ChevronDown size={15} /></span>
      </button>
      {outcome && <p className="col-span-full text-sm">{outcome}</p>}
      {expanded && <div className="proposal-detail">
        <NameTrace tokens={trace.tokens} />
        {trace.evidence.map((evidence, index) =>
          <p key={index}><strong>{evidence.label}</strong> · <bdi>{evidence.detail}</bdi></p>)}
        {notes.map((note, index) => <p className="caution" key={index}>{note}</p>)}
      </div>}
    </li>
  )
}

export function Proposals({ skipped = [], folder, proposals, actions, outcomes }: {
  outcomes?: Record<string, string>
  actions?: (item: Proposal) => ReactNode
  skipped?: ScanResult["skipped"]; folder: string; proposals: Proposal[]
}) {
  const [page, setPage] = useState(0)
  const pages = Math.ceil(proposals.length / pageSize)
  const current = Math.min(page, Math.max(0, pages - 1))
  const start = current * pageSize
  return (
    <section className="proposals" aria-label="Preview results">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <h2 role="status">{`${proposals.length} ${proposals.length === 1 ? "suggestion" : "suggestions"}`}</h2>
        {pages > 1 && <div className="flex items-center gap-3">
          <Button size="icon" aria-label="Previous suggestions" disabled={!current}
            onClick={() => setPage(current - 1)}><ChevronLeft size={16} /></Button>
          {current + 1} / {pages}
          <Button size="icon" aria-label="Next suggestions" disabled={current + 1 >= pages}
            onClick={() => setPage(current + 1)}><ChevronRight size={16} /></Button>
        </div>}
      </div>
      {skipped.length > 0 && <details className="skipped">
        <summary>{skipped.length} skipped</summary>
        <ul>{skipped.map(({ path, reason }, index) =>
          <li key={index}><bdi>{relative(path, folder)}</bdi> · {reason}</li>)}</ul>
      </details>}
      {!proposals.length && <p className="description">No eligible files found in this folder.</p>}
      <ul>{proposals.slice(start, start + pageSize).map(item =>
        <ProposalRow item={item} key={item.fileId} folder={folder} outcome={outcomes?.[item.fileId]}>{actions?.(item)}</ProposalRow>)}</ul>
    </section>
  )
}

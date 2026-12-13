import { useEffect, useRef, useState } from "react"
import { Input } from "@base-ui/react/input"
import {
  ArrowUpRight, FileText, Folder, FolderCog, FolderGit2, FolderOpen, ScanLine,
  ShieldCheck, ShieldX, Terminal, X,
} from "lucide-react"
import { Button, ErrorMessage, Hint } from "../../components/ui/controls"
import { checkPathSafety, isBrowserPreview } from "../../lib/ipc"
import { errorMessage } from "../../lib/error"
import { explainBlock } from "../../lib/reasons"
import type { SafetyCheckResult } from "../../lib/types"
import { PathAnatomy } from "./PathAnatomy"
import { VerdictStamp } from "./VerdictStamp"

const samples = [
  { label: "invoice.pdf", path: "C:\\Users\\me\\Downloads\\invoice.pdf", Icon: FileText },
  { label: "System32", path: "C:\\Windows\\System32", Icon: FolderCog },
  { label: "/etc/passwd", path: "/etc/passwd", Icon: Terminal },
  { label: ".git", path: "C:\\Users\\me\\Projects\\my-app\\.git", Icon: FolderGit2 },
]

function Verdict({ result }: { result: SafetyCheckResult }) {
  const { allowed, reason, warnings } = result
  const preview = isBrowserPreview()
  return (
    <div className={`verdict ${allowed ? "allowed" : "blocked"}`} role="status">
      <VerdictStamp allowed={allowed} preview={preview} />
      <div>
        <div className="flex flex-wrap items-center gap-2">
          <strong>{allowed ? "Allowed" : "Blocked"}</strong>
          {!allowed && reason && <code>{reason.kind}</code>}
        </div>
        <p>{allowed
          ? preview ? "This path matches no sample restrictions." : "This path passed the engine’s safety checks."
          : explainBlock(reason)}</p>
        {warnings?.map((warning, index) => (
          <p className="caution" key={index}>
            {warning.kind === "uncertainProjectMarker"
              ? `Review “${warning.path}”. The ${warning.marker} marker may belong to a code project.`
              : warning.detail}
          </p>
        ))}
        {preview && <small>Browser simulation only. No filesystem checks were performed.</small>}
      </div>
    </div>
  )
}

export function SafetyInspector({ expanded, onOpen }: { expanded: boolean; onOpen: () => void }) {
  const [draft, setDraft] = useState({ path: "", watchedRoot: "", immediate: false })
  const [result, setResult] = useState<SafetyCheckResult>()
  const [error, setError] = useState<string>()
  const input = useRef<HTMLInputElement>(null)
  const report = useRef<HTMLDivElement>(null)
  const { path, watchedRoot } = draft
  const ready = !!path.trim()

  function update(nextPath: string, root: string, immediate = false) {
    setResult(undefined)
    setError(undefined)
    setDraft({ path: nextPath, watchedRoot: root, immediate })
  }

  useEffect(() => {
    if (!ready) return
    let active = true
    const timer = window.setTimeout(async () => {
      try {
        const response = await checkPathSafety(watchedRoot ? { path, watchedRoot } : { path })
        if (active) setResult(response)
      } catch (failure) {
        if (active) setError(errorMessage(failure))
      }
    }, draft.immediate ? 0 : 250)

    return () => {
      active = false
      window.clearTimeout(timer)
    }
  }, [draft, path, watchedRoot, ready])

  useEffect(() => {
    // Reveal explicit checks on short windows without moving the view as the user types.
    if (draft.immediate && (result || error)) {
      report.current?.scrollIntoView?.({ block: "nearest" })
    }
  }, [draft.immediate, result, error])

  const Heading = expanded ? "h1" : "h2"
  return (
    <section className={`tool inspector ${expanded ? "expanded" : ""}`} aria-labelledby="inspector-title">
      <div className="tool-heading">
        <ShieldCheck />
        <Heading id="inspector-title">Safety Inspector</Heading>
        {!expanded && (
          <Button variant="quiet" size="small" onClick={onOpen}>
            Open inspector <ArrowUpRight size={15} />
          </Button>
        )}
      </div>
      <p className="description">Check a file or folder against safety rules without changing it.</p>
      <form onSubmit={event => {
        event.preventDefault()
        if (ready) update(path, watchedRoot, true)
      }}>
        {(expanded || watchedRoot) && (
          <label className="field-label">
            Watched folder <span>(optional)</span>
            <span className="field">
              <FolderOpen size={17} />
              <Input value={watchedRoot} autoComplete="off" spellCheck={false}
                placeholder="Limit the check to a folder"
                onValueChange={value => update(path, value)} />
            </span>
          </label>
        )}
        {expanded && <label className="field-label" htmlFor="path">File or folder path</label>}
        <div className="path-row flex gap-2.5">
          <div className="field grow">
            {!result ? <Folder size={18} /> : result.allowed
              ? <ShieldCheck size={18} className="positive" /> : <ShieldX size={18} className="negative" />}
            <Input id="path" ref={input} aria-label="File or folder path" autoComplete="off"
              spellCheck={false} placeholder="Enter a Windows or Linux path…" value={path}
              onValueChange={value => update(value, watchedRoot)} />
            {path && (
              <Button variant="quiet" size="icon" aria-label="Clear path"
                onClick={() => { update("", watchedRoot); input.current?.focus() }}>
                <X size={15} />
              </Button>
            )}
          </div>
          <Button type="submit" variant="solid" size="large" disabled={!ready}>
            <ScanLine size={17} /> Check path
          </Button>
        </div>
      </form>
      <div className="samples flex flex-wrap items-center gap-2">
        <span>Try a sample</span>
        {samples.map(({ Icon, label, path: sample }) => (
          <Hint text={sample} key={sample}>
            <Button variant="chip" size="small" aria-label={`Try ${sample}`} aria-pressed={path === sample}
              onClick={() => update(sample, watchedRoot, true)}>
              <Icon size={14} />{label}
            </Button>
          </Hint>
        ))}
      </div>
      <div className="inspection-report" ref={report}>
        {error ? <ErrorMessage error={error} /> : result ? <>
          <PathAnatomy path={path} reason={result.reason} />
          <Verdict result={result} />
        </> : ready ? <p role="status" className="description">Checking path…</p>
          : expanded && <PathAnatomy path="" />}
      </div>
      {expanded && !ready && (
        <p className="inspector-note">
          {isBrowserPreview() ? "Browser preview checks sample patterns only. Use the desktop app for a live safety check."
            : "FilesMate checks the path locally. This inspection never moves or renames a file."}
        </p>
      )}
    </section>
  )
}

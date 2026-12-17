import { useEffect, useRef, useState } from "react"
import { Dialog } from "@base-ui/react/dialog"
import { Destinations, Filed, fileAway } from "../rename/Destinations"
import { parent } from "../rename/Archive"
import { CheckCircle2, Inbox, LoaderCircle, Pencil, Sparkles } from "lucide-react"
import { Button, ErrorMessage } from "../../components/ui/controls"
import { errorMessage } from "../../lib/error"
import {
  executeBatch,
  rejectProposals,
  resolveConflict,
  reviewQueue,
  suggestContentName,
  type PreviewMode,
} from "../../lib/ipc"
import { useDesktopEvent } from "../../lib/events"
import type { Proposal, ScanResult } from "../../lib/types"
import { Proposals } from "../rename/Proposals"

interface ReviewProps {
  mode?: PreviewMode
  proposals: Proposal[]
  folder: string
  skipped?: ScanResult["skipped"]
  onChange: (items: Proposal[]) => void
  disabled?: boolean
  onHistory: () => void
  setReviewBusy?: (busy: boolean) => void
}

export function Review({
  mode = "both",
  proposals,
  folder,
  skipped,
  onChange,
  disabled,
  setReviewBusy,
  onHistory,
}: ReviewProps) {
  const stop = useRef(false)
  const review = useRef<HTMLFieldSetElement>(null)
  const [suggesting, setSuggesting] = useState(false)
  const [completed, setCompleted] = useState<Proposal[]>([])
  const [folderFilter, setFolderFilter] = useState<string>()
  const filter = proposals.some((p) => parent(p.proposedDestPath) === folderFilter) ? folderFilter : undefined
  const visible =
    filter === undefined ? proposals : proposals.filter((p) => parent(p.proposedDestPath) === filter)
  const [outcomes, setOutcomes] = useState<Record<string, string>>({})
  useEffect(
    () => () => {
      stop.current = true
      setReviewBusy?.(false)
    },
    [setReviewBusy],
  )
  const [selected, setSelected] = useState(new Set<string>())
  const [editing, setEditing] = useState<Proposal>()
  const [name, setName] = useState("")
  const [busy, setBusy] = useState(false)
  const [progress, setProgress] = useState("")
  useDesktopEvent<{ completed: number; total: number }>("batch:progress", (event) => {
    if (busy) setProgress(`Applying ${Math.min(event.completed + 1, event.total)} of ${event.total}…`)
  })
  const [notice, setNotice] = useState("")
  const [error, setError] = useState("")
  const ids = visible.map((p) => p.fileId)
  const checked = ids.filter((id) => selected.has(id))
  const all = checked.length === ids.length

  async function run(action: () => Promise<void>) {
    setCompleted([])
    setBusy(true)
    setReviewBusy?.(true)
    setProgress("")
    setError("")
    setNotice("")
    try {
      await action()
    } catch (err) {
      setError(errorMessage(err))
    } finally {
      setBusy(false)
      setReviewBusy?.(false)
    }
  }

  function suggest() {
    void run(async () => {
      stop.current = false
      setSuggesting(true)
      let next = proposals
      let count = 0
      try {
        for (const id of checked) {
          if (stop.current) break
          setProgress(`Reading file ${++count} of ${checked.length}…`)
          try {
            const item = await suggestContentName(id)
            next = next.map((p) => (p.fileId === id ? item : p))
            onChange(next)
            setOutcomes((prev) => ({ ...prev, [id]: "Name updated. Check it before applying." }))
          } catch (err) {
            setOutcomes((prev) => ({ ...prev, [id]: `Name unchanged. ${errorMessage(err)}` }))
          }
        }
        setSelected(new Set())
        setNotice(
          `${stop.current ? "Stopped. " : ""}Checked ${count} ${count === 1 ? "file" : "files"}. Choose the changes to keep.`,
        )
      } finally {
        setSuggesting(false)
      }
    })
  }

  function decide(approve: boolean) {
    void run(async () => {
      let done = new Set(checked)
      if (approve) {
        const result = await executeBatch(checked)
        done = new Set(result.succeeded.map((op) => op.proposal.fileId))
        const moved = result.succeeded.map((op) => ({
          ...op.proposal,
          proposedDestPath: op.destPath || op.proposal.proposedDestPath,
        }))
        // A visual effect must never prevent recording the native result.
        if (moved.length && mode !== "rename") await fileAway(review.current, moved).catch(() => undefined)
        setCompleted(moved)
        if (done.size) setNotice(`${done.size} ${done.size === 1 ? "file" : "files"} ${mode === "rename" ? "renamed" : "organized"}`)
        setError(result.failed.join(" · "))
      } else {
        await rejectProposals(checked)
        setNotice(`${checked.length} skipped. The files stayed in place.`)
      }
      setSelected(new Set())
      onChange(proposals.filter((p) => !done.has(p.fileId)))
    })
  }

  function resolve(customName?: string) {
    if (!editing) return
    void run(async () => {
      const { updatedProposal } = await resolveConflict(editing.fileId, customName)
      onChange(proposals.map((p) => (p.fileId === editing.fileId ? updatedProposal : p)))
      setEditing(undefined)
    })
  }

  return (
    <>
      {suggesting && (
        <Button
          onClick={() => {
            stop.current = true
          }}
        >
          Stop after this file
        </Button>
      )}
      <fieldset ref={review} disabled={busy || disabled} className="review" data-mode={mode}>
        {notice && (
          <div className="result-notice flow" role="status">
            <CheckCircle2 size={19} />
            {notice}
            {!!completed.length && (
              <Button className="ml-auto" size="small" onClick={onHistory}>
                View in History
              </Button>
            )}
          </div>
        )}
        {error && !editing && <ErrorMessage error={error} />}
        {!proposals.length && !!completed.length && <Filed items={completed} renamed={mode === "rename"} />}
        {!!ids.length && (
          <>
            {mode !== "rename" && <Destinations
              items={proposals}
              filter={filter}
              choose={(path) => {
                setFolderFilter(path)
                setSelected(new Set())
              }}
            />}
            <div className="review-bar">
              <label className="recursive">
                <input type="checkbox" checked={all} onChange={() => setSelected(new Set(all ? [] : ids))} />{" "}
                Select all ({ids.length})
              </label>
              {filter !== undefined && (
                <Button
                  variant="quiet"
                  size="small"
                  onClick={() => {
                    setFolderFilter(undefined)
                    setSelected(new Set())
                  }}
                >
                  Show all
                </Button>
              )}
              {busy ? (
                <span className="ml-auto flow" role="status">
                  <LoaderCircle className="working" size={16} />
                  {progress || "Updating files…"}
                </span>
              ) : (
                <>
                  <div className="ml-auto flow">
                    {checked.length > 0 && (
                      <>
                        {setReviewBusy && mode !== "organize" && (
                          <Button size="small" variant="quiet" onClick={suggest}>
                            <Sparkles size={14} />
                            Name from content
                          </Button>
                        )}
                        <Button size="small" variant="quiet" onClick={() => decide(false)}>
                          Skip
                        </Button>
                      </>
                    )}
                    <Button variant="solid" disabled={!checked.length} onClick={() => decide(true)}>
                      {checked.length
                        ? `Apply to ${checked.length} ${checked.length === 1 ? "file" : "files"}`
                        : "Apply changes"}
                    </Button>
                  </div>
                </>
              )}
            </div>
          </>
        )}
        {ids.length > 0 || skipped?.length || !notice ? (
          <Proposals
            mode={mode}
            key={filter}
            folder={folder}
            proposals={visible}
            skipped={skipped}
            outcomes={outcomes}
            actions={(p) => (
              <div className="row-actions">
                <input
                  type="checkbox"
                  aria-label={`Select ${p.sourcePath}`}
                  checked={selected.has(p.fileId)}
                  onChange={(event) => {
                    const next = new Set(selected)
                    if (event.target.checked) next.add(p.fileId)
                    else next.delete(p.fileId)
                    setSelected(next)
                  }}
                />
                {mode !== "organize" && <Button
                  size="icon"
                  variant="quiet"
                  aria-label={`Edit name for ${p.sourcePath}`}
                  title="Edit name"
                  onClick={() => {
                    setName(p.proposedDestPath.split(/[\\/]/).pop() ?? "")
                    setEditing(p)
                    setError("")
                  }}
                >
                  <Pencil size={14} />
                </Button>}
              </div>
            )}
          />
        ) : null}
        <Dialog.Root
          open={!!editing}
          onOpenChange={(open) => {
            if (!open) setEditing(undefined)
          }}
        >
          <Dialog.Portal>
            <Dialog.Backdrop className="rules-backdrop" />
            <Dialog.Popup className="rules-popup">
              <Dialog.Title>Edit name</Dialog.Title>
              <Dialog.Description>
                Enter a new name with the same file extension. Choose Keep both to avoid replacing another
                file.
              </Dialog.Description>
              <p>{editing?.sourcePath}</p>
              <div className="field">
                <input aria-label="New filename" value={name} onChange={(e) => setName(e.target.value)} />
              </div>
              {error && <ErrorMessage error={error} />}
              <div className="flex gap-2 mt-4">
                <Dialog.Close>Cancel</Dialog.Close>
                <Button className="ml-auto" disabled={busy} onClick={() => resolve()}>
                  Keep both
                </Button>
                <Button variant="solid" disabled={busy || !name.trim()} onClick={() => resolve(name)}>
                  Update preview
                </Button>
              </div>
            </Dialog.Popup>
          </Dialog.Portal>
        </Dialog.Root>
      </fieldset>
    </>
  )
}

export function Queue({ onSettings, onHistory }: { onSettings: () => void; onHistory: () => void }) {
  const [items, setItems] = useState<Proposal[]>()
  const [error, setError] = useState("")
  const [revision, setRevision] = useState(0)
  const refresh = () => setRevision((n) => n + 1)
  useDesktopEvent("watcher:status", refresh)
  useEffect(() => {
    let active = true
    reviewQueue()
      .then((result) => {
        if (active) {
          setItems(result.proposals)
          setError("")
        }
      })
      .catch((err) => {
        if (active) setError(errorMessage(err))
      })
    return () => {
      active = false
    }
  }, [revision])
  return (
    <section className="tool expanded rename">
      <div className="tool-heading">
        <Inbox />
        <h1>Inbox</h1>
        <Button onClick={onSettings}>Manage folders</Button>
      </div>
      <p className="description">
        Review changes for files in your watched folders. Skipping a file leaves it in place.
      </p>
      {error && (
        <ErrorMessage error={error}>
          <Button onClick={refresh}>Retry</Button>
        </ErrorMessage>
      )}
      {items &&
        (items.length ? (
          <Review onHistory={onHistory} folder="" proposals={items} onChange={refresh} />
        ) : (
          <p className="empty-state">You’re all caught up.</p>
        ))}
    </section>
  )
}

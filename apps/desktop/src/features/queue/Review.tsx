import { useEffect, useRef, useState } from "react"
import { Dialog } from "@base-ui/react/dialog"
import { Inbox } from "lucide-react"
import { Button, ErrorMessage } from "../../components/ui/controls"
import { errorMessage } from "../../lib/error"
import { executeBatch, rejectProposals, resolveConflict, reviewQueue, suggestContentName } from "../../lib/ipc"
import { useDesktopEvent } from "../../lib/events"
import type { Proposal, ScanResult } from "../../lib/types"
import { Proposals } from "../rename/Proposals"

interface ReviewProps {
  proposals: Proposal[]
  folder: string
  skipped?: ScanResult["skipped"]
  onChange: (items: Proposal[]) => void
  disabled?: boolean
  setReviewBusy?: (busy: boolean) => void
}

export function Review({ proposals, folder, skipped, onChange, disabled, setReviewBusy }: ReviewProps) {
  const stop = useRef(false)
  const [suggesting, setSuggesting] = useState(false)
  const activeFile = useRef<string | null>(null)
  const [device, setDevice] = useState("")
  useDesktopEvent<{ fileId: string; device: string }>("vision:device", event => {
    if (event.fileId === activeFile.current) setDevice(event.device)
  })
  const [outcomes, setOutcomes] = useState<Record<string, string>>({})
  useEffect(() => () => { stop.current = true; setReviewBusy?.(false) }, [setReviewBusy])
  const [selected, setSelected] = useState(new Set<string>())
  const [editing, setEditing] = useState<Proposal>()
  const [name, setName] = useState("")
  const [busy, setBusy] = useState(false)
  const [progress, setProgress] = useState("")
  useDesktopEvent<{ completed: number; total: number }>("batch:progress", event => {
    if (busy) setProgress(`Applying ${event.completed + 1} of ${event.total}…`)
  })
  const [notice, setNotice] = useState("")
  const [error, setError] = useState("")
  const ids = proposals.map(p => p.fileId)
  const checked = ids.filter(id => selected.has(id))
  const all = checked.length === ids.length

  async function run(action: () => Promise<void>) {
    setBusy(true)
    setReviewBusy?.(true)
    setProgress("")
    setError("")
    setNotice("")
    try { await action() } catch (err) { setError(errorMessage(err)) } finally { setBusy(false); setReviewBusy?.(false) }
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
          activeFile.current = id
          setDevice("")
          setProgress(`Reading file ${++count} of ${checked.length}…`)
          try {
            const item = await suggestContentName(id)
            next = next.map(p => p.fileId === id ? item : p)
            onChange(next)
            setOutcomes(prev => ({ ...prev, [id]: "Content suggestion · check before approving" }))
          } catch (err) {
            setOutcomes(prev => ({ ...prev, [id]: `Kept preview: ${errorMessage(err)}` }))
          }
        }
        setSelected(new Set())
        setNotice(`${stop.current ? "Stopped. " : ""}Checked ${count} ${count === 1 ? "file" : "files"}. Select the suggestions you want to approve.`)
      } finally { activeFile.current = null; setSuggesting(false) }
    })
  }

  function decide(approve: boolean) {
    void run(async () => {
      let done = new Set(checked)
      if (approve) {
        const result = await executeBatch(checked)
        done = new Set(result.succeeded.map(op => op.proposal.fileId))
        setNotice(`${done.size} applied. Review or undo changes in the Undo Ledger.`)
        setError(result.failed.join(" · "))
      } else {
        await rejectProposals(checked)
        setNotice(`${checked.length} skipped. The files stayed in place.`)
      }
      setSelected(new Set())
      onChange(proposals.filter(p => !done.has(p.fileId)))
    })
  }

  function resolve(customName?: string) {
    if (!editing) return
    void run(async () => {
      const { updatedProposal } = await resolveConflict(editing.fileId, customName)
      onChange(proposals.map(p => p.fileId === editing.fileId ? updatedProposal : p))
      setEditing(undefined)
    })
  }

  return <>
    {suggesting && <Button onClick={() => { stop.current = true }}>Stop after this file</Button>}
    <fieldset disabled={busy || disabled} className="review">
    {ids.length > 0 && <div className="review-bar">
      <label className="recursive"><input type="checkbox" checked={all}
        onChange={() => setSelected(new Set(all ? [] : ids))} /> Select all ({ids.length})</label>
      {setReviewBusy && <Button disabled={!checked.length} onClick={suggest}>Suggest names from content</Button>}
      <Button className="ml-auto" disabled={!checked.length} onClick={() => decide(false)}>Reject selected</Button>
      <Button variant="solid" disabled={!checked.length} onClick={() => decide(true)}>Approve {checked.length} {checked.length === 1 ? "file" : "files"}</Button>
    </div>}
    {busy && <p role="status">{progress || "Updating suggestions…"}{suggesting && device && ` · Using ${device}`}</p>}
    {notice && <p role="status" className="practice-notice">{notice}</p>}
    {error && !editing && <ErrorMessage error={error} />}
    {(ids.length > 0 || skipped?.length || !notice) ? <Proposals folder={folder} proposals={proposals} skipped={skipped}
      outcomes={outcomes} actions={p => <div className="row-actions">
        <input type="checkbox" aria-label={`Select ${p.sourcePath}`} checked={selected.has(p.fileId)}
          onChange={event => {
            const next = new Set(selected)
            if (event.target.checked) next.add(p.fileId)
            else next.delete(p.fileId)
            setSelected(next)
          }} />
        <Button size="small" variant="quiet" onClick={() => {
          setName(p.proposedDestPath.split(/[\\/]/).pop() ?? "")
          setEditing(p)
          setError("")
        }}>Edit name</Button>
      </div>} /> : null}
    <Dialog.Root open={!!editing} onOpenChange={open => { if (!open) setEditing(undefined) }}>
      <Dialog.Portal><Dialog.Backdrop className="rules-backdrop" />
        <Dialog.Popup className="rules-popup">
          <Dialog.Title>Resolve filename conflict</Dialog.Title>
          <Dialog.Description>Keep both files with an available suffix or enter a new name. The extension stays locked.</Dialog.Description>
          <p>{editing?.sourcePath}</p>
          <div className="field"><input aria-label="New filename" value={name} onChange={e => setName(e.target.value)} /></div>
          {error && <ErrorMessage error={error} />}
          <div className="flex gap-2 mt-4">
            <Dialog.Close>Cancel</Dialog.Close>
            <Button className="ml-auto" disabled={busy} onClick={() => resolve()}>Keep both</Button>
            <Button variant="solid" disabled={busy || !name.trim()} onClick={() => resolve(name)}>Update preview</Button>
          </div>
        </Dialog.Popup>
      </Dialog.Portal>
    </Dialog.Root>
  </fieldset></>
}

export function Queue({ onSettings }: { onSettings: () => void }) {
  const [items, setItems] = useState<Proposal[]>()
  const [error, setError] = useState("")
  const [revision, setRevision] = useState(0)
  const refresh = () => setRevision(n => n + 1)
  useDesktopEvent("watcher:status", refresh)
  useEffect(() => {
    let active = true
    reviewQueue().then(result => {
      if (active) { setItems(result.proposals); setError("") }
    }).catch(err => { if (active) setError(errorMessage(err)) })
    return () => { active = false }
  }, [revision])
  return <section className="tool expanded rename">
    <div className="tool-heading"><Inbox /><h1>Review Queue</h1><Button onClick={onSettings}>Manage folders</Button></div>
    <p className="description">Check the destination and naming evidence before approving. Rejected suggestions leave files untouched.</p>
    {error && <ErrorMessage error={error}><Button onClick={refresh}>Retry</Button></ErrorMessage>}
    {items && (items.length ? <Review folder="" proposals={items} onChange={refresh} />
      : <p className="empty-state">Your queue is clear. New files from watched folders will appear here.</p>)}
  </section>
}

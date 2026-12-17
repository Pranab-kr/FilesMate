import { useEffect, useState } from "react"
import { Dialog } from "@base-ui/react/dialog"
import { Button, ErrorMessage } from "../../components/ui/controls"
import { errorMessage } from "../../lib/error"
import { batchDetails } from "../../lib/ipc"
import type { OperationRecord, UndoConflictItem, UndoReport } from "../../lib/types"
import { readable } from "../rename/NameTrace"

export function Operations({ batchId, undo, busy }: {
  batchId: string; undo: (opId?: string) => void; busy: boolean
}) {
  const [items, setItems] = useState<OperationRecord[]>()
  const [error, setError] = useState("")
  useEffect(() => {
    let active = true
    batchDetails(batchId).then(result => {
      if (active) setItems(result.operations.filter(op => op.opKind !== "mkdir_created"))
    }).catch(err => { if (active) setError(errorMessage(err)) })
    return () => { active = false }
  }, [batchId])
  const eligible = (op: OperationRecord) => ["committed", "undo_failed"].includes(op.status)
  return <div>
    {error && <ErrorMessage error={error} />}
    {items?.some(op => op.opKind === "create_output" && eligible(op)) &&
      <p>Undo removes unchanged PDF parts. The original and edited parts stay in place.</p>}
    {items?.some(eligible) && <Button className="my-3" variant="solid" disabled={busy} onClick={() => undo()}>Undo group</Button>}
    {items?.map(op => <div className="record-line" key={op.opId}>
      <div><bdi>{op.sourcePath}</bdi> → <bdi>{op.destPath}</bdi>
        <p>{op.status === "committed" ? "Changed" : readable(op.status)} {op.restoredPath && " · " + op.restoredPath}</p></div>
      {eligible(op) && <Button size="small" disabled={busy} onClick={() => undo(op.opId)}>Undo file</Button>}
    </div>)}
  </div>
}

export function UndoFeedback({ report, retry, close, busy, modified, split }: {
  split: boolean
  modified: Set<string>
  report: UndoReport; retry: (item: UndoConflictItem) => void; close: () => void; busy: boolean
}) {
  return <>
    <p role="status" className="practice-notice">{report.restored.length} {split ? "PDF parts removed" : "files restored"} · {report.failed.length} failed</p>
    {report.failed.map(f => <ErrorMessage key={f.opId} error={f.sourcePath + " · " + f.errorMessage} />)}
    <Dialog.Root open={report.conflicts.length > 0} onOpenChange={open => { if (!open) close() }}>
      <Dialog.Portal><Dialog.Backdrop className="rules-backdrop" />
        <Dialog.Popup className="rules-popup">
          <Dialog.Title>Undo needs review</Dialog.Title>
          <Dialog.Description>{split ? "These PDF parts were left in place. The original is unchanged." :
            "These items were left in place. Choose how to restore each file."}</Dialog.Description>
          {report.conflicts.map(item => <div key={item.opId} className="record-line">
            <div><strong>{item.conflict.kind === "sourceOccupied" ? "The original name is taken" : "Check this file"}</strong><p>{item.destPath}{!split && ` → ${item.sourcePath}`}</p>
              {item.conflict.kind === "requiresManualReview" && <p>{item.conflict.reason}</p>}
              {item.conflict.kind === "destinationModified" && <p>{split ? "FilesMate kept this edited PDF." :
                "The contents changed. Restoring moves the current version back."}</p>}
            </div>
            {item.conflict.kind === "sourceOccupied" && <Button disabled={busy} onClick={() => retry(item)}>
              {modified.has(item.opId) ? "Restore modified file with a new name" : "Restore with a new name"}</Button>}
            {!split && item.conflict.kind === "destinationModified" && <Button disabled={busy} onClick={() => retry(item)}>Restore modified file</Button>}
          </div>)}
          <Dialog.Close className="button btn-paper p-2 mt-4">Leave in place</Dialog.Close>
        </Dialog.Popup>
      </Dialog.Portal>
    </Dialog.Root>
  </>
}

import { useState } from "react"
import { Dialog } from "@base-ui/react/dialog"
import { Brush, FolderOpen, Trash2 } from "lucide-react"
import { Button, ErrorMessage } from "../../components/ui/controls"
import { errorMessage } from "../../lib/error"
import { organizeDuplicates, pickFolder, scanCleanup, trashCleanup, type CleanupScan } from "../../lib/ipc"

const titles = { installer: "Old installers", large: "Large, unchanged files", photos: "Similar photos", duplicates: "Identical files" }
const size = (n: number) => n < 1048576 ? `${n.toLocaleString()} bytes` : `${(n / 1048576).toFixed(1)} MiB`

export default function Cleanup({ onLedger }: { onLedger: () => void }) {
  const [folder, setFolder] = useState("")
  const [days, setDays] = useState(90)
  const [mb, setMb] = useState(100)
  const [scan, setScan] = useState<CleanupScan>()
  const [selected, setSelected] = useState(new Set<string>())
  const [confirm, setConfirm] = useState(false)
  const [busy, setBusy] = useState("")
  const [error, setError] = useState("")
  const [message, setMessage] = useState("")
  const [moved, setMoved] = useState(false)
  const groups = scan?.groups ?? []
  const paths = [...selected]
  const copiesOnly = groups.every(g => g.kind === "photos" || g.kind === "duplicates" || !g.items.some(i => selected.has(i.path)))
  const missingKeeper = groups.some(g => (g.kind === "duplicates" || g.kind === "photos") && g.items.every(i => selected.has(i.path)))
  const bytes = groups.flatMap(g => g.items).reduce((n, item) => n + (selected.has(item.path) ? item.size : 0), 0)
  function reset() {
    setScan(undefined)
    setSelected(new Set())
  }
  async function run(label: string, fn: () => Promise<void>) {
    setBusy(label)
    setError("")
    setMessage("")
    setMoved(false)
    try { await fn() } catch (err) { setError(errorMessage(err)) } finally { setBusy("") }
  }
  return <section className="tool expanded desk-panel">
    <div className="tool-heading"><Brush /><h1>Clean up</h1></div>
    <p className="description">Look for duplicate files, similar photos, old installers and large files.</p>
    <fieldset className="filters flow" disabled={!!busy}>
      <Button onClick={() => void run("Selecting…", async () => {
        const value = await pickFolder()
        if (value) { reset(); setFolder(value) }
      })}><FolderOpen size={16} />Choose folder</Button>
      <details><summary>Size and age</summary><label>At least <input type="number" min={0} value={days} onChange={e => { reset(); setDays(Number(e.target.value)) }} /> days old</label>
      <label>Large files ≥ <input type="number" min={1} value={mb} onChange={e => { reset(); setMb(Number(e.target.value)) }} /> MB</label></details>
      <Button variant="solid" disabled={!folder || days < 0 || !Number.isInteger(days) || mb < 1 || !Number.isInteger(mb)}
        onClick={() => void run("Comparing local files…", async () => {
          reset()
          setScan(await scanCleanup(folder, days, mb * 1048576))
        })}>Analyze folder</Button>
    </fieldset>
    <code>{folder}</code>
    {error && <ErrorMessage error={error} />}
    {(message || busy) && <p role="status" className="practice-notice">{busy || message}</p>}
    {moved && <Button onClick={onLedger}>Open History</Button>}
    {scan && <fieldset disabled={!!busy}>
      <div className="review-bar">
        <div className="grow"><strong>{selected.size} selected · {size(bytes)}</strong>
          <p>{size(scan.totalReclaimableBytes)} suggested · {scan.skipped} skipped</p></div>
        <Button variant="solid" disabled={!paths.length || !copiesOnly || missingKeeper} onClick={() => void run("Organizing…", async () => {
          const result = await organizeDuplicates(scan.scanId, paths)
          setMessage(`${result.moved} moved to Duplicates · ${result.failed} failed or need review.`)
          setMoved(result.moved > 0)
          reset()
        })}>Move to Duplicates</Button>
        <Button disabled={!paths.length || missingKeeper} onClick={() => setConfirm(true)}><Trash2 size={15} />Review trash</Button>
      </div>
      <p>{missingKeeper ? "Keep at least one file in each group." : "Move copies to Duplicates for one-click undo. Trash is a separate action."}</p>
      {!groups.length && <p className="empty-state">No candidates found in this scan.</p>}
      {groups.map(({ kind, items }) => {
        const copies = kind === "duplicates" || kind === "photos"
        return <div className="settings-block" key={items[0]?.path}>
          <div className="flow"><h2>{titles[kind]}</h2><span>{items.length}</span>
            {copies && <Button size="small" onClick={() => {
              const next = new Set(selected)
              items.forEach((item, index) => index ? next.add(item.path) : next.delete(item.path))
              setSelected(next)
            }}>Select all except best</Button>}</div>
          {items.map((item, i) => <label key={item.path} className="record-line">
            <input type="checkbox" checked={selected.has(item.path)} onChange={e => {
              const next = new Set(selected)
              if (e.target.checked) next.add(item.path)
              else next.delete(item.path)
              setSelected(next)
            }} />
            <span className="grow"><code>{item.path}</code>
              {copies && i === 0 && <strong className="positive"> · Suggested keep</strong>}
              {kind === "photos" && <small> · {(item.pixels / 1e6).toFixed(2)} MP · sharpness {item.sharpness}</small>}</span>
            <span>{item.ageDays} days · {size(item.size)}</span>
          </label>)}
        </div>
      })}
      <Dialog.Root open={confirm} onOpenChange={setConfirm}>
        <Dialog.Portal><Dialog.Backdrop className="rules-backdrop" />
          <Dialog.Popup className="rules-popup">
            <Dialog.Title>Move {paths.length} selected files to Trash?</Dialog.Title>
            <Dialog.Description>Restore these files from your system Trash or Recycle Bin. They won’t appear in History.</Dialog.Description>
            {paths.map(path => <code className="record-line break-all" key={path}>{path}</code>)}
            <div className="flow"><Button onClick={() => setConfirm(false)}>Cancel</Button>
              <Button variant="solid" onClick={() => {
                setConfirm(false)
                void run("Moving to Trash…", async () => {
                  const result = await trashCleanup(scan.scanId, paths)
                  setMessage(`${result.trashedCount} moved to Trash.`)
                  setError(result.failed.join("\n"))
                  reset()
                })
              }}>Move to Trash</Button></div>
          </Dialog.Popup>
        </Dialog.Portal>
      </Dialog.Root>
    </fieldset>}
  </section>
}

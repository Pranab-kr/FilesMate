import { useState } from "react"
import { FileStack } from "lucide-react"
import { Button, ErrorMessage } from "../../components/ui/controls"
import { errorMessage } from "../../lib/error"
import { pickFiles, previewPdf, splitPdf } from "../../lib/ipc"
import type { PdfPreview } from "../../lib/types"

export function PdfSplit({ onLedger }: { onLedger: () => void }) {
  const [file, setFile] = useState("")
  const [preview, setPreview] = useState<PdfPreview>()
  const [created, setCreated] = useState<string[]>([])
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState("")
  const parts = preview?.segments ?? []
  const folder = file.slice(0, Math.max(file.lastIndexOf("/"), file.lastIndexOf("\\")))
  const valid = parts.length > 1 && parts.every((p, i) =>
    Number.isInteger(p.endPage) && p.endPage >= p.startPage && p.endPage <= (preview?.pageCount ?? 0)
    && (i === 0 ? p.startPage === 1 : p.startPage - 1 === parts[i - 1]?.endPage)
    && /^[^/\\]+\.pdf$/i.test(p.outputFilename))
  async function run(action: () => Promise<void>) {
    setBusy(true)
    setError("")
    try { await action() } catch (e) { setError(errorMessage(e)) } finally { setBusy(false) }
  }
  async function choose() {
    const files = await pickFiles()
    const [path] = files
    if (!path) return
    if (files.length !== 1 || !/\.pdf$/i.test(path)) throw new Error("Select one PDF.")
    setPreview(undefined)
    setCreated([])
    setFile(path)
    setPreview(await previewPdf(path))
  }
  function change(i: number, end: number) {
    if (!preview) return
    const segments = parts.map((p, j) => j === i ? { ...p, endPage: end } : j === i + 1 ? { ...p, startPage: end + 1 } : p)
    setPreview({ ...preview, segments })
  }
  function add() {
    if (!preview) return
    const segments = [...parts]
    const i = segments.findIndex(p => p.endPage > p.startPage)
    const p = segments[i]
    if (!p) return
    let n = parts.length + 1
    let name: string
    do {
      name = file.split(/[\\/]/).pop()!.replace(/\.pdf$/i, `-${String(n++).padStart(2, "0")}.pdf`)
    } while (parts.some(part => part.outputFilename === name))
    segments.splice(i, 1, { ...p, endPage: p.startPage }, { ...p, startPage: p.startPage + 1, outputFilename: name })
    setPreview({ ...preview, segments })
  }
  function merge(i: number) {
    if (!preview) return
    const segments = [...parts]
    const left = parts[i], right = parts[i + 1]
    if (!left || !right) return
    segments.splice(i, 2, { ...left, endPage: right.endPage })
    setPreview({ ...preview, segments })
  }
  return <fieldset className="settings-block" disabled={busy}>
    <div className="flow"><FileStack size={21} /><h2>Split a PDF</h2>
      <Button className="ml-auto" onClick={() => void run(choose)}>Choose PDF</Button></div>
    <p>Review the page ranges, then save the parts beside the original. The original stays intact. No AI pack required.</p>
    {file && <code>{file}</code>}
    {preview && <>
      <p>{preview.pageCount} pages · Check the suggested boundaries. Split copies omit annotations and bookmarks.</p>
      {parts.map((p, i) => <div className="filters flow" key={i}>
        <label>Pages {p.startPage} to <input type="number" aria-label={`Last page of part ${i + 1}`} min={p.startPage}
          max={(parts[i + 1]?.endPage ?? preview.pageCount + 1) - 1} value={p.endPage || ""} readOnly={i === parts.length - 1}
          onChange={e => change(i, Number(e.target.value))} /></label>
        <input className="grow" aria-label={`Filename for part ${i + 1}`} value={p.outputFilename}
          onChange={e => setPreview({ ...preview, segments: parts.map((part, j) => i === j ? { ...part, outputFilename: e.target.value } : part) })} />
        {i < parts.length - 1 && <Button size="small" onClick={() => merge(i)}>Merge next</Button>}
      </div>)}
      <div className="flow">
        <Button disabled={parts.length >= Math.min(64, preview.pageCount)} onClick={add}>Add split</Button>
        <Button variant="solid" disabled={!valid} onClick={() => void run(async () => {
          const result = await splitPdf(file, folder, preview)
          setCreated(result.createdPaths)
          setPreview(undefined)
        })}>Create {parts.length} PDFs</Button>
      </div>
    </>}
    {busy && <p role="status">Processing PDF…</p>}
    {error && <ErrorMessage error={error} />}
    {!!created.length && <div role="status"><p>Created {created.length} PDFs</p>
      {created.map(path => <p key={path}><code>{path}</code></p>)}
      <Button onClick={onLedger}>Open Undo Ledger</Button></div>}
  </fieldset>
}

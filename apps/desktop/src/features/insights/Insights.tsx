import { useEffect, useState } from "react"
import { ChartNoAxesCombined, FileArchive, FileSpreadsheet } from "lucide-react"
import { Button, ErrorMessage } from "../../components/ui/controls"
import { errorMessage } from "../../lib/error"
import { exportSpending, pickFolder, spending, type Spending } from "../../lib/ipc"
import { Details } from "../search/Search"

const charts = { months: "Monthly spending", vendors: "Top vendors", categories: "Document categories" }
type Slice = { field: keyof typeof charts; value: string }

export default function Insights({ onSearch }: { onSearch: () => void }) {
  const [fromDate, setFrom] = useState("")
  const [toDate, setTo] = useState("")
  const [folderFilter, setFolder] = useState("")
  const [revision, setRevision] = useState(0)
  const [report, setReport] = useState<Spending>()
  const [currency, setCurrency] = useState("")
  const [slice, setSlice] = useState<Slice>()
  const [selected, setSelected] = useState("")
  const [error, setError] = useState("")
  const [bom, setBom] = useState(true)
  const [busy, setBusy] = useState(false)
  const [message, setMessage] = useState("")
  const filter = { fromDate: fromDate || undefined, toDate: toDate || undefined, folderFilter: folderFilter || undefined }
  useEffect(() => {
    let live = true
    setReport(undefined)
    setError("")
    setSelected("")
    setSlice(undefined)
    setMessage("")
    void spending({ fromDate: fromDate || undefined, toDate: toDate || undefined, folderFilter: folderFilter || undefined })
      .then(data => { if (live) setReport(data) })
      .catch(err => { if (live) setError(errorMessage(err)) })
    return () => { live = false }
  }, [fromDate, toDate, folderFilter, revision])
  async function save(zip: boolean) {
    setError("")
    setMessage("")
    setBusy(true)
    try {
      const path = await exportSpending(filter, zip, bom)
      if (path) setMessage(`Saved ${path}`)
    } catch (err) { setError(errorMessage(err)) } finally { setBusy(false) }
  }
  const bucket = report?.byCurrency.find(b => b.currency === currency) ?? report?.byCurrency[0]
  const receipts = bucket?.receipts.filter(r => !slice || {
    months: r.date.slice(0, 7) || "Undated", vendors: r.vendor, categories: r.category,
  }[slice.field] === slice.value)
  return <section className="tool expanded desk-panel">
    <div className="tool-heading"><ChartNoAxesCombined /><h1>Spending insights</h1>
      <Button onClick={() => setRevision(n => n + 1)}>Refresh</Button></div>
    <p className="description">Indexed receipts and invoices, in their original currencies. Check extracted values against the source before filing.</p>
    <fieldset className="filters flow" disabled={busy}>
      <label>From <input type="date" value={fromDate} onChange={e => setFrom(e.target.value)} /></label>
      <label>To <input type="date" value={toDate} onChange={e => setTo(e.target.value)} /></label>
      <Button onClick={() => void pickFolder().then(p => { if (p) setFolder(p) }).catch(e => setError(errorMessage(e)))}>Filter by folder</Button>
      {folderFilter && <><code>{folderFilter}</code><Button onClick={() => setFolder("")}>All folders</Button></>}
    </fieldset>
    {error && <ErrorMessage error={error} />}
    {!report && !error && <p role="status">Reading indexed receipts…</p>}
    {report && <p>{report.receiptCount} documents · {report.skipped} unavailable or missing a currency amount</p>}
    {report && !bucket && <div className="empty-state"><p>No matching receipts. Index a folder in File Search or adjust your filters.</p>
      <Button onClick={onSearch}>Open File Search</Button></div>}
    {bucket && report && <><div className="flow mt-4">
      {report.byCurrency.map(b => <Button key={b.currency} variant={b === bucket ? "solid" : "paper"}
        aria-pressed={b === bucket} onClick={() => { setCurrency(b.currency); setSlice(undefined); setSelected("") }}>
        {b.currency} {b.total} · {b.receipts.length}
      </Button>)}
    </div>
    <div className="spending-charts">
      {(Object.keys(charts) as (keyof typeof charts)[]).map(field => {
        const entries = Object.entries(bucket[field])
        if (field !== "months") entries.sort((a, b) => Number(b[1]) - Number(a[1]))
        const rows = field === "vendors" ? entries.slice(0, 10) : entries
        const max = rows.reduce((n, [, value]) => Math.max(n, Number(value)), 0) || 1
        return <section key={field}><h2 className="eyebrow">{charts[field]} · {bucket.currency}</h2>
          {rows.map(([label, value]) => <button type="button" key={label} aria-label={`${label} ${value} ${bucket.currency}`}
            aria-pressed={slice?.field === field && slice.value === label}
            onClick={() => { setSlice({ field, value: label }); setSelected("") }}>
            <span>{label}</span><strong>{value}</strong>
            <svg aria-hidden="true" viewBox="0 0 100 6" preserveAspectRatio="none">
              <rect width="100" height="6" fill="var(--line)" />
              <rect width={100 * Number(value) / max} height="6" fill="currentColor" />
            </svg>
          </button>)}
        </section>
      })}
    </div>
    <div className="flow"><strong>{slice?.value ?? "All documents"} · {receipts?.length}</strong>
      {slice && <Button size="small" onClick={() => { setSelected(""); setSlice(undefined) }}>Clear chart filter</Button>}</div>
    <div className={selected ? "file-split" : ""}>
      <div className="file-scroll">{receipts?.map(r => <button type="button" className="file-row" key={r.sourcePath}
        onClick={() => setSelected(r.sourcePath)}>
        <span className="grow"><strong>{r.vendor} · {r.date || "Undated"}</strong><small>{r.sourcePath}</small></span>
        <b>{bucket.currency} {r.amount}</b>
      </button>)}</div>
      {selected && <Details key={selected} path={selected} />}
    </div>
    <fieldset className="review-bar" disabled={busy}>
      <strong>Export all {report.receiptCount} matching documents across currencies</strong>
      <label><input type="checkbox" checked={bom} onChange={e => setBom(e.target.checked)} /> Excel UTF-8 BOM</label>
      <Button onClick={() => void save(false)}><FileSpreadsheet size={16} />Export CSV</Button>
      <Button variant="solid" onClick={() => void save(true)}><FileArchive size={16} />Tax Pack ZIP</Button>
    </fieldset>
    {(busy || message) && <p role="status">{busy ? "Exporting…" : message}</p>}</>}
  </section>
}

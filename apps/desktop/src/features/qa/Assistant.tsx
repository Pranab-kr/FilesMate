import { useEffect, useState } from "react"
import { listen } from "@tauri-apps/api/event"
import { Sparkles } from "lucide-react"
import { Button, ErrorMessage } from "../../components/ui/controls"
import { errorMessage } from "../../lib/error"
import { useDesktopEvent } from "../../lib/events"
import * as ipc from "../../lib/ipc"
import type { Answer, AssistantStatus, Summary, AnalyzedDocument } from "../../lib/types"
import { PdfSplit } from "../pdf-split/PdfSplit"
import { Details } from "../search/Search"

// Subscribe before invoking: an empty index may complete before the IPC
// acknowledgement. Match by request ID even in that case.
async function ask(question: string, paths: string[]) {
  const early = new Map<string, Answer>()
  let id = ""
  let finish: (a: Answer) => void
  const result = new Promise<Answer>(resolve => { finish = resolve })
  const stop = await listen<Answer>("qa:completed", ({ payload }) => {
    if (!id) early.set(payload.requestId, payload)
    else if (id === payload.requestId) finish(payload)
  }, { target: "main" })
  let timer: ReturnType<typeof setTimeout> | undefined
  try {
    id = (await ipc.askFiles(question, paths)).requestId
    const answer = early.get(id) ?? await Promise.race([result, new Promise<never>((_, reject) => {
      timer = setTimeout(() => reject(new Error("The local assistant timed out.")), 600_000)
    })])
    if (answer.error) throw new Error(answer.error)
    return answer
  } finally {
    clearTimeout(timer)
    stop()
  }
}

export function Assistant({ onSettings, onLedger, selection }: { onSettings: () => void; onLedger: () => void; selection?: string[] }) {
  const [status, setStatus] = useState<AssistantStatus>()
  const [scope, setScope] = useState<string[]>([])
  const selected = scope.length === 1 ? scope[0] : undefined
  const [question, setQuestion] = useState("")
  const [page, setPage] = useState(1)
  const [answer, setAnswer] = useState<Answer>()
  const [summary, setSummary] = useState<Summary>()
  const [scan, setScan] = useState<AnalyzedDocument>()
  const [source, setSource] = useState("")
  const [busy, setBusy] = useState("")
  const [error, setError] = useState("")
  const refresh = () => { void ipc.assistantStatus().then(setStatus).catch(e => setError(errorMessage(e))) }
  useEffect(refresh, [])
  useEffect(() => { if (selection) select(selection) }, [selection])
  useDesktopEvent("model:status_changed", refresh)
  function reset() {
    setSource("")
    setAnswer(undefined)
    setSummary(undefined)
    setScan(undefined)
    setError("")
  }
  async function run(label: string, fn: () => Promise<void>) {
    reset()
    setBusy(label)
    try { await fn() } catch (e) { setError(errorMessage(e)) } finally { setBusy("") }
  }
  function select(paths: string[]) {
    reset()
    setPage(1)
    setScope(paths)
  }
  return <section className="tool expanded desk-panel">
    <div className="tool-heading"><Sparkles /><h1>Ask FilesMate</h1>
      <Button onClick={onSettings}>Model settings</Button></div>
    <p className="description">Ask about indexed files or summarize a selection. Answers include the exact passages used.</p>
    {status && !status.textReady && <div className="review-bar">
      {status.totalRamMb < 7500 ? <p>Questions and summaries need 8 GB RAM. PDF splitting is available below.</p>
        : <div><strong>Enable the local assistant</strong>
          <p>Choose Qwen 3.5 2B in Settings for text, or SmolVLM for image analysis.</p>
          {!status.llamaConfigured && <p>Set the local llama-server path and checksum using FILESMATE_LLAMA_SERVER and FILESMATE_LLAMA_SERVER_SHA256, then restart FilesMate.</p>}
        </div>}
    </div>}
    {status?.speechReady && <p>Reindex recordings in File Search to include the first three minutes of English speech.</p>}
    {status && (status.textReady || status.visionReady) && <fieldset disabled={!!busy} className="settings-block">
      <div className="flow"><Button onClick={() => void run("Selecting files…", async () => {
        const files = await ipc.pickFiles()
        if (files.length) select(files)
      })}>Choose files</Button>
        {status.textReady && <Button onClick={() => void run("Selecting folder…", async () => {
          const folder = await ipc.pickFolder()
          if (folder) select([folder])
        })}>Choose folder</Button>}
        {scope.length > 0 && <Button variant="quiet" onClick={() => select([])}>Clear selection</Button>}</div>
      {scope.length ? scope.map(path => <p key={path}><code>{path}</code></p>) : <p>{status.textReady ? "Searching all indexed files" : "Select a scan to analyze."}</p>}
      {status.textReady && <form className="filters flow" onSubmit={event => {
        event.preventDefault()
        if (question.trim()) void run("Analyzing and verifying citations…", async () => setAnswer(await ask(question, scope)))
      }}>
        <input className="grow" value={question} aria-label="Question" placeholder="When is the Acme invoice due?"
          onChange={e => { reset(); setQuestion(e.target.value) }} />
        <Button type="submit" variant="solid" disabled={!question.trim()}>Ask</Button>
        <Button disabled={!scope.length} onClick={() => void run("Summarizing…", async () =>
          setSummary((await ipc.summarizeFiles(scope)).summary))}>Summarize selection</Button>
      </form>}
      {status.visionReady && selected && <div className="filters flow">
        <label>Page <input type="number" min={1} value={page} onChange={e => setPage(Number(e.target.value))} /></label>
        <Button onClick={() => void run("Reading scan…", async () => setScan(await ipc.analyzeDocument(selected, page)))}>Analyze image or scan</Button>
      </div>}
    </fieldset>}
    {busy && <p role="status">{busy}</p>}
    {error && <ErrorMessage error={error} />}
    {answer && <div aria-live="polite">
      <div className="whitespace-pre-wrap">{answer.answer}</div>
      {answer.citations.map((c, i) => <div className="record-line" key={i}><div>
        <button className="underline text-left" onClick={() => setSource(c.path)}>[{i + 1}] <bdi>{c.path}</bdi>
          {c.pageNumber != null && ` · page ${c.pageNumber}`}{c.startMs != null && ` · ${c.startMs / 1000}s`}</button>
        <p>“{c.quote}”</p></div></div>)}
      {source && <Details key={source} path={source} />}
    </div>}
    {summary && <div>
      <p>Generated from {summary.sampled ? "a sample of 12 indexed passages" : "indexed passages"}. Check details against the originals.</p>
      {(["keyPoints", "dates", "actionItems", "entities"] as const).map((key, i) =>
        <div key={key}><h3 className="eyebrow">{["Key points", "Dates", "Action items", "Entities"][i]}</h3>
          {summary[key].map((value, j) => <p key={j}>{value}</p>)}</div>)}
    </div>}
    {scan && <div><strong>Suggested fields · verify against the original</strong>
      <p>{[scan.title, scan.category, scan.vendorOrSender, scan.documentDate, scan.referenceId, scan.currency, scan.totalAmount].filter(Boolean).join(" · ")}</p>
      {scan.evidenceQuotes.map((v, i) => <p key={i}>“{v}”</p>)}</div>}
    <PdfSplit onLedger={onLedger} />
  </section>
}

import { Activity, ArrowRight, Box, Check, Cpu, Database, Monitor, RefreshCw } from "lucide-react"
import { ArchiveArt } from "./ArchiveArt"
import { Button, ErrorMessage } from "../../components/ui/controls"
import type { Engine } from "./useEngine"

function platformName(value?: string) {
  return value ? value.charAt(0).toUpperCase() + value.slice(1) : "—"
}

export function Health({ engine, onRename }: { engine: Engine; onRename: () => void }) {
  const { info, error, busy, latency, preview, refresh } = engine
  const ready = !!info?.journalReady
  const title = error ? "Engine unavailable"
    : !info ? "Checking your workspace"
    : !ready ? "Journal unavailable" : <>Give files <em>better names.</em></>

  return (
    <section className="health" aria-label="Engine and journal health">
      <div className="health-hero">
        <ArchiveArt ready={ready} />
        <div className="health-copy">
          <div className={`eyebrow ${ready ? "positive" : "caution"}`}>
            <span className="status-dot" /> {ready ? "Workspace ready" : "System health"}
          </div>
          <h1>{title}</h1>
          {error ? <ErrorMessage error={error} /> :
            <p>{preview ? "Explore a sample receipt and see how each part of its name is chosen."
              : ready ? "Preview names from file contents, dates and your own rules."
              : info ? "The engine is connected. Check the journal before making changes."
              : "Connecting to the local engine…"}</p>}
          <div className="hero-actions flex flex-wrap items-center gap-3">
            {ready && <Button variant="solid" onClick={onRename}>
              Open Smart Rename <ArrowRight size={16} />
            </Button>}
            <Button onClick={refresh} disabled={busy} aria-busy={busy}>
              <RefreshCw size={15} className={busy ? "working" : ""} /> Re-ping Engine
            </Button>
            <output className="latency inline-flex items-center gap-2" aria-label="Ping latency">
              {latency !== undefined && <><Activity size={16} /> {latency < 0.1 ? "<0.1" : latency.toFixed(1)} ms</>}
            </output>
          </div>
        </div>
      </div>
      <dl className="health-stats">
        <div><dt><Box /> App version</dt><dd>{info ? "v" + info.appVersion : "—"}</dd></div>
        <div><dt><Cpu /> Core version</dt><dd>{info ? "v" + info.coreVersion : "—"}</dd></div>
        <div><dt><Monitor /> Platform</dt><dd>{platformName(info?.platform)}</dd></div>
        <div>
          <dt><Database /> Move journal</dt>
          <dd className={ready ? "positive" : "caution"}>
            {ready ? <><Check size={15} /> Ready</> : info ? "Unavailable" : "—"}
          </dd>
        </div>
      </dl>
    </section>
  )
}

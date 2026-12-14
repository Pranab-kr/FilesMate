import { useEffect, useState } from "react"
import { FolderPlus, Settings2 } from "lucide-react"
import { Button, ErrorMessage, Toggle } from "../../components/ui/controls"
import { useDesktopEvent } from "../../lib/events"
import { errorMessage } from "../../lib/error"
import * as ipc from "../../lib/ipc"
import type { ModelPackStatus, Settings as Preferences, WatchMode, WorkerHealth } from "../../lib/types"
import { Rules } from "../rename/Rules"

type Watches = Awaited<ReturnType<typeof ipc.watchedFolders>>
type Progress = { packId: string; downloadedBytes: number; totalBytes: number; stage: string }
const packLabels: Record<string, string> = {
  rapidocr: "Scanned text · RapidOCR", "bge-small-en-v1.5": "Semantic search · BGE Small",
  smolvlm: "Name pictures and scans · SmolVLM2", "whisper-base-en-q5": "Search spoken words · Whisper",
}
const scopes: Record<string, string> = { rapidocr: "ocr", "bge-small-en-v1.5": "search", smolvlm: "vision", "whisper-base-en-q5": "speech" }
const packHelp: Record<string, string> = {
  rapidocr: "Reads text from screenshots and scanned pages for search and rename suggestions.",
  "bge-small-en-v1.5": "Finds files by meaning, even when your search uses different words. Best for English.",
  smolvlm: "In Smart Rename, select pictures and choose Suggest names from content. Check each name: the model can miss or misidentify objects. Needs 8 GB RAM. Uses a supported dedicated GPU when available, otherwise CPU.",
  "whisper-base-en-q5": "Index a folder in Search to find spoken phrases in the first three minutes of English recordings. Needs 4 GB RAM.",
}
const mb = (n: number) => (n / 1048576).toFixed(1) + " MiB"

export function Settings() {
  const [folders, setFolders] = useState<Watches>()
  const [settings, setSettings] = useState<Preferences>()
  const [mode, setMode] = useState<WatchMode>("queueOnly")
  const [delay, setDelay] = useState(2000)
  const [packs, setPacks] = useState<ModelPackStatus[]>([])
  const [progress, setProgress] = useState<Record<string, Progress | undefined>>({})
  const [worker, setWorker] = useState<WorkerHealth>()
  const [hardware, setHardware] = useState<Awaited<ReturnType<typeof ipc.getHardwareProfile>>>()
  const [runtime, setRuntime] = useState<Awaited<ReturnType<typeof ipc.aiStatus>>>()
  const [error, setError] = useState("")
  const [revision, setRevision] = useState(0)
  const [busy, setBusy] = useState(false)
  const [menuNotice, setMenuNotice] = useState("")
  const refresh = () => setRevision(n => n + 1)
  const fail = (err: unknown) => setError(errorMessage(err))

  useEffect(() => {
    void ipc.getSettings().then(({ settings }) => {
      setSettings(settings)
      setDelay(settings.defaultSettleMs)
    }).catch(fail)
    void ipc.getHardwareProfile().then(setHardware).catch(fail)
  }, [])
  useEffect(() => {
    let live = true
    void ipc.watchedFolders().then(data => { if (live) setFolders(data) }).catch(fail)
    void ipc.aiStatus().then(data => { if (live) setRuntime(data) }).catch(fail)
    void ipc.listModelPacks().then(data => {
      if (live) {
        setPacks(data.packs)
        if (data.progress) setProgress(prev => ({ ...data.progress, ...prev }))
      }
    }).catch(fail)
    void ipc.workerHealth().then(data => { if (live) setWorker(data) }).catch(fail)
    return () => { live = false }
  }, [revision])
  useDesktopEvent("watcher:status", refresh)
  useDesktopEvent<Progress>("model:download_progress", event => setProgress(prev => ({ ...prev, [event.packId]: event })))
  useDesktopEvent<{ packId: string; error?: string }>("model:status_changed", event => {
    setProgress(prev => ({ ...prev, [event.packId]: undefined }))
    if (event.error) setError(event.error)
    refresh()
  })

  async function run(action: () => Promise<unknown>) {
    setError("")
    setBusy(true)
    try { await action(); refresh() } catch (err) { fail(err) } finally { setBusy(false) }
  }
  const save = (patch: Partial<Preferences>) => void run(async () => setSettings((await ipc.updateSettings(patch)).settings))
  const valid = Number.isInteger(delay) && delay >= 1000 && delay <= 10000
  const paused = folders?.status.paused
  return <section className="tool expanded desk-panel">
    <div className="tool-heading"><Settings2 /><h1>Settings</h1>
      <Button onClick={refresh}>Refresh</Button></div>
    <p className="description">Watch new and changed files in the top level of each folder while FilesMate is running.</p>
    {error && <ErrorMessage error={error} />}
    {folders?.status.error && <ErrorMessage error={folders.status.error} />}
    <fieldset disabled={busy} className="settings-block">
      <h2>File manager menus</h2>
      <p>Add Organize and Smart Rename for this user. Restart the file manager to refresh its menus.</p>
      {(document.documentElement.dataset.platform === "windows" ? ["Explorer"] : ["Nautilus", "Dolphin", "Thunar"]).map(manager =>
        <div className="record-line" key={manager}>
          <div>{manager}{manager === "Explorer" && " · classic menu"}</div>
          {[true, false].map(enabled => <Button key={String(enabled)} size="small" onClick={() => void run(async () => {
            setMenuNotice("")
            await ipc.setContextMenu(manager.toLowerCase(), enabled)
            setMenuNotice(`${manager} menus ${enabled ? "installed" : "removed"}.`)
          })}>{enabled ? "Install" : "Uninstall"} {manager} menus</Button>)}
        </div>)}
      {menuNotice && <p role="status">{menuNotice}</p>}
    </fieldset>
    <fieldset disabled={busy} className="settings-block">
      <div className="flow"><h2>Watched folders</h2>
        <Rules folder={folders?.folders[0]?.folderPath ?? ""} onChange={refresh} />
        <Button className="ml-auto" disabled={!folders} onClick={() => void run(() => ipc.pauseWatcher(!paused))}>
          {paused ? "Resume all" : "Pause all"}</Button>
      </div>
      {folders?.folders.map(f => <div className="record-line" key={f.folderId}>
        <div><code>{f.folderPath}</code>
          <p>{f.mode === "queueOnly" ? "Review only" : "Automatic · high confidence"} · {f.settleMs} ms
            {!folders.status.active.includes(f.folderId) ? " · Unavailable" : (f.paused || paused) && " · Paused"}</p></div>
        <Button size="small" onClick={() => void run(() => ipc.pauseWatcher(!f.paused, f.folderId))}>{f.paused ? "Resume" : "Pause"}</Button>
        <Button variant="quiet" size="small" onClick={() => void run(() => ipc.removeWatch(f.folderId))}>Remove</Button>
      </div>)}
      <div className="flow filters">
        <select aria-label="New folder mode" value={mode} onChange={e => setMode(e.target.value as WatchMode)}>
          <option value="queueOnly">Review only</option>
          <option value="autoApplyHighConfidence">Automatic · high confidence</option>
        </select>
        <label>Settle delay (ms) <input type="number" min={1000} max={10000} value={delay || ""} onChange={e => setDelay(Number(e.target.value))} /></label>
        {!valid && <span className="caution">Enter 1,000–10,000 ms</span>}
        {settings && settings.defaultSettleMs !== delay && <Button disabled={!valid} size="small" onClick={() => save({ defaultSettleMs: delay })}>Set default</Button>}
        <Button className="ml-auto" variant="solid" disabled={!valid} onClick={() => void run(async () => {
          const folder = await ipc.pickFolder()
          if (folder) await ipc.watchFolder(folder, mode, delay)
        })}><FolderPlus size={16} /> Watch folder</Button>
      </div>
      <p>{mode === "queueOnly" ? "You approve every change, even if a rule allows automatic moves."
        : "FilesMate can move high-confidence matches without asking. You can undo them in the ledger."}</p>
      {settings && <Toggle label="Keep running on close when the tray is available" checked={settings.minimizeToTray}
        onChange={minimizeToTray => save({ minimizeToTray })} />}
    </fieldset>
    <fieldset disabled={busy} className="settings-block">
      <div className="flow"><h2>AI on this device</h2>
        {runtime && <Button className="ml-auto" onClick={() => void run(() => ipc.setAiPaused("all", !runtime.paused?.all))}>
          {runtime.paused?.all ? "Resume AI" : "Pause AI"}</Button>}
      </div>
      {hardware && <p><strong>Tier {hardware.recommendedTier} · {hardware.recommendedTier === 2
        ? "OCR and semantic search recommended" : "Start with built-in naming and keyword search"}</strong>
        {" "}Based on {hardware.totalRamMb.toLocaleString()} MiB RAM. This recommendation doesn’t rate rename quality or enable downloads.</p>}
      <p>Downloads are optional. Reindex folders after changing packs. Removing a pack keeps indexed text and OCR cache entries.</p>
      {runtime && <details className="runtime-help">
        <summary>Advanced details</summary>
        <p>Windows x64 setup includes the required engines. For other platforms or custom installations, use these overrides.</p>
        <p>For SmolVLM, install llama.cpp and set <code>FILESMATE_LLAMA_SERVER</code> and <code>FILESMATE_LLAMA_SERVER_SHA256</code>.</p>
        <p>For audio, install whisper.cpp and set <code>FILESMATE_WHISPER_CLI</code> and <code>FILESMATE_WHISPER_CLI_SHA256</code>.</p>
        <p>Use the full executable path and its SHA-256 hash, then restart FilesMate.</p>
      </details>}
      {packs.map(pack => {
        const id = pack.packId
        const current = progress[id]
        const scope = scopes[id]
        const stopped = scope && runtime?.paused?.[scope]
        const minimum = scope === "vision" ? 7500 : scope === "speech" ? 3800 : 0
        const tooSmall = !!hardware && hardware.totalRamMb < minimum
        return <div key={id} className="record-line"><div>
          <strong>{packLabels[id] ?? id}</strong>
          <p>{packHelp[id]}</p>
          {!!pack.engineUpdateBytes && <p>CPU engine installed. Restart FilesMate after adding GPU support.</p>}
          <p>{tooSmall ? "Not enough memory" : runtime?.paused?.all || stopped ? "Paused" : pack.status === "Ready" ? "Ready" : pack.status === "Error" ? "Needs repair" : "Not installed"} · {mb(pack.diskBytes)} on disk</p>
          <details><summary>Version and license</summary>{pack.version} · {pack.license}</details>
          {current && <label>{current.stage === "VerifyingSha256" ? "Checking files…" : current.stage} <progress value={current.downloadedBytes} max={current.totalBytes} /></label>}
        </div>
          {scope && pack.status === "Ready" && <Button disabled={runtime?.paused?.all} onClick={() => void run(() => ipc.setAiPaused(scope, !stopped))}>{stopped ? "Resume" : "Pause"}</Button>}
          {!!pack.engineUpdateBytes && !current && <Button disabled={tooSmall} onClick={() => void run(() => ipc.downloadModelPack(id))}>Add GPU support · {mb(pack.engineUpdateBytes)}</Button>}
          {current ? <Button onClick={() => void run(() => ipc.cancelModelDownload(id))}>Cancel download</Button>
            : pack.status === "Ready" ? <Button onClick={() => void run(() => ipc.deleteModelPack(id))}>Remove pack</Button>
            : <Button disabled={tooSmall} onClick={() => void run(async () => {
              setProgress(prev => ({ ...prev, [id]: { packId: id, downloadedBytes: 0, totalBytes: pack.totalBytes, stage: "Starting" } }))
              try { await ipc.downloadModelPack(id) }
              catch (err) { setProgress(prev => ({ ...prev, [id]: undefined })); throw err }
            })}>{pack.status === "Error" ? "Repair" : "Set up"} · {mb(pack.totalBytes)}</Button>}
        </div>
      })}
    </fieldset>
    <div className="settings-block">
      <h2>Worker health</h2>
      {hardware && <p>{hardware.cpuCores} CPU cores · {hardware.totalRamMb.toLocaleString()} MiB RAM</p>}
      <div className="flow">
        {worker && <p>{worker.status} · {worker.pid ? "PID " + worker.pid : "Idle"} · {worker.restarts} restarts · {worker.quarantinedCount} quarantined</p>}
        <Button className="ml-auto" disabled={busy} onClick={() => void run(ipc.restartWorker)}>Restart worker</Button>
      </div>
    </div>
  </section>
}

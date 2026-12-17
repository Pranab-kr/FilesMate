import { useEffect, useState } from "react"
import { FolderPlus } from "lucide-react"
import { Button, ErrorMessage, Toggle } from "../../components/ui/controls"
import { useDesktopEvent } from "../../lib/events"
import { errorMessage } from "../../lib/error"
import * as ipc from "../../lib/ipc"
import type { ModelPackStatus, Settings as Preferences, WatchMode } from "../../lib/types"
import { Rules } from "../rename/Rules"

type Watches = Awaited<ReturnType<typeof ipc.watchedFolders>>
type Progress = { packId: string; downloadedBytes: number; totalBytes: number; stage: string }
const packLabels: Record<string, string> = {
  rapidocr: "Read scanned documents", "bge-small-en-v1.5": "Search by meaning",
  smolvlm: "Name pictures and scans", "whisper-base-en-q5": "Search audio",
}
const scopes: Record<string, string> = { rapidocr: "ocr", "bge-small-en-v1.5": "search", smolvlm: "vision", "whisper-base-en-q5": "speech" }
const packHelp: Record<string, string> = {
  rapidocr: "Reads text from screenshots and scanned pages for search and rename suggestions.",
  "bge-small-en-v1.5": "Finds files by meaning, even when your search uses different words. Best for English.",
  smolvlm: "Suggests names for pictures and scans. Check the results before applying. Needs 8 GB of memory.",
  "whisper-base-en-q5": "Find words in the first three minutes of English recordings. Needs 4 GB of memory.",
}
const mb = (n: number) => (n / 1048576).toFixed(1) + " MiB"

export function Settings() {
  const [folders, setFolders] = useState<Watches>()
  const [settings, setSettings] = useState<Preferences>()
  const [mode, setMode] = useState<WatchMode>("queueOnly")
  const [delay, setDelay] = useState(2000)
  const [packs, setPacks] = useState<ModelPackStatus[]>([])
  const [progress, setProgress] = useState<Record<string, Progress | undefined>>({})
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
  const paused = folders?.status.paused
  return <section className="tool expanded desk-panel settings-content">
    {error && <ErrorMessage error={error} />}
    {folders?.status.error && <ErrorMessage error={folders.status.error} />}
    {settings && <fieldset disabled={busy} className="settings-block">
      <div className="flow justify-between">
        <h2>Folder layout</h2>
        <Toggle label="Organize by year" checked={settings.organizeByYear}
          onChange={organizeByYear => save({ organizeByYear })} />
      </div>
      <p>Group photos, screenshots, financial documents and tickets by year in new previews and watched folders.</p>
      <p className="text-sm" aria-live="polite">Example: {settings.organizeByYear ? "Photos / 2026 / IMG_4821.jpg" : "Photos / IMG_4821.jpg"}</p>
    </fieldset>}
    <fieldset disabled={busy} className="settings-block">
      <div className="flow"><h2>Watched folders</h2>
        <Rules folder={folders?.folders[0]?.folderPath ?? ""} onChange={refresh} />
        {!!folders?.folders.length && <Button className="ml-auto" onClick={() => void run(() => ipc.pauseWatcher(!paused))}>
          {paused ? "Resume all" : "Pause all"}</Button>}
      </div>
      <p>New files appear in your Inbox while FilesMate is running.</p>
      {folders?.folders.map(f => <div className="record-line" key={f.folderId}>
        <div><code>{f.folderPath}</code>
          <p>{f.mode === "queueOnly" ? "Review only" : "Automatic"}
            {!folders.status.active.includes(f.folderId) ? " · Unavailable" : (f.paused || paused) && " · Paused"}</p></div>
        <Button size="small" onClick={() => void run(() => ipc.pauseWatcher(!f.paused, f.folderId))}>{f.paused ? "Resume" : "Pause"}</Button>
        <Button variant="quiet" size="small" onClick={() => void run(() => ipc.removeWatch(f.folderId))}>Remove</Button>
      </div>)}
      <div className="flow filters">
        <select aria-label="New folder mode" value={mode} onChange={e => setMode(e.target.value as WatchMode)}>
          <option value="queueOnly">Review only</option>
          <option value="autoApplyHighConfidence">Automatically apply confident matches</option>
        </select>
        <Button className="ml-auto" variant="solid" onClick={() => void run(async () => {
          const folder = await ipc.pickFolder()
          if (folder) await ipc.watchFolder(folder, mode, delay)
        })}><FolderPlus size={16} /> Watch folder</Button>
      </div>
      <p>{mode === "queueOnly" ? "You choose which changes to apply."
        : "FilesMate can move high-confidence matches without asking. Undo them in History."}</p>
      {settings && <Toggle label="Keep running in the background when closed" checked={settings.minimizeToTray}
        onChange={minimizeToTray => save({ minimizeToTray })} />}
    </fieldset>
    <fieldset disabled={busy} className="settings-block">
      <div className="flow"><h2>Optional features</h2>
        {runtime && <Button className="ml-auto" onClick={() => void run(() => ipc.setAiPaused("all", !runtime.paused?.all))}>
          {runtime.paused?.all ? "Resume AI" : "Pause AI"}</Button>}
      </div>
      <p>Optional downloads. After a change, make your folders searchable again. Removing a feature keeps previously saved text.</p>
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
          {!!pack.engineUpdateBytes && <p>Restart FilesMate after adding graphics acceleration.</p>}
          <p>{tooSmall ? "Not enough memory" : runtime?.paused?.all || stopped ? "Paused" : pack.status === "Ready" ? "Ready" : pack.status === "Error" ? "Needs repair" : "Not installed"} · {mb(pack.diskBytes)} on disk</p>
          <details><summary>Version and license</summary>{id} · {pack.version} · {pack.license}</details>
          {current && <label>{current.stage === "VerifyingSha256" ? "Checking files…" : current.stage} <progress value={current.downloadedBytes} max={current.totalBytes} /></label>}
        </div>
          {scope && pack.status === "Ready" && <Button disabled={runtime?.paused?.all} onClick={() => void run(() => ipc.setAiPaused(scope, !stopped))}>{stopped ? "Resume" : "Pause"}</Button>}
          {!!pack.engineUpdateBytes && !current && <Button disabled={tooSmall} onClick={() => void run(() => ipc.downloadModelPack(id))}>Add graphics acceleration · {mb(pack.engineUpdateBytes)}</Button>}
          {current ? <Button onClick={() => void run(() => ipc.cancelModelDownload(id))}>Cancel download</Button>
            : pack.status === "Ready" ? <Button onClick={() => void run(() => ipc.deleteModelPack(id))}>Remove</Button>
            : <Button disabled={tooSmall} onClick={() => void run(async () => {
              setProgress(prev => ({ ...prev, [id]: { packId: id, downloadedBytes: 0, totalBytes: pack.totalBytes, stage: "Starting" } }))
              try { await ipc.downloadModelPack(id) }
              catch (err) { setProgress(prev => ({ ...prev, [id]: undefined })); throw err }
            })}>{pack.status === "Error" ? "Repair" : "Set up"} · {mb(pack.totalBytes)}</Button>}
        </div>
      })}
    </fieldset>
    <details className="settings-block"><summary>File manager shortcuts</summary>
    <fieldset disabled={busy} className="settings-block">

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

    </details>
  </section>
}

import { lazy, Suspense, useEffect, useLayoutEffect, useRef, useState } from "react"
import { listen } from "@tauri-apps/api/event"
import { Tabs } from "@base-ui/react/tabs"
import { Toggle as ThemeButton } from "@base-ui/react/toggle"
import { ToggleGroup } from "@base-ui/react/toggle-group"
import { Tooltip } from "@base-ui/react/tooltip"
import {
  BookOpen, ChartNoAxesCombined, Brush, FilePenLine, FolderOpen, FolderSearch,
  LockKeyhole, Moon, ShieldCheck, Sparkles, Sun, Inbox, Settings2, X,
} from "lucide-react"
import { Button, Hint, Toggle } from "./components/ui/controls"
import { Settings } from "./features/settings/Settings"
import { Search } from "./features/search/Search"
import { Queue } from "./features/queue/Review"
import { useDesktopEvent } from "./lib/events"
import { watcherStatus, takeShellRequests, type ShellRequest } from "./lib/ipc"
import type { WatchStatus, UndoReport } from "./lib/types"
import { useAppearance } from "./lib/motion"
import { useEngine, type Engine } from "./features/health/useEngine"
import { Health } from "./features/health/Health"
import { SafetyInspector } from "./features/safety/SafetyInspector"
import { Ledger } from "./features/history/Ledger"
import { SmartRename } from "./features/rename/SmartRename"
import { ImagesBadge } from "./components/ui/images-badge"

const Assistant = lazy(() => import("./features/qa/Assistant").then(module => ({ default: module.Assistant })))
const Insights = lazy(() => import("./features/insights/Insights"))
const Cleanup = lazy(() => import("./features/cleanup/Cleanup"))

const views = [
  { id: "overview", label: "Overview", Icon: FolderOpen },
  { id: "safety", label: "Safety Inspector", Icon: ShieldCheck },
  { id: "ledger", label: "Undo Ledger", Icon: BookOpen },
  { id: "rename", label: "Smart Rename", Icon: FilePenLine },
  { id: "queue", label: "Queue", Icon: Inbox },
  { id: "search", label: "File Search", Icon: FolderSearch },
  { id: "settings", label: "Settings", Icon: Settings2 },
  { id: "assistant", label: "Ask FilesMate", Icon: Sparkles },
  { id: "insights", label: "Insights", Icon: ChartNoAxesCombined },
  { id: "cleanup", label: "Clean Up", Icon: Brush },
] as const

function EngineStatus({ engine }: { engine: Engine }) {
  const { preview, info, error } = engine
  const label = preview ? "Browser preview"
    : error ? "Engine unavailable"
    : !info ? "Connecting"
    : !info.journalReady ? "Check journal" : "Engine connected"
  const tone = preview || error || (info && !info.journalReady) ? "caution" : info ? "positive" : ""
  return (
    <Hint side="bottom" text={preview
      ? "Simulated engine and path checks. No access to files or SQLite."
      : error || "FilesMate checks the local engine every 30 seconds."}>
      <span tabIndex={0} className={`engine-status ${tone}`} role="status">
        <span className="status-dot" />{label}
      </span>
    </Hint>
  )
}

function Preferences() {
  const { dark, setDark, reduced, setReduced } = useAppearance()
  return (
    <div className="preferences flex items-center">
      <Toggle label="Reduce motion" checked={reduced} onChange={setReduced} />
      <ToggleGroup className="theme-switch" aria-label="Theme" value={[dark ? "Dark" : "Light"]}
        onValueChange={([name]) => { if (name) setDark(name === "Dark") }}>
        {[{ name: "Light", Icon: Sun }, { name: "Dark", Icon: Moon }].map(({ name, Icon }) => (
          <Hint key={name} text={name + " theme"} side="bottom">
            <ThemeButton value={name} aria-label={name + " theme"}>
              <Icon size={17} />
            </ThemeButton>
          </Hint>
        ))}
      </ToggleGroup>
    </div>
  )
}

export default function App() {
  const [view, setView] = useState<typeof views[number]["id"]>("overview")
  const tabs = useRef<HTMLDivElement>(null)
  const panel = useRef<HTMLDivElement>(null)
  useLayoutEffect(() => {
    if (panel.current) panel.current.scrollTop = 0
    tabs.current?.querySelector<HTMLElement>('[aria-selected="true"]')?.scrollIntoView?.({ block: "nearest", inline: "nearest" })
  }, [view])
  const engine = useEngine()
  useEffect(() => {
    document.documentElement.dataset.platform = engine.preview ? "preview" : engine.info?.platform ?? ""
  }, [engine.info?.platform, engine.preview])
  const overview = view === "overview"
  const index = views.findIndex(item => item.id === view)
  const [status, setStatus] = useState<WatchStatus>()
  const [report, setReport] = useState<UndoReport>()
  const [practice, setPractice] = useState(false)
  const [shell, setShell] = useState<ShellRequest>()
  const [selection, setSelection] = useState<string[]>()
  useEffect(() => {
    if (engine.preview) return
    let live = true
    let timer: ReturnType<typeof setTimeout>
    // Subscribe first, then drain cold launches. Explorer classic invokes
    // once per file; combine the burst before opening a single preview.
    const drain = () => {
      clearTimeout(timer)
      timer = setTimeout(() => void takeShellRequests().then(requests => {
        if (!live) return
        const last = requests.at(-1)
        if (!last) return
        const paths = [...new Set(requests.filter(r => r.action === last.action).flatMap(r => r.paths))]
        if (last.action === "ask") { setSelection(paths); setView("assistant") }
        else { setShell({ action: last.action, paths }); setView("rename") }
      }).catch(() => undefined), 180)
    }
    const subscription = listen("shell:pending", drain, { target: "main" }).then(stop => {
      if (live) drain()
      return stop
    }).catch(() => undefined)
    return () => { live = false; clearTimeout(timer); void subscription.then(stop => stop?.()) }
  }, [engine.preview])
  const [visited, setVisited] = useState(new Set<string>())
  const [welcome, setWelcome] = useState(() => {
    try { return !localStorage.getItem("filesmate.started") } catch { return true }
  })
  useDesktopEvent<WatchStatus>("watcher:status", setStatus)
  useDesktopEvent<UndoReport>("desktop:undo", result => { setReport(result); setView("ledger") })
  useDesktopEvent<"queue" | "ledger">("desktop:navigate", setView)
  useEffect(() => {
    if (!engine.preview) void watcherStatus().then(result => setStatus(result.status)).catch(() => undefined)
  }, [engine.preview])
  useEffect(() => {
    if (view !== "ledger") setReport(undefined)
    if (view !== "rename") setPractice(false)
    if (view === "settings" || view === "search" || view === "assistant") setVisited(previous => new Set(previous).add(view))
  }, [view])

  function focusTab(position: number) {
    const items = tabs.current?.querySelectorAll<HTMLButtonElement>('[role="tab"]')
    items?.[(position + items.length) % items.length]?.focus()
  }

  return (
    <Tooltip.Provider delay={400}>
      <Tabs.Root value={view} onValueChange={setView} className="shell">
        <header className="topbar">
          <button type="button" className="brand" aria-label="FilesMate overview" onClick={() => focusTab(0)}>
            <ImagesBadge />FilesMate
          </button>
          <EngineStatus engine={engine} />
          <Preferences />
        </header>
        <main>
          <div className="index-row">
            <Tabs.List ref={tabs} className="index-tabs" aria-label="Workspace" activateOnFocus
              onKeyDown={event => {
                // Preserve vertical shortcuts alongside the horizontal tab keys.
                if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return
                event.preventDefault()
                focusTab(index + (event.key === "ArrowDown" ? 1 : -1))
              }}>
              {views.map(({ id, label, Icon }) => (
                <Tabs.Tab key={id} className="index-tab" value={id} aria-label={label}
                  aria-description={id === "queue" && status?.queueCount ? `${status.queueCount} to review` : undefined}
                  title={id === "queue" && status?.queueCount ? `Queue · ${status.queueCount} to review` : label}>
                  <Icon size={17} /><span className="tab-name">{label}</span>
                  {id === "queue" && <span className="count" aria-hidden="true">
                    {status?.queueCount ? status.queueCount > 99 ? "99+" : status.queueCount : null}
                  </span>}
                </Tabs.Tab>
              ))}
            </Tabs.List>
          </div>
          <Tabs.Panel ref={panel} className="folio" value={view} tabIndex={-1}>
            {overview && <Health engine={engine} onRename={() => focusTab(3)} />}
            {overview && !engine.preview && welcome && <section className="welcome flow">
              <div className="grow"><strong>Start with a sample folder</strong>
                <p>Files stay on this device. Watching and model downloads are optional.</p></div>
              <Button size="small" onClick={() => { setPractice(true); focusTab(3) }}>Try practice files</Button>
              <Button size="small" onClick={() => focusTab(6)}>Set up folders &amp; models</Button>
              <Button variant="quiet" size="icon" aria-label="Dismiss introduction" onClick={() => {
                setWelcome(false)
                try { localStorage.setItem("filesmate.started", "true") } catch { /* Session only. */ }
              }}><X size={15} /></Button>
            </section>}
            <div className={overview ? "tools" : "full-sheet"}>
              {(overview || view === "safety") &&
                <SafetyInspector expanded={!overview} onOpen={() => focusTab(1)} />}
              {(overview || view === "ledger") &&
                <Ledger key={view} expanded={!overview} onOpen={() => focusTab(2)} trayReport={report} />}
              <SmartRename active={view === "rename"} preview={engine.preview} practice={practice} shell={shell} />
              {engine.preview && index > 3 && <section className="tool expanded">
                <h1>{views[index]?.label}</h1><p className="description">Open FilesMate on desktop to use local files and settings.</p>
              </section>}
              {!engine.preview && view === "queue" && <Queue onSettings={() => focusTab(6)} />}
              {!engine.preview && (view === "search" || visited.has("search")) && <div hidden={view !== "search"}><Search /></div>}
              {!engine.preview && (view === "settings" || visited.has("settings")) && <div hidden={view !== "settings"}><Settings /></div>}
              {!engine.preview && (view === "assistant" || visited.has("assistant")) &&
                <div hidden={view !== "assistant"}>
                  <Suspense fallback={<p role="status">Opening Ask FilesMate…</p>}>
                    <Assistant selection={selection} onSettings={() => focusTab(6)} onLedger={() => focusTab(2)} />
                  </Suspense>
                </div>}
              {!engine.preview && <Suspense fallback={<p role="status">Opening workspace…</p>}>
                {view === "insights" && <Insights onSearch={() => focusTab(5)} />}
                {view === "cleanup" && <Cleanup onLedger={() => focusTab(2)} />}
              </Suspense>}
            </div>
          </Tabs.Panel>
        </main>
        <footer className="colophon">
          <span><LockKeyhole size={14} /> Local only <i /> Files stay on this device</span>
          {status && <button type="button" onClick={() => focusTab(6)} className={status.error ? "caution" : ""}>
            {status.error ? "Check watcher" : status.paused ? "Watcher paused" : `${status.active.length} folders watched`}
          </button>}
          <span className="folio-number">Folio {String(index + 1).padStart(2, "0")} / {views.length} <i /></span>
        </footer>
      </Tabs.Root>
    </Tooltip.Provider>
  )
}

import { lazy, Suspense, useEffect, useLayoutEffect, useRef, useState } from "react"
import { listen } from "@tauri-apps/api/event"
import { Tooltip } from "@base-ui/react/tooltip"
import {
  Brush,
  ChevronDown,
  FolderOpen,
  History,
  Inbox,
  LockKeyhole,
  Moon,
  ReceiptText,
  Scissors,
  Search as SearchIcon,
  Settings2,
  Sun,
  Wrench,
} from "lucide-react"
import { Button, ErrorMessage, Toggle } from "./components/ui/controls"
import { Settings } from "./features/settings/Settings"
import { Search } from "./features/search/Search"
import { Queue } from "./features/queue/Review"
import { useDesktopEvent } from "./lib/events"
import { watcherStatus, takeShellRequests, type ShellRequest } from "./lib/ipc"
import type { WatchStatus, UndoReport } from "./lib/types"
import { useAppearance } from "./lib/motion"
import { useEngine } from "./features/health/useEngine"
import { Ledger } from "./features/history/Ledger"
import { SmartRename } from "./features/rename/SmartRename"
import markSvg from "./mark.svg?raw"

import { PdfSplit } from "./features/pdf-split/PdfSplit"
const Insights = lazy(() => import("./features/insights/Insights"))
const Cleanup = lazy(() => import("./features/cleanup/Cleanup"))

const mainViews = [
  { id: "rename", label: "Files", Icon: FolderOpen },
  { id: "queue", label: "Inbox", Icon: Inbox },
  { id: "search", label: "Search", Icon: SearchIcon },
  { id: "ledger", label: "History", Icon: History },
] as const
const tools = [
  { id: "cleanup", label: "Clean up", Icon: Brush },
  { id: "pdf", label: "Split PDF", Icon: Scissors },
  { id: "insights", label: "Receipts", Icon: ReceiptText },
] as const
const preferences = { id: "settings", label: "Settings", Icon: Settings2 } as const
const views = [...mainViews, ...tools, preferences] as const
type View = (typeof views)[number]["id"]

export default function App() {
  const [view, setView] = useState<View>("rename")
  const [more, setMore] = useState(false)
  const { dark, setDark, reduced, setReduced } = useAppearance()
  const panel = useRef<HTMLElement>(null)
  useLayoutEffect(() => {
    if (panel.current) panel.current.scrollTop = 0
  }, [view])
  const engine = useEngine()
  useEffect(() => {
    document.documentElement.dataset.platform = engine.preview ? "preview" : (engine.info?.platform ?? "")
  }, [engine.info?.platform, engine.preview])
  const [status, setStatus] = useState<WatchStatus>()
  const [report, setReport] = useState<UndoReport>()
  const [shell, setShell] = useState<ShellRequest>()
  useEffect(() => {
    if (engine.preview) return
    let live = true
    let timer: ReturnType<typeof setTimeout>
    // Subscribe first, then drain cold launches. Explorer classic invokes
    // once per file; combine the burst before opening a single preview.
    const drain = () => {
      clearTimeout(timer)
      timer = setTimeout(
        () =>
          void takeShellRequests()
            .then((requests) => {
              if (!live) return
              const last = requests.at(-1)
              if (!last) return
              const paths = [
                ...new Set(requests.filter((r) => r.action === last.action).flatMap((r) => r.paths)),
              ]
              setShell({ action: last.action, paths })
              setView("rename")
            })
            .catch(() => undefined),
        180,
      )
    }
    const subscription = listen("shell:pending", drain, { target: "main" })
      .then((stop) => {
        if (live) drain()
        return stop
      })
      .catch(() => undefined)
    return () => {
      live = false
      clearTimeout(timer)
      void subscription.then((stop) => stop?.())
    }
  }, [engine.preview])
  const [visited, setVisited] = useState(new Set<string>())
  useDesktopEvent<WatchStatus>("watcher:status", setStatus)
  useDesktopEvent<UndoReport>("desktop:undo", (result) => {
    setReport(result)
    setView("ledger")
  })
  useDesktopEvent<"queue" | "ledger">("desktop:navigate", setView)
  useEffect(() => {
    if (!engine.preview)
      void watcherStatus()
        .then((result) => setStatus(result.status))
        .catch(() => undefined)
  }, [engine.preview])
  useEffect(() => {
    if (view !== "ledger") setReport(undefined)
    if (view === "settings" || view === "search") setVisited((previous) => new Set(previous).add(view))
  }, [view])

  const settings = () => setView("settings")
  const history = () => setView("ledger")
  function link({ id, label, Icon }: (typeof views)[number]) {
    const count = id === "queue" ? status?.queueCount : 0
    return (
      <button
        key={id}
        className="rail-link"
        aria-current={view === id ? "page" : undefined}
        onClick={() => setView(id)}
      >
        <Icon size={18} />
        {label}
        {!!count && <span className="count">{count > 99 ? "99+" : count}</span>}
      </button>
    )
  }

  return (
    <Tooltip.Provider delay={400}>
      <div className="shell">
        <aside className="rail">
          <button className="brand" onClick={() => setView("rename")}>
            <span className="brand-folder" aria-hidden="true" dangerouslySetInnerHTML={{ __html: markSvg }} />
            FilesMate
          </button>
          <nav
            aria-label="Workspace"
            onKeyDown={(event) => {
              if (!["ArrowUp", "ArrowDown"].includes(event.key)) return
              const buttons = Array.from(event.currentTarget.querySelectorAll("button")).filter(
                (button) => !button.closest("[hidden]"),
              )
              const index = buttons.indexOf(event.target as HTMLButtonElement)
              event.preventDefault()
              buttons[
                (index + (event.key === "ArrowDown" ? 1 : -1) + buttons.length) % buttons.length
              ]?.focus()
            }}
          >
            {mainViews.map(link)}
            <button
              className="rail-link more"
              aria-expanded={more}
              aria-controls="extras"
              onClick={() => setMore(!more)}
            >
              <Wrench size={17} />
              More tools
              <ChevronDown size={15} />
            </button>
            <div id="extras" hidden={!more}>
              {tools.map(link)}
            </div>
          </nav>
          <div className="rail-bottom">
            {(status?.error || status?.paused) && (
              <button className="rail-link caution" onClick={settings}>
                {status.error ? "Check folders" : "Watching paused"}
              </button>
            )}
            <div className="rail-preferences">
              {link(preferences)}
              <Button
                variant="quiet"
                size="icon"
                aria-label={dark ? "Light theme" : "Dark theme"}
                onClick={() => setDark(!dark)}
              >
                {dark ? <Sun size={17} /> : <Moon size={17} />}
              </Button>
            </div>
            <span className="local-note">
              <LockKeyhole size={13} /> Files stay on this device
            </span>
          </div>
        </aside>
        <main ref={panel} className="full-sheet">
          {engine.error && (
            <ErrorMessage error={engine.error}>
              <Button onClick={engine.refresh}>Try again</Button>
            </ErrorMessage>
          )}
          {engine.info && !engine.info.journalReady && (
            <ErrorMessage error="History is unavailable. Wait until you can undo changes before organizing.">
              <Button onClick={engine.refresh}>Try again</Button>
            </ErrorMessage>
          )}
          <SmartRename
            active={view === "rename"}
            preview={engine.preview}
            shell={shell}
            onHistory={history}
            unavailable={!!engine.error || !engine.info?.journalReady}
          />
          {view === "ledger" && <Ledger trayReport={report} />}
          {view === "settings" || visited.has("settings") ? (
            <div hidden={view !== "settings"}>
              <section className="tool expanded desk-panel preferences">
                <div className="tool-heading">
                  <h1>Settings</h1>
                </div>
                <div className="flow">
                  <Toggle label="Reduce motion" checked={reduced} onChange={setReduced} />
                </div>
              </section>
              {!engine.preview && <Settings />}
            </div>
          ) : null}
          {engine.preview && !["rename", "ledger", "settings"].includes(view) && (
            <section className="tool expanded">
              <h1>{views.find((v) => v.id === view)?.label}</h1>
              <p>Open the desktop app to work with local files.</p>
            </section>
          )}
          {!engine.preview && view === "queue" && <Queue onSettings={settings} onHistory={history} />}
          {!engine.preview && (view === "search" || visited.has("search")) && (
            <div hidden={view !== "search"}>
              <Search />
            </div>
          )}
          {!engine.preview && view === "pdf" && (
            <section className="tool expanded">
              <PdfSplit onLedger={history} />
            </section>
          )}
          {!engine.preview && (
            <Suspense fallback={<p role="status">Opening…</p>}>
              {view === "insights" && <Insights onSearch={() => setView("search")} />}
              {view === "cleanup" && <Cleanup onLedger={history} />}
            </Suspense>
          )}
        </main>
      </div>
    </Tooltip.Provider>
  )
}

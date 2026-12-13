import { useRef, useState } from "react"
import { Popover } from "@base-ui/react/popover"
import { Tabs } from "@base-ui/react/tabs"
import { Toggle as ThemeButton } from "@base-ui/react/toggle"
import { ToggleGroup } from "@base-ui/react/toggle-group"
import { Tooltip } from "@base-ui/react/tooltip"
import {
  BookOpen, ChartNoAxesCombined, ChevronDown, FilePenLine, FolderOpen, FolderSearch,
  LockKeyhole, Map, Moon, ShieldCheck, Sparkles, Sun, Workflow, X,
} from "lucide-react"
import { Hint, Toggle } from "./components/ui/controls"
import { useAppearance } from "./lib/motion"
import { useEngine, type Engine } from "./features/health/useEngine"
import { Health } from "./features/health/Health"
import { SafetyInspector } from "./features/safety/SafetyInspector"
import { Ledger } from "./features/history/Ledger"
import mark from "./mark.svg?no-inline"

const views = [
  { id: "overview", label: "Overview", Icon: FolderOpen },
  { id: "safety", label: "Safety Inspector", Icon: ShieldCheck },
  { id: "ledger", label: "Undo Ledger", Icon: BookOpen },
] as const

const upcoming = [
  { label: "Smart Rename", phase: 2, Icon: FilePenLine },
  { label: "File Search", phase: 3, Icon: FolderSearch },
  { label: "Automations", phase: 4, Icon: Workflow },
  { label: "Ask FilesMate", phase: 5, Icon: Sparkles },
  { label: "Insights", phase: 6, Icon: ChartNoAxesCombined },
]

function Roadmap() {
  return (
    <Popover.Root>
      <Popover.Trigger className="roadmap-trigger">
        <Map size={15} /> Roadmap <ChevronDown size={13} />
      </Popover.Trigger>
      <Popover.Portal>
        <Popover.Positioner className="floating" sideOffset={8} align="end" collisionPadding={12}>
          <Popover.Popup className="roadmap">
            <div className="flex items-center justify-between">
              <Popover.Title className="eyebrow">Coming soon</Popover.Title>
              <Popover.Close aria-label="Close roadmap"><X size={16} /></Popover.Close>
            </div>
            <ul>
              {upcoming.map(({ label, phase, Icon }) => (
                <li key={phase}>
                  <Icon size={16} /> {label}
                  <span>Phase {phase}</span>
                </li>
              ))}
            </ul>
          </Popover.Popup>
        </Popover.Positioner>
      </Popover.Portal>
    </Popover.Root>
  )
}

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
  const engine = useEngine()
  const overview = view === "overview"
  const index = views.findIndex(item => item.id === view)

  function focusTab(position: number) {
    const items = tabs.current?.querySelectorAll<HTMLButtonElement>('[role="tab"]')
    items?.[(position + items.length) % items.length]?.focus()
  }

  return (
    <Tooltip.Provider delay={400}>
      <Tabs.Root value={view} onValueChange={setView} className="shell">
        <header className="topbar">
          <div className="brand"><img src={mark} width="40" height="40" alt="" />FilesMate</div>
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
                <Tabs.Tab key={id} className="index-tab" value={id} aria-label={label}>
                  <Icon size={17} />{label}
                </Tabs.Tab>
              ))}
            </Tabs.List>
            <Roadmap />
          </div>
          <Tabs.Panel className="folio" value={view} tabIndex={-1}>
            {overview && <Health engine={engine} />}
            <div className={overview ? "tools" : "full-sheet"}>
              {view !== "ledger" &&
                <SafetyInspector expanded={!overview} onOpen={() => focusTab(1)} />}
              {view !== "safety" &&
                <Ledger key={view} expanded={!overview} onOpen={() => focusTab(2)} />}
            </div>
          </Tabs.Panel>
        </main>
        <footer className="colophon">
          <span><LockKeyhole size={14} /> Local only <i /> Files stay on this device</span>
          <span className="folio-number">Folio 0{index + 1} / 03 <i /></span>
        </footer>
      </Tabs.Root>
    </Tooltip.Provider>
  )
}

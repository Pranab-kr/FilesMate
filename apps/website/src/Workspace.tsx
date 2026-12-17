import { useRef, useState } from "react"
import {
  ArrowLeft,
  Check,
  Download,
  FileText,
  FolderArchive,
  Image,
  LoaderCircle,
  Minus,
  Moon,
  Music,
  Sparkles,
  Square,
  Sun,
  Undo2,
  X,
} from "lucide-react"
import { Folder, Paper } from "./Artwork"
import mark from "./assets/mark.svg"
import { filesIn, folders, samples, type Category, type Sample } from "./samples"

const icons = {
  Downloads: Download,
  Documents: FileText,
  Audio: Music,
  Pictures: Image,
  Archives: FolderArchive,
}

// The two grids share a footprint, so each file can travel to its folder at any width.
function moveFiles(stage: HTMLElement, undo: boolean) {
  if (!stage.animate || window.matchMedia("(prefers-reduced-motion: reduce)").matches) return
  const targets = Array.from(stage.querySelectorAll(".folder"), (node) => node.getBoundingClientRect())
  const files = stage.querySelectorAll<HTMLElement>(".file-grid button")
  let last: Animation | undefined
  files.forEach((element, index) => {
    element.getAnimations().forEach((animation) => animation.cancel())
    const file = samples[index]!
    const from = element.getBoundingClientRect()
    const to = targets[folders.indexOf(file.folder)]!
    const x = to.left - from.left + (to.width - from.width) / 2
    const y = to.top - from.top + (to.height - from.height) / 2
    last = element.animate(
      [
        { transform: "none", opacity: 1 },
        { transform: `translate(${x * 0.45}px, ${y * 0.45 - 36}px) scale(.8)`, opacity: 0.95, offset: 0.45 },
        { transform: `translate(${x}px, ${y}px) scale(.1)`, opacity: 0 },
      ],
      {
        duration: 490,
        easing: "ease-in-out",
        delay: index * 30,
        direction: undo ? "reverse" : "normal",
        fill: "backwards",
      },
    )
  })
  return last
}

export function Thumbnail({ file }: { file: Sample }) {
  return file.image ? <img className="photo" src={file.image} alt="" /> : <Paper type={file.type} />
}

export function Workspace() {
  const [dark, setDark] = useState(false)
  const [sorted, setSorted] = useState(false)
  const [busy, setBusy] = useState(false)
  const [directory, setDirectory] = useState<"Downloads" | Category>("Downloads")
  const [selected, setSelected] = useState<Sample | null>(null)
  const root = directory === "Downloads"
  const contents = root ? samples : sorted ? filesIn(directory) : []
  const empty = !root && !sorted
  const showFolders = sorted && root
  const stage = useRef<HTMLDivElement>(null)

  function navigate(folder: typeof directory) {
    setDirectory(folder)
    setSelected(null)
  }

  function toggleSort() {
    const last = root && stage.current && moveFiles(stage.current, sorted)
    if (last) {
      setBusy(true)
      last.onfinish = last.oncancel = () => setBusy(false)
    }
    setSorted(!sorted)
    navigate("Downloads")
  }

  return (
    <section id="demo" aria-label="Interactive file organizer demo" className={dark ? "dark-desk" : ""}>
      <div className="window">
        <div className="titlebar">
          <span className="flex items-center gap-2">
            <img src={mark} width="25" height="25" alt="" />
            FilesMate
          </span>
          <span className="demo-label">Interactive demo</span>
          <div className="window-actions">
            <button aria-label="Dark preview" aria-pressed={dark} onClick={() => setDark(!dark)}>
              {dark ? <Sun size={17} /> : <Moon size={17} />}
            </button>
            <Minus size={15} />
            <Square size={11} />
            <X size={15} />
          </div>
        </div>
        <div className="workspace">
          <aside inert={busy}>
            <h3>Folders</h3>
            {(["Downloads", ...folders] as const).map((folder) => {
              const Icon = icons[folder]
              return (
                <button key={folder} aria-pressed={folder === directory} onClick={() => navigate(folder)}>
                  <Icon size={17} />
                  {folder}
                  {folder !== "Downloads" && <span aria-hidden="true" className="folder-count">{sorted ? filesIn(folder).length : 0}</span>}
                </button>
              )
            })}
          </aside>
          <div className="explorer">
            <div className="toolbar">
              <div className="flex items-center gap-2">
                {!root && (
                  <button aria-label="Back to Downloads" onClick={() => navigate("Downloads")}>
                    <ArrowLeft size={18} />
                  </button>
                )}
                <h2>{directory}</h2>
                <span>{showFolders ? folders.length + " folders" : contents.length + " files"}</span>
              </div>
              {!empty && <button
                className="button primary small"
                aria-disabled={busy}
                onClick={() => {
                  if (!busy) toggleSort()
                }}
              >
                {busy ? (
                  <>
                    <LoaderCircle size={16} />
                    {sorted ? "Organizing…" : "Restoring…"}
                  </>
                ) : sorted ? (
                  <>
                    <Undo2 size={16} />
                    Undo
                  </>
                ) : (
                  <>
                    <Sparkles size={16} />
                    Organize files
                  </>
                )}
              </button>}
            </div>
            <div className="stage" ref={stage} inert={busy} aria-busy={busy}>
              {empty && <div className="empty-folder">
                <Folder empty />
                <h3>{directory} is empty</h3>
                <p>Organize Downloads to move matching files here.</p>
                <button className="button secondary small" onClick={() => navigate("Downloads")}>
                  <ArrowLeft size={15} /> Return to Downloads
                </button>
              </div>}
              <div className="folders" inert={!showFolders} aria-hidden={!showFolders}>
                {folders.map((folder) => (
                  <button key={folder} onClick={() => navigate(folder)}>
                    <Folder />
                    <strong>{folder}</strong> <span>{sorted ? filesIn(folder).length : 0} files</span>
                  </button>
                ))}
              </div>
              <div className="file-grid" key={directory} inert={showFolders || empty} aria-hidden={showFolders || empty}>
                {contents.map((file) => (
                  <button
                    key={file.name}
                    aria-pressed={selected === file}
                    onClick={() => setSelected(selected === file ? null : file)}
                  >
                    <Thumbnail file={file} />
                    <span>{file.name}</span>
                  </button>
                ))}
              </div>
            </div>
          </div>
        </div>
        <div className="status" role="status">
          {busy ? (
            sorted ? (
              "Sorting sample files by type…"
            ) : (
              "Returning sample files to Downloads…"
            )
          ) : selected ? (
            <>
              <b>{selected.name}</b> {selected.description}
            </>
          ) : sorted ? (
            <>
              <Check size={16} />
              {samples.length} sample files organized into {folders.length} folders.
            </>
          ) : (
            "Sample files only. Your files stay untouched."
          )}
        </div>
      </div>
    </section>
  )
}

import { useEffect, useLayoutEffect, useRef, useState } from "react"
import { ArrowUpRight, ChevronDown, CirclePlay, Download, LockKeyhole, Plus } from "lucide-react"
import { DeskArt, Folder } from "./Artwork"
import { Workspace } from "./Workspace"
import { Features } from "./Features"
import { Brand, Header } from "./Header"

const repo = "https://github.com/Pranab-kr/FilesMate"
const version = "0.2.0"
const release = `${repo}/releases/download/v${version}/FilesMate_${version}_`
const windows = release + "x64-setup.exe"
const linux = release + "amd64.AppImage"

function WindowsIcon() {
  return (
    <svg width="17" height="17" viewBox="0 0 18 18" fill="currentColor" aria-hidden="true">
      <path d="M0 0h8.35v8.35H0zm9.65 0H18v8.35H9.65zM0 9.65h8.35V18H0zm9.65 0H18V18H9.65z" />
    </svg>
  )
}

function Downloads() {
  const [open, setOpen] = useState(false)
  const ref = useRef<HTMLDivElement>(null)
  useEffect(() => {
    function close(event: Event) {
      if (!ref.current?.contains(event.target as Node)) setOpen(false)
    }
    document.addEventListener("pointerdown", close)
    document.addEventListener("focusin", close)
    return () => {
      document.removeEventListener("pointerdown", close)
      document.removeEventListener("focusin", close)
    }
  }, [])
  return (
    <div
      className="download-options"
      ref={ref}
      onKeyDown={(event) => {
        if (event.key === "Escape") {
          setOpen(false)
          ref.current?.querySelector("button")?.focus()
        }
      }}
    >
      <div className="button primary split">
        <a href={windows}>
          <WindowsIcon />
          Download for Windows
        </a>
        <button aria-label="More download options" aria-expanded={open} onClick={() => setOpen(!open)}>
          <ChevronDown size={17} />
        </button>
      </div>
      {open && (
        <div className="choices" onClick={() => setOpen(false)}>
          <a href={linux}>
            Linux AppImage <Download size={16} />
          </a>
          <a href={repo + "/releases"}>
            All releases <ArrowUpRight size={16} />
          </a>
        </div>
      )}
    </div>
  )
}

const faq = [
  [
    "Does FilesMate upload my files?",
    "No. FilesMate reads your files on your computer. Search data, text from scans, and your change history stay there too. You only need a connection to download the app or optional features.",
  ],
  [
    "Do I need to install AI models?",
    "No. Rules, rename templates, keyword search, and PDF splitting work without model downloads. Add individual packs in Settings for features like reading scans and searching by meaning.",
  ],
  [
    "Can I undo a batch of changes?",
    "Yes. Open your file history to undo a move or rename. FilesMate checks whether a file has changed or another file is in the way. Restore trashed files through the system Trash or Recycle Bin.",
  ],
  [
    "Can I try it without using my own files?",
    "Yes. Try the workspace above with 12 sample files. Open a folder, organize Downloads, then undo the move. The demo never asks for access to your computer.",
  ],
  [
    "Can FilesMate keep up with new downloads?",
    "Add Downloads as a watched folder in Settings. While FilesMate is running, new files go into a review list. You can also let specific rules run automatically.",
  ],
  [
    "What can I do with PDFs and receipts?",
    "Preview page ranges to split a PDF into separate documents without changing the original. For receipts, search by vendor, review spending by month, or export a spreadsheet with the totals.",
  ],
  [
    "Which systems are supported?",
    "Windows x64 and Linux x86-64. The Linux AppImage is in testing on Arch. Picture naming and audio transcription on Linux need additional setup. The installation guide covers the details.",
  ],
]

export function App() {
  useLayoutEffect(() => {
    // Vite can finish loading the document before React creates the anchor target.
    if (!location.hash || location.hash === "#top") return
    const [navigation] = performance.getEntriesByType("navigation") as PerformanceNavigationTiming[]
    if (navigation?.type === "navigate") {
      document.getElementById(location.hash.slice(1))?.scrollIntoView({ behavior: "instant" })
    }
  }, [])

  return (
    <div id="top">
      <a href="#demo" className="skip">
        Skip to demo
      </a>
      <Header repo={repo} />
      <main>
        <section className="hero">
          <DeskArt />
          <div className="hero-copy">
            <div className="eyebrow">Local-first file organizer</div>
            <h1>
              <span>A little less chaos.</span>
              <em>A lot more order.</em>
            </h1>
            <p>
              Sort downloads, rename scans, and find lost files.
              <br className="desktop-break" /> Everything stays on your computer.
            </p>
            <div className="actions">
              <Downloads />
              <a href="#demo" className="button secondary">
                <CirclePlay size={19} />
                Try live demo
              </a>
            </div>
            <div className="fineprint">
              Free to use <span>·</span> Windows &amp; Linux <span>·</span> No account needed
            </div>
          </div>
        </section>
        <Workspace />
        <Features />
        <section className="privacy">
          <LockKeyhole aria-hidden="true" />
          <h2>
            Your files <em>stay yours.</em>
          </h2>
          <p>
            FilesMate reads files, builds a search index, and runs optional AI models on your computer. Even
            offline.
          </p>
        </section>
        <section className="faq" id="faq">
          <div>
            <div className="eyebrow">FAQ</div>
            <h2>
              Before you <br />
              <em>download.</em>
            </h2>
          </div>
          <div>
            {faq.map(([question, answer]) => (
              <details key={question}>
                <summary>
                  {question}
                  <Plus size={19} />
                </summary>
                <p>{answer}</p>
              </details>
            ))}
          </div>
        </section>
        <section id="download">
          <Folder label="Files" />
          <h2>
            Give your files <em>a home.</em>
          </h2>
          <div className="actions">
            <a className="button primary" href={windows}>
              <WindowsIcon />
              Download for Windows
            </a>
            <a className="button secondary" href={linux}>
              <Download size={18} />
              Linux AppImage
            </a>
          </div>
          <div className="fineprint">
            v{version} <span>·</span> x64 <span>·</span> <a href={repo + "#install"}>Installation guide</a>
          </div>
        </section>
      </main>
      <footer>
        <Brand />
        <div className="flex gap-6">
          <a href={repo}>GitHub</a>
          <a href={repo + "/releases"}>Releases</a>
          <a href={repo + "/issues"}>Support</a>
        </div>
      </footer>
    </div>
  )
}

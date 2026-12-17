import { useEffect, useId, useLayoutEffect, useRef, useState } from "react"
import { ArrowUpRight, Download, Menu, X } from "lucide-react"
import markSvg from "./assets/mark.svg?raw"

export function Brand() {
  // Inline the bundled artwork so the folder can open. Each instance owns its gradients.
  const id = useId()
  return (
    <a className="brand flex items-center gap-2" href="#top">
      <span
        className="brand-mark"
        aria-hidden="true"
        dangerouslySetInnerHTML={{ __html: markSvg.replaceAll("fm-", `${id}-`) }}
      />
      FilesMate
    </a>
  )
}

// Move the actual header icon from the loading position to its resting place.
function playIntro(header: HTMLElement) {
  const mark = header.querySelector<HTMLElement>(".brand-mark")
  if (
    !mark?.animate ||
    window.scrollY > 4 ||
    (location.hash && location.hash !== "#top") ||
    window.matchMedia?.("(prefers-reduced-motion: reduce)").matches
  )
    return

  const events = new AbortController()
  let flight: Animation | undefined
  let frame: number
  function finish() {
    events.abort()
    cancelAnimationFrame(frame)
    header.classList.remove("intro")
    flight?.cancel()
  }
  function start() {
    if (document.hidden || flight) return
    if (window.scrollY > 4) return finish()
    if (!mark) return finish()
    const box = mark.getBoundingClientRect()
    if (!box.width) return finish()
    const x = (innerWidth - box.width) / 2 - box.left
    const y = (innerHeight - box.height) / 2 - box.top
    const center = `translate(${x}px, ${y}px) scale(${88 / box.width})`
    header.classList.add("intro")
    flight = mark.animate(
      [
        { transform: center, offset: 0 },
        { transform: center, offset: 0.44, easing: "cubic-bezier(.31,.05,.12,1)" },
        { transform: "none", offset: 1 },
      ],
      // Keep the intro class until the last hero element has settled.
      { duration: 1180, endDelay: 480 },
    )
    flight.onfinish = finish
  }
  // A background tab or a WebView can mount before its first visible frame.
  document.addEventListener("visibilitychange", start, { signal: events.signal })
  if (!document.hidden) start()
  else frame = requestAnimationFrame(start)
  for (const type of ["pointerdown", "wheel", "touchstart"]) {
    window.addEventListener(type, finish, { signal: events.signal, passive: true })
  }
  window.addEventListener("keydown", (event) => {
    if (!event.ctrlKey && !event.metaKey && !event.altKey && !event.repeat) finish()
  }, { signal: events.signal })
  return finish
}

export function Header({ repo }: { repo: string }) {
  const header = useRef<HTMLElement>(null)
  const menu = useRef<HTMLButtonElement>(null)
  const [expanded, setExpanded] = useState(false)
  const [compact, setCompact] = useState(() => window.scrollY > 48)

  const intro = useRef<(() => void) | undefined>(undefined)
  useLayoutEffect(() => {
    intro.current = playIntro(header.current!)
    return () => intro.current?.()
  }, [])

  useEffect(() => {
    const onScroll = () => setCompact(window.scrollY > 48)
    onScroll()
    window.addEventListener("scroll", onScroll, { passive: true })
    return () => window.removeEventListener("scroll", onScroll)
  }, [])

  useEffect(() => {
    if (!expanded) return
    function closeOutside(event: Event) {
      if (!header.current?.contains(event.target as Node)) setExpanded(false)
    }
    document.addEventListener("pointerdown", closeOutside)
    document.addEventListener("focusin", closeOutside)
    return () => {
      document.removeEventListener("pointerdown", closeOutside)
      document.removeEventListener("focusin", closeOutside)
    }
  }, [expanded])

  return (
    <header
      ref={header}
      data-compact={compact}
      onClick={(event) => {
        const link = (event.target as Element).closest("a")
        if (link) setExpanded(false)
        if (link?.classList.contains("brand") && window.scrollY <= 4) {
          intro.current?.()
          intro.current = playIntro(header.current!)
        }
      }}
      onKeyDown={(event) => {
        if (expanded && event.key === "Escape") {
          setExpanded(false)
          menu.current?.focus()
        }
      }}
    >
      <Brand />
      <nav id="links" className={expanded ? "expanded" : ""}>
        <a href="#how">How it works</a>
        <a href="#features">Features</a>
        <a href="#faq">FAQ</a>
        <a href={repo}>
          GitHub <ArrowUpRight size={15} />
        </a>
      </nav>
      <div className="flex items-center gap-3">
        <a href="#download" className="button primary small">
          <Download size={16} />
          Download
        </a>
        <button
          ref={menu}
          aria-expanded={expanded}
          aria-label="Toggle navigation"
          aria-controls="links"
          className="hamburger"
          onClick={() => setExpanded(!expanded)}
        >
          {expanded ? <X /> : <Menu />}
        </button>
      </div>
    </header>
  )
}

import { useMemo, useState } from "react"
import { ChevronLeft, ChevronRight } from "lucide-react"
import type { Proposal } from "../../lib/types"
import { Button } from "../../components/ui/controls"
import { Archive, basename, FileIcon, parent } from "./Archive"

// Animate only confirmed changes that are visible on the current page.
export async function fileAway(review: HTMLElement | null, completed: Proposal[]) {
  if (!review?.animate || document.documentElement.dataset.motion !== "normal") return
  const targets = new Map(
    Array.from(
      review.querySelectorAll<HTMLElement>("[data-folder]"),
      (node) => [node.dataset.folder, node.getBoundingClientRect()] as const,
    ),
  )
  const moved = new Map(completed.map((item) => [item.fileId, parent(item.proposedDestPath)]))
  const bounds = review.closest("main")?.getBoundingClientRect()
  if (!bounds) return
  const flights: Promise<Animation>[] = []
  for (const row of review.querySelectorAll<HTMLElement>("[data-file]")) {
    const target = targets.get(moved.get(row.dataset.file!))
    const icon = row.querySelector<HTMLElement>(".paper-icon")
    if (!target || !icon || target.top < bounds.top || target.bottom > bounds.bottom) continue
    const source = icon.getBoundingClientRect()
    if (source.top < bounds.top || source.bottom > bounds.bottom) continue
    const x = target.left - source.left + (target.width - source.width) / 2
    const y = target.top - source.top + (target.height - source.height) / 2
    flights.push(
      icon.animate(
        [
          { transform: "none", opacity: 1 },
          {
            transform: `translate(${x * 0.42}px, ${y * 0.65}px) rotate(-12deg) scale(1.2)`,
            opacity: 1,
            offset: 0.5,
          },
          { transform: `translate(${x}px, ${y}px) scale(.24)`, opacity: 0 },
        ],
        { duration: 520, easing: "ease-in-out", delay: flights.length * 38, fill: "forwards" },
      ).finished,
    )
  }
  await Promise.allSettled(flights)
}

export function Destinations({
  items,
  filter,
  choose,
  completed = false,
}: {
  items: Proposal[]
  filter?: string
  choose?: (folder?: string) => void
  completed?: boolean
}) {
  const groups = useMemo(() => {
    const groups = new Map<string, Proposal[]>()
    for (const item of items) {
      const path = parent(item.proposedDestPath)
      if (!groups.has(path)) groups.set(path, [])
      groups.get(path)!.push(item)
    }
    return [...groups]
  }, [items])
  const [page, setPage] = useState(0)
  const pages = Math.ceil(groups.length / 4)
  const current = Math.min(page, pages - 1)
  if (!items.length) return null

  return (
    <section className="destinations" aria-label="Destination folders">
      {pages > 1 && (
        <Button
          aria-label="Previous folders"
          size="icon"
          disabled={!current}
          onClick={() => setPage(current - 1)}
        >
          <ChevronLeft size={16} />
        </Button>
      )}
      {groups.slice(current * 4, current * 4 + 4).map(([path, files]) => {
        const parts = path.split(/[\\/]/).filter(Boolean)
        const label =
          parts.slice(/^\d{4}$/.test(parts.at(-1) ?? "") ? -2 : -1).join(" / ") || path || "Current folder"
        const icon = (
          <>
            <span className="landing" data-folder={path}>
              <Archive small />
              {completed && files.slice(0, 3).map((file) => (
                <FileIcon key={file.fileId} path={file.sourcePath} />
              ))}
            </span>
            <span className="folder-label">
              <strong>{label}</strong>{" "}
              <small>
                {files.length} {files.length === 1 ? "file" : "files"}
              </small>
            </span>
          </>
        )
        return choose && groups.length > 1 ? (
          <button
            className="destination"
            key={path}
            title={path}
            aria-pressed={filter === path}
            onClick={() => choose(filter === path ? undefined : path)}
          >
            {icon}
          </button>
        ) : (
          <div className="destination" key={path} title={path}>
            {icon}
          </div>
        )
      })}
      {pages > 1 && (
        <Button
          aria-label="Next folders"
          size="icon"
          disabled={current + 1 >= pages}
          onClick={() => setPage(current + 1)}
        >
          <ChevronRight size={16} />
        </Button>
      )}
    </section>
  )
}

export function Filed({ items, renamed }: { items: Proposal[]; renamed: boolean }) {
  const [filter, setFilter] = useState<string>()
  const [selected, setSelected] = useState<Proposal>()
  const [limit, setLimit] = useState(24)
  const files =
    filter === undefined ? items : items.filter((item) => parent(item.proposedDestPath) === filter)
  function choose(path?: string) {
    setFilter(path)
    setSelected(undefined)
    setLimit(24)
  }
  return (
    <>
      {!renamed && <Destinations items={items} filter={filter} choose={choose} completed />}
      {filter !== undefined && (
        <Button variant="quiet" size="small" onClick={() => choose()}>
          Show all files
        </Button>
      )}
      <div className="filed" key={filter}>
        {files.slice(0, limit).map((item) => (
          <button
            key={item.fileId}
            title={item.proposedDestPath}
            aria-pressed={item === selected}
            onClick={() => setSelected(selected === item ? undefined : item)}
          >
            <FileIcon path={item.proposedDestPath} />
            <bdi>{basename(item.proposedDestPath)}</bdi>
          </button>
        ))}
      </div>
      {limit < files.length && <Button onClick={() => setLimit(limit + 24)}>Show more</Button>}
      {selected && (
        <div className="result-notice" role="status">
          <p>
            From <bdi>{selected.sourcePath}</bdi>
          </p>
          <p>
            To <bdi>{selected.proposedDestPath}</bdi>
          </p>
        </div>
      )}
    </>
  )
}

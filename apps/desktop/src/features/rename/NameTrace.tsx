import { useState } from "react"
import { ScanLine } from "lucide-react"
import { Button } from "../../components/ui/controls"
import type { EvidenceSource, TraceToken } from "../../lib/types"

const sources: Record<EvidenceSource, string> = {
  userRule: "Saved rule", learnedHabit: "Learned habit", knownDocumentPattern: "Document pattern",
  downloadOrigin: "Download origin", onnxClassifier: "File type", ocrText: "Scanned text",
  semanticNeighbor: "Similar file", localLlm: "On-device AI", fileMetadata: "File details",
}

export function readable(value: string) {
  const label = value.replaceAll("_", " ").replace(/([a-z])([A-Z])/g, "$1 $2").toLowerCase()
  return label.charAt(0).toUpperCase() + label.slice(1)
}

export function NameTrace({ tokens }: { tokens: TraceToken[] }) {
  const [selected, setSelected] = useState(0)
  const token = tokens[selected]
  if (!token) return <p>No name details available.</p>
  return (
    <div className="name-trace">
      <div role="group" aria-label="Name parts" className="flex flex-wrap gap-2">
        {tokens.map((part, index) => (
          <Button key={index} size="small" variant="chip" aria-pressed={index === selected}
            onClick={() => { setSelected(index) }}>
            <bdi>{part.renderedValue || part.tokenName}</bdi>
          </Button>
        ))}
      </div>
      <div aria-live="polite" className="token-source">
        <div key={selected}>
          <strong>{readable(token.tokenName)}</strong> · {sources[token.source]}
          <p><ScanLine size={15} /><bdi>{token.matchedSnippet || token.rawValue}</bdi></p>
        </div>
      </div>
    </div>
  )
}

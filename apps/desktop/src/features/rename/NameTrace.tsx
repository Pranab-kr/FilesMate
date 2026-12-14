import { useState } from "react"
import { ArrowRight, FileText, ScanLine } from "lucide-react"
import { Button } from "../../components/ui/controls"
import type { EvidenceSource, TraceToken } from "../../lib/types"

const sources: Record<EvidenceSource, string> = {
  userRule: "Saved rule", learnedHabit: "Learned habit", knownDocumentPattern: "Document pattern",
  downloadOrigin: "Download origin", onnxClassifier: "Local classifier", ocrText: "Scanned text",
  semanticNeighbor: "Similar file", localLlm: "Local model", fileMetadata: "File metadata",
}

const example: TraceToken[] = [
  { tokenName: "date", rawValue: "14 May 2026", renderedValue: "2026-05-14",
    source: "knownDocumentPattern", matchedSnippet: "Paid on 14 May 2026", ruleId: null },
  { tokenName: "vendor", rawValue: "Fern & Co", renderedValue: "Fern-Co",
    source: "knownDocumentPattern", matchedSnippet: "Fern & Co", ruleId: null },
  { tokenName: "doc_type", rawValue: "Receipt", renderedValue: "Receipt",
    source: "knownDocumentPattern", matchedSnippet: "Receipt #1042", ruleId: null },
  { tokenName: "ext", rawValue: "pdf", renderedValue: "pdf",
    source: "fileMetadata", matchedSnippet: "scan_0042.pdf", ruleId: null },
]

export function readable(value: string) {
  const label = value.replaceAll("_", " ").replace(/([a-z])([A-Z])/g, "$1 $2").toLowerCase()
  return label.charAt(0).toUpperCase() + label.slice(1)
}

export function NameTrace({ tokens, onSelect }: { tokens: TraceToken[]; onSelect?: (name: string) => void }) {
  const [selected, setSelected] = useState(0)
  const token = tokens[selected]
  if (!token) return <p>No name details available.</p>
  return (
    <div className="name-trace">
      <div role="group" aria-label="Name parts" className="flex flex-wrap gap-2">
        {tokens.map((part, index) => (
          <Button key={index} size="small" variant="chip" aria-pressed={index === selected}
            onClick={() => { setSelected(index); onSelect?.(part.tokenName) }}>
            <bdi>{part.renderedValue || part.tokenName}</bdi>
          </Button>
        ))}
      </div>
      <div aria-live="polite" className="token-source">
        <div key={selected}>
          <strong>{readable(token.tokenName)}</strong> · {sources[token.source]}
          {token.ruleId && <> · <bdi>{token.ruleId}</bdi></>}
          <p><ScanLine size={15} /><bdi>{token.matchedSnippet || token.rawValue}</bdi></p>
        </div>
      </div>
    </div>
  )
}

export function SampleReceipt() {
  const [part, setPart] = useState("date")
  return (
    <section className="sample-receipt" aria-label="Example receipt" data-part={part}>
      <div className="receipt-drawing" aria-hidden="true">
        <div className="receipt-slip">
          <FileText size={21} />
          <strong className="receipt-vendor">Fern &amp; Co</strong>
          <span className="receipt-type">Receipt #1042</span>
          <span className="receipt-date">14 May 2026</span>
          <i />
          <b>Paid · $24.00</b>
        </div>
      </div>
      <div>
        <div className="eyebrow">Example · Why this name?</div>
        <div className="sample-diff">
          <code>scan_0042.<span className="receipt-ext">pdf</span></code><ArrowRight size={16} />
          <code>2026-05-14_Fern-Co_Receipt.pdf</code>
        </div>
        <p>Choose a part of the name to see its source.</p>
        <NameTrace tokens={example} onSelect={setPart} />
      </div>
    </section>
  )
}

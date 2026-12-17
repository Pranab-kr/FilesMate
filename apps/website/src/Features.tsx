import { useState } from "react"
import { ArrowDown, Check, Files, FolderOpen, ScanText, Search, Undo2 } from "lucide-react"
import { Folder, Paper } from "./Artwork"
import { Thumbnail } from "./Workspace"
import { samples } from "./samples"
import boat from "./assets/boat.jpg"

const actions = {
  Organize: "Move the receipt into a folder. Keep its original name.",
  Rename: "Use the date and café name. Keep the receipt in Downloads.",
  Both: "Give the receipt a useful name and file it with the others.",
}

function ReceiptExample() {
  const [action, setAction] = useState<keyof typeof actions>("Organize")
  const moves = action !== "Rename"
  const renames = action !== "Organize"
  return (
    <section className="receipt-example" aria-label="Receipt example">
      <div>
        <div className="eyebrow">A closer look</div>
        <h2>One receipt.<br /><em>Three choices.</em></h2>
        <p>What would you do with a scan from Lake Coffee? Pick an action to see what changes.</p>
        <div className="action-picker" role="group" aria-label="Receipt actions">
          {(["Organize", "Rename", "Both"] as const).map((name) => (
            <button key={name} aria-pressed={name === action} onClick={() => setAction(name)}>{name}</button>
          ))}
        </div>
      </div>
      <div className="path-card">
        <div className="path-art" data-moves={moves}>
          <Folder label={moves ? "Receipts" : "Downloads"} />
          <Paper type="PDF" />
        </div>
        <span>Downloads/scan_001.pdf</span>
        <ArrowDown size={18} aria-hidden="true" />
        <output><span key={action}>Downloads/{moves && <b>Receipts/</b>}{renames ? <b>2026-06-15_Lake-Coffee.pdf</b> : "scan_001.pdf"}</span></output>
        <p>{actions[action]}</p>
      </div>
    </section>
  )
}

function Rename() {
  const fields = ["Lake Coffee", "2026-06-15", "$12.50"]
  const [chosen, setChosen] = useState(fields.slice(0, 2))
  return (
    <div className="rename">
      <div className="receipt">
        <strong>Lake Coffee</strong>
        <small>June 15, 2026</small>
        <div>
          <span>2 × Latte</span>
          <span>$9.00</span>
        </div>
        <div>
          <span>Croissant</span>
          <span>$3.50</span>
        </div>
        <div>
          <b>Total</b>
          <b>$12.50</b>
        </div>
      </div>
      <div className="template">
        <p>Choose what goes into the name</p>
        <div className="tokens">
          {fields.map((field) => (
            <button
              key={field}
              aria-pressed={chosen.includes(field)}
              onClick={() =>
                setChosen(
                  chosen.includes(field) ? chosen.filter((name) => name !== field) : [...chosen, field],
                )
              }
            >
              {chosen.includes(field) && <Check size={14} />}
              {field}
            </button>
          ))}
        </div>
        <del>scan_001.pdf</del>
        <output key={chosen.join()}>{chosen.join("_").replaceAll(" ", "-") || "scan_001"}.pdf</output>
      </div>
    </div>
  )
}

function Find() {
  const [query, setQuery] = useState("mountain lake")
  const terms = query.trim().toLowerCase().split(/\s+/)
  const results = samples.filter((file) =>
    terms.every((word) => (file.name + " " + file.description).toLowerCase().includes(word)),
  )
  return (
    <div className="find">
      <label>
        <Search size={18} />
        <input
          aria-label="Search sample files"
          value={query}
          onChange={(event) => setQuery(event.target.value)}
          placeholder="Search sample files"
          type="search"
        />
      </label>
      <div className="results" role="status">
        {results.map((file) => (
          <div key={file.name}>
            <Thumbnail file={file} />
            <div>
              <b>{file.name}</b>
              <p>{file.description}</p>
            </div>
          </div>
        ))}
        {results.length === 0 && <p>No sample matches. Try “meeting” or “coffee”.</p>}
      </div>
    </div>
  )
}

function Cleanup() {
  const [moved, setMoved] = useState(false)
  return (
    <div className="cleanup">
      <div>
        {(moved ? ["IMG_2847.jpg"] : ["IMG_2847.jpg", "IMG_2847 (1).jpg"]).map((name) => (
          <figure key={name}>
            <img src={boat} alt="Boat on an alpine lake" loading="lazy" />
            <figcaption>{name}</figcaption>
          </figure>
        ))}
      </div>
      <button className="button primary small" onClick={() => setMoved(!moved)}>
        {moved ? (
          <>
            <Undo2 size={15} />
            Undo move
          </>
        ) : (
          "Move copy to Duplicates"
        )}
      </button>
      <p role="status">
        {moved ? "Copy moved to Duplicates. Original kept." : "One exact match in this sample."}
      </p>
    </div>
  )
}

const tools = [
  {
    icon: ScanText,
    name: "Smart Rename",
    copy: "Turn a receipt into a filename you’ll recognize. Pick the details you want to keep.",
    demo: Rename,
  },
  {
    icon: Search,
    name: "File Search",
    copy: "Remember the contents but forgot the name? Try a keyword from the sample descriptions.",
    demo: Find,
  },
  {
    icon: Files,
    name: "Clean Up",
    copy: "Compare duplicates side by side. Move the extra copy to a separate folder and keep the original.",
    demo: Cleanup,
  },
]

export function Features() {
  const [tool, setTool] = useState(tools[0]!)
  const Demo = tool.demo
  return (
    <>
      <section id="how">
        <div className="eyebrow">How it works</div>
        <h2>
          From clutter <em>to clarity.</em>
        </h2>
        <div className="steps">
          <article>
            <FolderOpen />
            <h3>Pick a folder</h3>
            <p>Drop in a few files or choose a folder like Downloads. FilesMate prepares a preview.</p>
          </article>
          <article>
            <Check />
            <h3>Review the changes</h3>
            <p>Check each proposed name and destination, then approve the ones you like.</p>
          </article>
          <article>
            <Undo2 />
            <h3>Change your mind</h3>
            <p>Restore a single file or undo a whole batch from your file history.</p>
          </article>
        </div>
      </section>
      <ReceiptExample />
      <section id="features">
        <div className="eyebrow">Features</div>
        <h2>
          Try the <em>tools.</em>
        </h2>
        <div className="toolbox">
          <div className="tool-list">
            {tools.map((item) => (
              <button key={item.name} aria-pressed={tool === item} onClick={() => setTool(item)}>
                <item.icon size={21} />
                {item.name}
                {item === tool && <span>{item.copy}</span>}
              </button>
            ))}
          </div>
          <div className="tool-sample">
            <Demo />
          </div>
        </div>
      </section>
    </>
  )
}

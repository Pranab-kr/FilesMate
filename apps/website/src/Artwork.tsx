import cabin from "./assets/cabin.jpg"

export function Folder({ label = "", empty = false }: { label?: string; empty?: boolean }) {
  return (
    <div className="folder" aria-hidden="true">
      <div className="folder-back" />
      {!empty && <><i /><i /><i /></>}
      <div className="folder-face">
        <div className="brass">
          <span>{label}</span>
        </div>
      </div>
    </div>
  )
}

export function Paper({ type }: { type: string }) {
  return (
    <div className={"paper paper-" + type} aria-hidden="true">
      <i />
      <i />
      <i />
      <i />
      <i />
      <i />
      <b>{type}</b>
    </div>
  )
}

function Clip() {
  return (
    <svg className="clip" viewBox="0 0 32 82" fill="none">
      <defs>
        <linearGradient id="metal" x1="0" y1="0" x2=".3" y2="1">
          <stop stopColor="#8f5c20" />
          <stop offset=".12" stopColor="#ffdf8c" />
          <stop offset=".35" stopColor="#b7833c" />
          <stop offset=".7" stopColor="#ffe099" />
          <stop offset="1" stopColor="#9c6a28" />
        </linearGradient>
      </defs>
      <defs>
        <path id="pin" d="M24 14V65a10 10 0 0 1-20 0V16c0-16 25-16 25 0v11M17 16V61a3.5 3.5 0 0 1-7 0V21" />
      </defs>
      <use href="#pin" stroke="#80531c" strokeWidth="4" strokeLinecap="round" />
      <use href="#pin" stroke="url(#metal)" strokeWidth="2.6" strokeLinecap="round" />
    </svg>
  )
}

export function DeskArt() {
  return (
    <div className="desk-art" aria-hidden="true">
      <svg className="trail trail-left" viewBox="0 0 240 215">
        <path d="M22 10C47 141 224 104 206 53C190 8 102 108 173 192" />
        <path className="tip" d="M157 188l18 7-1-18" />
      </svg>
      <svg className="trail trail-right" viewBox="0 0 230 215">
        <path d="M171 7C198 108 63 159 39 102C15 45 146 74 89 200" />
        <path className="tip" d="M83 182l5 20 17-11" />
      </svg>
      <div className="snapshot floaty">
        <img src={cabin} alt="" />
        <i />
      </div>
      <div className="report floaty">
        <Paper type="PDF" />
        <Clip />
      </div>
      <div className="filing floaty">
        <Folder label="Files" />
      </div>
      <div className="memo floaty">
        <div>
          Organize
          <br />
          downloads
        </div>
        <svg viewBox="0 0 100 28">
          <path d="M5 18Q26 9 72 9M19 21Q36 14 62 14m10-1 6 8Q87 8 97 3" />
        </svg>
      </div>
      <span className="twinkle one">✦</span>
      <span className="twinkle two">✦</span>
      <span className="twinkle three">✦</span>
      <span className="twinkle four">✦</span>
    </div>
  )
}

import { useId } from "react"

export function VerdictStamp({ allowed, preview }: { allowed: boolean; preview: boolean }) {
  const arc = useId()
  if (!allowed) {
    return (
      <svg className="stamp" viewBox="0 0 90 90" fill="none" stroke="currentColor" aria-hidden="true">
        <defs>
          <pattern id={arc} patternUnits="userSpaceOnUse" width="11" height="9">
            <path d="M-4 10 4-1M7 10l8-11" strokeWidth="5" />
          </pattern>
        </defs>
        <rect x="5" y="13" width="80" height="64" rx="4" strokeWidth="2.4" />
        <path fill={`url(#${arc})`} d="M9 17h72v8H9zm0 48h72v8H9z" />
        <path d="M45 30 62 59H28Z M45 40v8" strokeLinejoin="round" strokeLinecap="round" strokeWidth="3" />
        <circle cx="45" cy="53" r="1.6" fill="currentColor" />
      </svg>
    )
  }
  return (
    <svg className="stamp" viewBox="0 0 90 90" fill="none" stroke="currentColor" aria-hidden="true">
      <defs>
        <path id={arc} d="M16 45a29 29 0 1 1 58 0" />
        <path id={arc + "-bottom"} d="M9 45a36 36 0 0 0 72 0" />
      </defs>
      <circle cx="45" cy="45" r="42" strokeWidth="2" />
      <circle cx="45" cy="45" r="39" strokeDasharray="1 2" />
      <circle cx="45" cy="45" r="25" strokeWidth="1.3" />
      <text textAnchor="middle" stroke="none" fill="currentColor" fontSize="9" fontWeight="700" letterSpacing="1.6">
        <textPath href={`#${arc}`} startOffset="50%">FILESMATE</textPath>
        <textPath href={`#${arc}-bottom`} startOffset="50%">{preview ? "PREVIEW" : "VERIFIED"}</textPath>
      </text>
      <circle cx="12" cy="45" r="1.6" fill="currentColor" />
      <circle cx="78" cy="45" r="1.6" fill="currentColor" />
      <path d="m32 45 9 9 18-20" strokeWidth="5" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  )
}

// FilesMate adaptation of the folder interaction in Aceternity UI's Images
// Badge (Manu Arora). Local vector artwork keeps the header independent of
// remote images, user files and animation runtimes.
export function ImagesBadge() {
  return <svg className="brand-folder" aria-hidden="true" viewBox="0 0 40 40" width="40" height="40">
    <defs>
      <linearGradient id="folder-cloth" x2=".25" y2="1">
        <stop stopColor="#4d967c" />
        <stop offset="1" stopColor="#1f5a48" />
      </linearGradient>
    </defs>
    <path fill="#174c3d" d="M2 11q0-3 3-3l28-3q4-.5 4 3v23q0 3-4 3H5q-3 0-3-3Z" />
    <g className="folder-card snapshot">
      <rect x="9" y="4" width="22" height="19" rx="2" fill="#fffdf6" stroke="#8eac9d" strokeWidth=".6" />
      <path fill="#91c6cf" d="M11 6h18v13H11Z" />
      <circle cx="24" cy="10" r="2.5" fill="#fff2b6" />
      <path fill="#337869" d="m11 16 6-6 6 6 3-3 3 3v3H11Z" />
    </g>
    <g className="folder-card note">
      <rect x="10" y="4" width="20" height="22" rx="2" fill="#efb262" stroke="#b26e37" strokeWidth=".6" />
      <path d="M14 9h9m-9 4h12m-12 4h8" fill="none" stroke="#925327" strokeWidth="1.4" strokeLinecap="round" />
    </g>
    <g className="folder-card chart">
      <rect x="9" y="7" width="23" height="19" rx="2" fill="#fff4d6" stroke="#d9bc85" strokeWidth=".6" />
      <path d="M14 20v-5m5 5V11m5 9v-7m5 7v-9" stroke="#44836c" strokeWidth="2.5" />
    </g>
    <g className="folder-cover">
      <path fill="url(#folder-cloth)" stroke="#205747" strokeWidth=".8" d="M2 14q0-3 3-3h9q2 0 3 2l2 3h17q3 0 2.5 3l-2 13q-.5 3-4 3H6q-3 0-3-3Z" />
      <rect x="12.5" y="20.5" width="15" height="8" rx="1.4" fill="#dfad66" stroke="#764828" />
      <path fill="#ffecd0" d="M15 22h10v5H15Z" />
      <path stroke="#986639" strokeWidth=".85" d="M17 24.5h6" />
    </g>
  </svg>
}

// Layered paper, brass label holder and a pressed leaf. All shading is vector-only.
export function ArchiveArt({ ready }: { ready: boolean }) {
  return (
    <svg className="archive-art" viewBox="0 0 450 230" fill="none" aria-hidden="true">
      <defs>
        <linearGradient id="cloth" x2=".25" y2="1">
          <stop stopColor="#53917C" />
          <stop offset=".53" stopColor="#387765" />
          <stop offset="1" stopColor="#245949" />
        </linearGradient>
        <linearGradient id="brass" x2=".25" y2="1">
          <stop stopColor="#FFE9AD" />
          <stop offset=".4" stopColor="#D6A064" />
          <stop offset=".75" stopColor="#F2D69F" />
          <stop offset="1" stopColor="#B88351" />
        </linearGradient>
        <linearGradient id="sheet" x2=".2" y2="1">
          <stop stopColor="#FFFFFB" />
          <stop offset="1" stopColor="#F2E5C9" />
        </linearGradient>
        <radialGradient id="wax" cx=".34" cy=".23" r=".8">
          <stop stopColor="#599876" />
          <stop offset=".55" stopColor="#2b6b55" />
          <stop offset=".92" stopColor="#174839" />
          <stop offset="1" stopColor="#327960" />
        </radialGradient>
        <pattern id="weave" width="3" height="3" patternUnits="userSpaceOnUse">
          <path d="M0 1h3M1 0v3" stroke="#e8ebc3" strokeWidth=".5" opacity=".1" />
        </pattern>
        <path id="rim" d="M0-32q4 0 7 2t7 1q5-1 8 5t6 7q5 3 4 9t1 8q2 4-1 9t-3 7q0 5-6 8t-7 5q-2 4-9 3t-9 1q-5 2-10-2t-8-4q-4 0-7-7t-4-8q-5-3-3-10t1-8q-1-6 3-10t5-7q2-5 9-6t8-2q3-2 8-1Z" />
        <pattern id="hatch" patternUnits="userSpaceOnUse" width="4" height="4">
          <path d="M0 4 4 0" stroke="currentColor" strokeWidth=".6" />
        </pattern>
        <g id="sprig">
          <path d="M0 0Q8-61 81-117M15-44Q17-68 13-89M35-72Q54-86 80-85M5-20Q25-41 53-42"
            stroke="#507C61" strokeWidth="1.7" />
          <g fill="#83A183">
            <path d="M17-56Q-3-64 4-101Q24-77 17-56Z" />
            <path d="M30-64Q17-90 42-117Q45-90 30-64Z" />
            <path d="M53-93Q56-121 100-131Q78-98 53-93Z" />
            <path d="M38-74Q63-99 92-82Q58-71 38-74Z" />
            <path d="M25-37Q57-61 77-41Q49-31 25-37Z" />
          </g>
          <path fill="#557E66" d="M11-33Q-15-40-17-73Q10-63 11-33ZM18-49Q37-77 72-66Q49-45 18-49ZM2-10Q33-36 51-19Q25-5 2-10Z"/>
          <path d="M16-54 7-88M28-59 37-101M53-94 83-120M39-75 75-84M8-35-10-62M19-49 57-64M27-37 62-43M3-11 37-20"
            stroke="#365C4C" opacity=".65" />
        </g>
      </defs>

      <g stroke="currentColor" opacity=".35" strokeWidth=".8">
        <circle cx="239" cy="137" r="125" strokeDasharray="2 5" />
        <circle cx="239" cy="137" r="113" />
        <path d="M40 182H414M94 67H331M109 52V194M368 111V189" strokeDasharray="3 6" />
        <path d="M99 67h20m-10-10v20m250 105h18m-9-9v18" />
      </g>
      <g fill="currentColor">
        <circle cx="101" cy="99" r="22" fill="url(#hatch)" opacity=".5" />
        <circle cx="355" cy="57" r="3" />
        <circle cx="72" cy="162" r="2" />
        <path d="M323 12q0 11 10 11-10 0-10 11 0-11-10-11 10 0 10-11M72 48q0 8 8 8-8 0-8 8 0-8-8-8 8 0 8-8" />
      </g>
      <ellipse fill="#1B4135" opacity=".085" cx="234" cy="191" rx="140" ry="15" />
      <ellipse fill="#1B4135" opacity=".12" cx="238" cy="190" rx="114" ry="10" />
      <use href="#sprig" transform="translate(307 185) rotate(4) scale(.95)" />
      <use href="#sprig" transform="translate(172 184) scale(-.79 .69) rotate(16)" />

      <g strokeLinejoin="round">
        {/* Rear board and file dividers */}
        <path fill="#265748" stroke="#1D493C" d="M135 83q-2-7 6-8l168-14q7-1 7 7l-8 105-148 17Z" />
        <path fill="#DEA167" stroke="#B47D49" d="m162 80 6-35q1-5 6-4l47 6 11 12 79 12-17 91-148-17Z" />
        <g className="archive-sheet">
          <path fill="url(#sheet)" stroke="#CBB996" d="m143 60 109-33 26 13 20 76-127 35Z" />
          <path fill="#D9C7A7" d="m252 27 26 13-20 6Z" />
          <path stroke="#C3B695" strokeWidth="2" d="m161 69 39-12m-37 19 75-23m-73 30 64-20" />
        </g>
        <path fill="#F0BD74" stroke="#C48F53" d="m136 89 73-7 8-9 49-4 7 7 32-2-1 68-157 8Z" />
        <g transform="rotate(6 236 96)">
          <rect x="188" y="47" width="104" height="92" rx="2" fill="url(#sheet)" stroke="#D7C8A9"/>
          <path d="M201 61h37m-37 7h73m-73 6h56" stroke="#C6BEA4" strokeWidth="2" />
          <path d="M266 58V42a5 5 0 0 1 10 0v17a3 3 0 0 1-6 0V46" stroke="#B5814A" strokeWidth="2.3" />
          <path d="M266 46v-4a5 5 0 0 1 10 0v17a3 3 0 0 1-5 2" stroke="#FFE5AF" />
        </g>
        <path fill="#D6814B" stroke="#B56839" d="m158 100 94-7 7-9 46-4 4 54-151 9Z" />
        <path fill="url(#sheet)" stroke="#C1AD88" d="m140 95 129-14 7 54-128 7Z" />
        {/* Folded book cloth with a stitched lip */}
        <path fill="#1C493E" stroke="#1A4C3D" d="m290 106 26-36-4 101q0 5-5 8l-26 20Z" />
        <path fill="#376655" d="m298 115 14-30-5 88-17 12Z" />
        <path fill="#123F33" d="M299 112q-5 74-14 84l14-10 7-78 4-15Z" />
        <path fill="url(#cloth)" stroke="#1D5646" strokeWidth="1.4"
          d="M119 90q-1-6 6-6l52 5q4 0 7 4l8 10 103 8q6 1 5 7l-12 76q-1 8-9 7l-138-14q-6-1-7-8Z" />
        <path fill="url(#weave)" d="M122 87l56 6 12 13 108 9-12 81-148-13Z" />
        <path d="m121 89 57 5 12 13 107 9-12 76q-1 6-7 5l-137-14-4-4Z"
          stroke="#B8D6B6" strokeDasharray="3 3" opacity=".65" />
        <path fill="#12382E" d="m121 91 56 6 13 13 107 10-1 4-109-10-12-13-53-6Z" opacity=".18" />
        {/* A brass label frame with a paper insert */}
        <g transform="translate(173 127) rotate(5.7)">
          <rect y="3" width="80" height="30" rx="4" fill="#193E36" opacity=".75" />
          <rect width="80" height="30" rx="3" fill="url(#brass)" stroke="#775633" />
          <rect x="9" y="5" width="62" height="20" rx="1" fill="url(#sheet)" stroke="#996C40" strokeWidth="1.5" />
          <path stroke="#AFA381" strokeWidth="1.5" d="M20 13h40m-40 5h26" />
          <circle cx="4.5" cy="15" r="1.5" fill="#845833" />
          <circle cx="75.5" cy="15" r="1.5" fill="#845833" />
        </g>
      </g>
      {ready && <g transform="translate(305 166)">
        <path d="m-19 17-10 34 13-6 8 10 11-36m0 2 13 29 6-11 13 2-17-29" fill="url(#brass)" stroke="#976139" />
        <path d="m-17 19-8 27 10-5 5 7 7-26m8 0 11 22 4-9 10 2-14-23" fill="#b66331" />
        <use href="#rim" y="3" fill="#0b362c" stroke="#12372d" opacity=".66" />
        <use href="#rim" fill="url(#wax)" stroke="#d8ae6b" strokeWidth="1.5" />
        <circle r="28" fill="#123b30" stroke="#ddc487" />
        <circle r="26" fill="url(#wax)" stroke="#153e33" />
        <circle r="23" stroke="#f9daa0" strokeWidth="2.5" strokeDasharray="1.1 3.15" />
        <circle r="19.5" stroke="#f4d99f" strokeWidth=".75" />
        <path d="m-10 0 7 7L11-7" stroke="#123b30" strokeWidth="5.5" strokeLinecap="round" strokeLinejoin="round" />
        <path d="m-10-1 7 7L11-8" stroke="#fff3c9" strokeWidth="4" strokeLinecap="round" strokeLinejoin="round" />
      </g>}
    </svg>
  )
}

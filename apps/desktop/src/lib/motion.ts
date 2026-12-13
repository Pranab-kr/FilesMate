import { useCallback, useEffect, useLayoutEffect, useState } from "react"

function readStoredPreference(key: string): boolean | null {
  try {
    const value = localStorage.getItem(key)
    return value === null ? null : value === "true"
  } catch {
    return null
  }
}

export function useMediaPreference(key: string, mediaQuery: string) {
  const [override, setOverride] = useState<boolean | null>(() => readStoredPreference(key))
  const [systemMatches, setSystemMatches] = useState<boolean>(
    () => window.matchMedia?.(mediaQuery).matches ?? false,
  )

  useEffect(() => {
    const query = window.matchMedia?.(mediaQuery)
    if (!query) return
    const onChange = (event: MediaQueryListEvent) => setSystemMatches(event.matches)
    setSystemMatches(query.matches)
    query.addEventListener("change", onChange)
    return () => query.removeEventListener("change", onChange)
  }, [mediaQuery])

  const setEnabled = useCallback(
    (next: boolean) => {
      setOverride(next)
      try {
        localStorage.setItem(key, String(next))
      } catch {
        // Preferences still work for this session when storage is unavailable.
      }
    },
    [key],
  )

  return [override ?? systemMatches, setEnabled] as const
}

export function useAppearance() {
  const [dark, setDark] = useMediaPreference("filesmate.dark", "(prefers-color-scheme: dark)")
  const [reduced, setReduced] = useMediaPreference(
    "filesmate.reducedMotion",
    "(prefers-reduced-motion: reduce)",
  )

  useLayoutEffect(() => {
    document.documentElement.dataset.theme = dark ? "dark" : "light"
    document.documentElement.dataset.motion = reduced ? "reduced" : "normal"
  }, [dark, reduced])

  return { dark, setDark, reduced, setReduced }
}

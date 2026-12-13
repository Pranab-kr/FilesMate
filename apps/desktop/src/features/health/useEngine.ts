import { useEffect, useState } from "react"
import { appPing, isBrowserPreview } from "../../lib/ipc"
import { errorMessage } from "../../lib/error"
import type { AppPingResponse } from "../../lib/types"

interface EngineState {
  info?: AppPingResponse
  latency?: number
  error?: string
  busy: boolean
}

export function useEngine() {
  const [state, setState] = useState<EngineState>({ busy: true })
  const [revision, setRevision] = useState(0)
  const preview = isBrowserPreview()

  useEffect(() => {
    let active = true
    let timer: number
    async function ping() {
      const start = performance.now()
      try {
        const info = await appPing()
        if (active) setState({ info, busy: false, latency: performance.now() - start })
      } catch (error) {
        if (active) setState({ error: errorMessage(error), busy: false })
      }
      if (active && !preview) timer = window.setTimeout(ping, 30_000)
    }

    void ping()
    return () => {
      active = false
      window.clearTimeout(timer)
    }
  }, [revision, preview])

  function refresh() {
    setState(previous => ({ ...previous, busy: true }))
    setRevision(value => value + 1)
  }

  return { ...state, preview, refresh }
}

export type Engine = ReturnType<typeof useEngine>

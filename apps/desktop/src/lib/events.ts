import { useEffect, useEffectEvent } from "react"
import { listen } from "@tauri-apps/api/event"
import { isBrowserPreview } from "./ipc"

export function useDesktopEvent<T>(name: string, callback: (payload: T) => void) {
  const handle = useEffectEvent(callback)
  useEffect(() => {
    if (isBrowserPreview()) return
    let active = true
    const subscription = listen<T>(name, event => { if (active) handle(event.payload) }, { target: "main" })
      .catch(() => undefined)
    return () => {
      active = false
      void subscription.then(stop => stop?.())
    }
  }, [name])
}

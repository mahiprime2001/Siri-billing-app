"use client"

import { useEffect, useState } from "react"
import { makeOnlineSettler } from "@/lib/online-settle"

/**
 * Is the network there, by Windows' own signal? Short flickers (under 5 s, e.g. Wi-Fi reconnecting) are ignored,
 * so the "System is offline" note and the store log only show real outages (lib/online-settle.ts).
 */
export function useOnlineStatus() {
  const [online, setOnline] = useState(true) // Assume online by default

  useEffect(() => {
    const settler = makeOnlineSettler(navigator.onLine, setOnline, {
      set: (fn, ms) => setTimeout(fn, ms),
      clear: (h) => clearTimeout(h as ReturnType<typeof setTimeout>),
    })
    setOnline(navigator.onLine) // Set initial status

    const handleOnline = () => settler.update(true)
    const handleOffline = () => settler.update(false)

    window.addEventListener("online", handleOnline)
    window.addEventListener("offline", handleOffline)

    return () => {
      settler.stop()
      window.removeEventListener("online", handleOnline)
      window.removeEventListener("offline", handleOffline)
    }
  }, [])

  return online
}

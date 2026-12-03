/**
 * Windows' own network signal (navigator.onLine) can flicker: at Ballari on 2026-12-03 it went off/on ~49 times in
 * one minute while Wi-Fi reconnected, and every flip was shown and logged. This settles it: "offline" only counts
 * once it has lasted `offlineAfterMs`; "online" counts at once (and cancels an offline still waiting).
 * Timers are passed in so the tests can drive the clock.
 */
export type Timers = {
  set: (fn: () => void, ms: number) => unknown
  clear: (handle: unknown) => void
}

export const OFFLINE_AFTER_MS = 5000

export function makeOnlineSettler(
  initial: boolean,
  report: (online: boolean) => void,
  timers: Timers,
  offlineAfterMs = OFFLINE_AFTER_MS,
) {
  let shown = initial
  let pending: unknown = null

  const cancel = () => {
    if (pending !== null) timers.clear(pending)
    pending = null
  }

  return {
    /** Windows says the network is (not) there. */
    update(online: boolean) {
      if (online) {
        cancel()
        if (!shown) {
          shown = true
          report(true)
        }
        return
      }
      if (!shown || pending !== null) return // already offline, or already waiting to say so
      pending = timers.set(() => {
        pending = null
        if (shown) {
          shown = false
          report(false)
        }
      }, offlineAfterMs)
    },
    stop: cancel,
    get online() {
      return shown
    },
  }
}

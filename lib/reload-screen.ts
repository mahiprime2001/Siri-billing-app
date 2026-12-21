// "Reload screen": F5 / Ctrl+R are blocked on the billing screen (staff were reloading by accident, sometimes
// many times a second). The profile menu has "Reload screen" instead, and Ctrl+Shift+R is kept as a hidden
// shortcut for support. Both save the open bills first, then reload.

export const SAVE_OPEN_BILLS_EVENT = "siri:save-open-bills"

export type ReloadKey = "block" | "reload" | null

/** What to do with a key press: block it, reload (the hidden Ctrl+Shift+R), or nothing. */
export function reloadKeyAction(e: { key: string; ctrlKey: boolean; metaKey: boolean; shiftKey: boolean }): ReloadKey {
  const key = (e.key || "").toLowerCase()
  const ctrl = e.ctrlKey || e.metaKey
  if (ctrl && e.shiftKey && key === "r") return "reload"
  if (key === "f5") return "block"
  if (ctrl && key === "r") return "block"
  return null
}

/** Ask the billing screen to save the open bills (waits up to `waitMs`), then reload the page. */
export async function saveOpenBillsThenReload(waitMs = 3000): Promise<void> {
  let saving: Promise<void> | null = null
  window.dispatchEvent(
    new CustomEvent(SAVE_OPEN_BILLS_EVENT, { detail: { done: (p: Promise<void>) => { saving = p } } }),
  )
  if (saving) {
    await Promise.race([saving, new Promise<void>((resolve) => setTimeout(resolve, waitMs))])
  }
  window.location.reload()
}

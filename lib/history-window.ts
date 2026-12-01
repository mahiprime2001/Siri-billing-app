/**
 * Billing History shows only the last few days (the owner's rule, 2026-12-01: never more than three days).
 * Days are India dates ("YYYY-MM-DD", the same keys Billing History groups by): today and the two days before.
 */
export const HISTORY_DAYS = 3

/** The first day shown, for India's `todayKey` ("YYYY-MM-DD"): today minus (days - 1). */
export function historyFirstDay(todayKey: string, days: number = HISTORY_DAYS): string {
  const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(todayKey)
  if (!m) return todayKey
  const d = new Date(Date.UTC(Number(m[1]), Number(m[2]) - 1, Number(m[3])))
  d.setUTCDate(d.getUTCDate() - Math.max(0, days - 1))
  return d.toISOString().slice(0, 10)
}

/** Is a bill of this day (India date key) inside the window that starts at `firstDay`? */
export function inHistoryWindow(dateKey: string, firstDay: string): boolean {
  return Boolean(dateKey) && dateKey >= firstDay
}

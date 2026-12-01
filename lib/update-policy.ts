/**
 * The store app's update rule (pure functions, easy to test; the timers and screens live in components/Updater.tsx).
 *
 *   The FIRST time the app is opened each day, a new version (if there is one) is downloaded and installed by itself,
 *   with a "please wait" screen. After that nothing is installed by itself: the app looks every 30 minutes and, when
 *   a newer version exists, shows the blue "Update Available" box (Install Now / Later). "Check for updates" asks
 *   at once. An update found after the morning one is installed only when the person clicks "Install Now".
 */
export const RETRY_AFTER_CHECK_FAILURE_MS = 5 * 60_000
export const RETRY_AFTER_INSTALL_FAILURE_MS = 30 * 60_000
/** After the morning update, how often the app quietly looks for a newer version to offer. */
export const ANNOUNCE_EVERY_MS = 30 * 60_000
/** "Later" on the Update box hides that version's box for this long. */
export const MUTE_AFTER_LATER_MS = 4 * 60 * 60_000

/** Today's date on this PC, e.g. "2026-11-14" (the day boundary is the shop's own midnight). */
export function localDay(d: Date): string {
  const pad = (n: number) => String(n).padStart(2, "0")
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`
}

export interface MorningCheck {
  today: string
  lastDoneDay: string | null // the day the automatic check last completed
  busy: boolean // a bill, invoice edit or replacement is open
  running: boolean // a check or install is already under way
  now: number
  retryNotBefore: number
}

/** Should the once-a-day automatic update run right now? */
export function shouldRunMorningUpdate(c: MorningCheck): boolean {
  if (c.running || c.busy) return false
  if (c.now < c.retryNotBefore) return false
  return c.lastDoneDay !== c.today
}

export interface AnnounceCheck {
  today: string
  lastDoneDay: string | null // the day the automatic (morning) check last completed
  running: boolean // a check or install is already under way
  now: number
  nextAnnounceAt: number // not before this moment
}

/** Should the app quietly look for a newer version to OFFER (blue box, never installed by itself) right now? */
export function shouldAnnounceUpdate(c: AnnounceCheck): boolean {
  if (c.running) return false
  if (c.lastDoneDay !== c.today) return false // the morning check goes first and handles the new day
  return c.now >= c.nextAnnounceAt
}

/**
 * An update the app started installing (saved just before the installer takes over, because on Windows the app is
 * closed at once and never learns how the install went). Read back at the next start.
 */
export interface UpdateAttempt {
  from: string // the version that was running
  to: string // the version being installed
  at: string // when (ISO time)
}

export type AttemptOutcome =
  | { kind: "none" }
  | { kind: "installed"; attempt: UpdateAttempt }
  | { kind: "failed"; attempt: UpdateAttempt }

/**
 * What became of the last install, now that the app runs `current` again.
 *   - this IS the new version: it installed;
 *   - still the old version: the installer did not finish (most often Windows asked for an administrator and nobody
 *     approved it). That is the Vastraalaya case of 2026-11-29..12-01: tried every morning, never installed, silent;
 *   - another version entirely (installed by hand since): nothing to say.
 * An attempt older than 2 days is ignored (the app was not used for a while; the next morning try decides).
 */
export function judgeUpdateAttempt(attempt: UpdateAttempt | null, current: string, now: number): AttemptOutcome {
  if (!attempt || !attempt.to || !current) return { kind: "none" }
  const age = now - Date.parse(attempt.at)
  if (!(age >= 0) || age > 2 * 24 * 60 * 60_000) return { kind: "none" }
  if (current === attempt.to) return { kind: "installed", attempt }
  if (current === attempt.from) return { kind: "failed", attempt }
  return { kind: "none" }
}

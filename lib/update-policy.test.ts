import test from "node:test"
import assert from "node:assert/strict"
import { localDay, shouldRunMorningUpdate, type MorningCheck } from "./update-policy.ts"

const base: MorningCheck = {
  today: "2026-11-14",
  lastDoneDay: "2026-11-13",
  busy: false,
  running: false,
  now: 1_000_000,
  retryNotBefore: 0,
}

test("the first time the app is opened on a new day, the automatic update runs", () => {
  assert.equal(shouldRunMorningUpdate(base), true)
  assert.equal(shouldRunMorningUpdate({ ...base, lastDoneDay: null }), true)
})

test("once it has run today it does not run again until tomorrow", () => {
  assert.equal(shouldRunMorningUpdate({ ...base, lastDoneDay: "2026-11-14" }), false)
  assert.equal(shouldRunMorningUpdate({ ...base, lastDoneDay: "2026-11-14", today: "2026-11-15" }), true)
})

test("it waits while a bill is open or another check is running", () => {
  assert.equal(shouldRunMorningUpdate({ ...base, busy: true }), false)
  assert.equal(shouldRunMorningUpdate({ ...base, running: true }), false)
})

test("after a failure it waits before trying again, then tries", () => {
  assert.equal(shouldRunMorningUpdate({ ...base, retryNotBefore: base.now + 1 }), false)
  assert.equal(shouldRunMorningUpdate({ ...base, retryNotBefore: base.now }), true)
})

test("the day is the shop's own local date", () => {
  assert.equal(localDay(new Date(2026, 10, 14, 0, 5)), "2026-11-14")
  assert.equal(localDay(new Date(2026, 10, 14, 23, 59)), "2026-11-14")
  assert.equal(localDay(new Date(2026, 0, 3, 9, 0)), "2026-01-03")
})

import { shouldAnnounceUpdate, type AnnounceCheck } from "./update-policy.ts"

const announce: AnnounceCheck = { today: "2026-11-14", lastDoneDay: "2026-11-14", running: false, now: 5_000_000, nextAnnounceAt: 0 }

test("after the morning update, the app looks for a newer version to offer", () => {
  assert.equal(shouldAnnounceUpdate(announce), true)
})

test("it does not look before the morning update has run, or while something else is running", () => {
  assert.equal(shouldAnnounceUpdate({ ...announce, lastDoneDay: "2026-11-13" }), false)
  assert.equal(shouldAnnounceUpdate({ ...announce, lastDoneDay: null }), false)
  assert.equal(shouldAnnounceUpdate({ ...announce, running: true }), false)
})

test("it looks at most once per interval", () => {
  assert.equal(shouldAnnounceUpdate({ ...announce, nextAnnounceAt: announce.now + 1 }), false)
  assert.equal(shouldAnnounceUpdate({ ...announce, nextAnnounceAt: announce.now }), true)
})

import { judgeUpdateAttempt } from "./update-policy.ts"

const at = "2026-12-01T05:14:39.000Z"
const now = Date.parse(at) + 20_000

test("the next start after an install tells whether it worked", () => {
  const a = { from: "1.0.223", to: "1.0.227", at }
  assert.deepEqual(judgeUpdateAttempt(a, "1.0.227", now), { kind: "installed", attempt: a })
  assert.deepEqual(judgeUpdateAttempt(a, "1.0.223", now), { kind: "failed", attempt: a }, "still the old version")
  assert.deepEqual(judgeUpdateAttempt(a, "1.0.228", now), { kind: "none" }, "another version was put on by hand")
})

test("no attempt, a broken one, or one from days ago says nothing", () => {
  assert.deepEqual(judgeUpdateAttempt(null, "1.0.223", now), { kind: "none" })
  assert.deepEqual(judgeUpdateAttempt({ from: "1.0.223", to: "", at }, "1.0.223", now), { kind: "none" })
  assert.deepEqual(judgeUpdateAttempt({ from: "1.0.223", to: "1.0.227", at: "not a date" }, "1.0.223", now), { kind: "none" })
  const old = { from: "1.0.223", to: "1.0.227", at: "2026-11-27T05:00:00.000Z" }
  assert.deepEqual(judgeUpdateAttempt(old, "1.0.223", now), { kind: "none" })
})

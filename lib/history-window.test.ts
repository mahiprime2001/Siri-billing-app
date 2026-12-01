import test from "node:test"
import assert from "node:assert/strict"
import { HISTORY_DAYS, historyFirstDay, inHistoryWindow } from "./history-window.ts"

test("three days: today and the two days before", () => {
  assert.equal(HISTORY_DAYS, 3)
  assert.equal(historyFirstDay("2026-12-01"), "2026-11-29")
  assert.equal(historyFirstDay("2026-03-01"), "2026-02-27", "across a month end")
  assert.equal(historyFirstDay("2028-03-01"), "2028-02-28", "leap year")
  assert.equal(historyFirstDay("2027-01-02"), "2026-12-31", "across a year end")
})

test("bills before the first day are left out", () => {
  const first = historyFirstDay("2026-12-01")
  assert.equal(inHistoryWindow("2026-12-01", first), true)
  assert.equal(inHistoryWindow("2026-11-29", first), true)
  assert.equal(inHistoryWindow("2026-11-28", first), false)
  assert.equal(inHistoryWindow("", first), false, "a bill with no date is not shown")
})

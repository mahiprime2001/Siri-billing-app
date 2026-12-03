import test from "node:test"
import assert from "node:assert/strict"
import { makeOnlineSettler, type Timers } from "./online-settle.ts"

/** A hand-driven clock: `tick(ms)` runs what is due. */
function clock() {
  let now = 0
  let next = 1
  const due = new Map<number, { at: number; fn: () => void }>()
  const timers: Timers = {
    set: (fn, ms) => { const id = next++; due.set(id, { at: now + ms, fn }); return id },
    clear: (h) => { due.delete(h as number) },
  }
  const tick = (ms: number) => {
    now += ms
    for (const [id, t] of [...due]) if (t.at <= now) { due.delete(id); t.fn() }
  }
  return { timers, tick }
}

test("a flicker shorter than 5 s is never shown or logged", () => {
  const { timers, tick } = clock()
  const seen: boolean[] = []
  const s = makeOnlineSettler(true, (o) => seen.push(o), timers)
  // the Ballari minute: off/on again and again
  for (let i = 0; i < 49; i++) { s.update(false); tick(300); s.update(true); tick(700) }
  tick(10_000)
  assert.deepEqual(seen, [])
  assert.equal(s.online, true)
})

test("a real outage is shown after 5 s, once, and the return at once", () => {
  const { timers, tick } = clock()
  const seen: boolean[] = []
  const s = makeOnlineSettler(true, (o) => seen.push(o), timers)
  s.update(false)
  tick(4999)
  assert.deepEqual(seen, [])
  s.update(false) // repeated "offline" does not restart or double it
  tick(1)
  assert.deepEqual(seen, [false])
  tick(60_000)
  assert.deepEqual(seen, [false])
  s.update(true)
  assert.deepEqual(seen, [false, true])
  s.update(true)
  assert.deepEqual(seen, [false, true])
})

test("starting offline reports nothing until it changes", () => {
  const { timers, tick } = clock()
  const seen: boolean[] = []
  const s = makeOnlineSettler(false, (o) => seen.push(o), timers)
  s.update(false)
  tick(10_000)
  assert.deepEqual(seen, [])
  s.update(true)
  assert.deepEqual(seen, [true])
})

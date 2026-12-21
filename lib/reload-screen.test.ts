import test from "node:test"
import assert from "node:assert/strict"
import { reloadKeyAction } from "./reload-screen.ts"

const key = (k: string, mods: Partial<{ ctrlKey: boolean; metaKey: boolean; shiftKey: boolean }> = {}) =>
  reloadKeyAction({ key: k, ctrlKey: false, metaKey: false, shiftKey: false, ...mods })

test("F5 and Ctrl+R are blocked", () => {
  assert.equal(key("F5"), "block")
  assert.equal(key("F5", { ctrlKey: true }), "block")
  assert.equal(key("r", { ctrlKey: true }), "block")
  assert.equal(key("R", { ctrlKey: true }), "block")
  assert.equal(key("r", { metaKey: true }), "block")
})

test("Ctrl+Shift+R is the hidden reload", () => {
  assert.equal(key("R", { ctrlKey: true, shiftKey: true }), "reload")
  assert.equal(key("r", { ctrlKey: true, shiftKey: true }), "reload")
})

test("normal typing and scanning are left alone", () => {
  assert.equal(key("r"), null)
  assert.equal(key("R", { shiftKey: true }), null)
  assert.equal(key("5"), null)
  assert.equal(key("Enter"), null)
  assert.equal(key("c", { ctrlKey: true }), null)
  assert.equal(key(""), null)
})

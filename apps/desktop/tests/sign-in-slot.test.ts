import test from "node:test";
import assert from "node:assert/strict";
import { signInSlot } from "../src/main/sign-in-slot";

function command() {
  const value = { killed: 0, kill() { value.killed++; } };
  return value;
}

test("a cancel while the sign-in is still starting keeps its command from starting", () => {
  const slot = signInSlot<ReturnType<typeof command>>();
  const turn = slot.begin();
  slot.cancel();
  assert.equal(slot.live(turn), false);
  // The next sign-in goes ahead.
  const next = slot.begin();
  assert.equal(slot.live(next), true);
});

test("a cancel stops the open sign-in, and only one is open at a time", () => {
  const slot = signInSlot<ReturnType<typeof command>>();
  const first = command();
  assert.equal(slot.live(slot.begin()), true);
  slot.hold(first);
  assert.throws(() => slot.begin(), /already open/);
  slot.cancel();
  assert.equal(first.killed, 1);
  assert.doesNotThrow(() => slot.begin());
});

test("a sign-in that has signed in is not stopped by a later cancel", () => {
  const slot = signInSlot<ReturnType<typeof command>>();
  const done = command();
  slot.begin();
  slot.hold(done);
  slot.release(done);
  slot.cancel();
  assert.equal(done.killed, 0);
});

test("a newer sign-in overtakes one still starting", () => {
  const slot = signInSlot<ReturnType<typeof command>>();
  const older = slot.begin();
  const newer = slot.begin();
  assert.equal(slot.live(older), false);
  assert.equal(slot.live(newer), true);
});

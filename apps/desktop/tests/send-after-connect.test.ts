import test from "node:test";
import assert from "node:assert/strict";
import { forgetAfterSettled } from "../src/renderer/send-after-connect";

const tick = () => new Promise<void>((resolve) => setImmediate(resolve));

test("a message waiting for its model is kept while the model list is still loading", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  let settle!: () => void;
  const list = new Promise<void>((resolve) => (settle = resolve));
  let forgotten = 0;
  forgetAfterSettled(() => list, () => forgotten++);
  // The list takes ten seconds: the message is still waiting.
  t.mock.timers.tick(10_000);
  await tick();
  assert.equal(forgotten, 0);
  settle();
  await tick();
  t.mock.timers.tick(2_999);
  assert.equal(forgotten, 0);
  // In, and no model chose itself within three seconds: the message stays unsent in the box.
  t.mock.timers.tick(1);
  assert.equal(forgotten, 1);
});

test("a failed model list starts the wait too, and a cancel stops it", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  let forgotten = 0;
  forgetAfterSettled(() => Promise.reject(new Error("unreachable")), () => forgotten++);
  await tick();
  t.mock.timers.tick(3_000);
  assert.equal(forgotten, 1);
  const cancel = forgetAfterSettled(() => Promise.resolve(), () => forgotten++);
  await tick();
  cancel();
  t.mock.timers.tick(3_000);
  assert.equal(forgotten, 1);
  // Cancelled before the list was in.
  let settle!: () => void;
  const stop = forgetAfterSettled(() => new Promise<void>((resolve) => (settle = resolve)), () => forgotten++);
  stop();
  settle();
  await tick();
  t.mock.timers.tick(3_000);
  assert.equal(forgotten, 1);
});

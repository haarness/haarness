import test from "node:test";
import assert from "node:assert/strict";
import { loginEvent } from "../src/main/login-output";

test("a sign-in is complete at its complete line, not when the command exits", () => {
  assert.deepEqual(loginEvent(JSON.stringify({ type: "complete", account: { loggedIn: true } })), { type: "complete" });
});

test("the sign-in address is https, or http on this computer only", () => {
  assert.deepEqual(loginEvent(JSON.stringify({ type: "login", url: "https://haarness.ai/device", code: "ABCD-EFGH" })), {
    type: "login",
    url: "https://haarness.ai/device",
    code: "ABCD-EFGH",
  });
  assert.deepEqual(loginEvent(JSON.stringify({ type: "login", url: "http://127.0.0.1:26080/oauth/authorize?x=1", code: null })), {
    type: "login",
    url: "http://127.0.0.1:26080/oauth/authorize?x=1",
  });
  assert.throws(() => loginEvent(JSON.stringify({ type: "login", url: "http://example.com/device" })));
  assert.throws(() => loginEvent(JSON.stringify({ type: "login", url: "file:///etc/passwd" })));
  assert.throws(() => loginEvent("Sign in to Haarness:"));
  assert.equal(loginEvent(JSON.stringify({ type: "progress" })), undefined);
});

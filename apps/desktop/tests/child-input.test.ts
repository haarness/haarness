import test from "node:test";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { giveInput } from "../src/main/child-input";

/** Runs `script` in Node with `text` as its input; its exit code and output. */
function run(script: string, text: string) {
  return new Promise<{ code: number | null; output: string; failed: Error | null }>((resolve) => {
    const child = spawn(process.execPath, ["-e", script], { stdio: ["pipe", "pipe", "inherit"] });
    let output = "";
    child.stdout.on("data", (chunk) => (output += chunk));
    giveInput(child.stdin, text);
    // Read from the stream: a listener here would hide one missing there.
    child.once("close", (code) => resolve({ code, output, failed: child.stdin.errored }));
  });
}

// More than a pipe holds, so the write is still under way as the program ends.
const long = "x".repeat(4 * 1024 * 1024);

test("a program that ends before it reads its input says so by its exit alone", async () => {
  const uncaught: unknown[] = [];
  const note = (error: unknown) => uncaught.push(error);
  process.on("uncaughtException", note);
  try {
    const { code, output, failed } = await run("console.log('not now'); process.exitCode = 3; process.stdin.destroy();", long);
    assert.equal(code, 3);
    assert.equal(output.trim(), "not now");
    assert.ok(failed, "the write failed, which is the case under test");
    assert.deepEqual(uncaught, []);
  } finally {
    process.off("uncaughtException", note);
  }
});

test("a program that reads its input gets all of it", async () => {
  const { code, output, failed } = await run(
    "let size = 0; process.stdin.on('data', (chunk) => (size += chunk.length)); process.stdin.on('end', () => console.log(size));",
    long,
  );
  assert.equal(code, 0);
  assert.equal(output.trim(), String(long.length));
  assert.equal(failed, null);
});

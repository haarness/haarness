/**
 * A tab under the debugger while the page itself starts loading something:
 * Chrome must hand over a load's request before the command stops pausing
 * requests, or that load never ends and the tab answers nothing more.
 */
import assert from "node:assert/strict";
import test from "node:test";
import { createAttribution } from "../src/core/downloads";
import type { FetchContext } from "../src/core/fetch-policy";
import { createTransport } from "../src/platform/chrome/cdp";
import { createSession, type SessionDeps } from "../src/platform/chrome/session";
import { installChrome } from "./fakes/chrome";

const context = {
  policy: { enabled: true, defaults: { browsing: "allow" }, sites: [] },
  approved: new Set(["https://shop.example"]),
} as unknown as FetchContext;

function tab() {
  const fake = installChrome();
  const calls: string[] = [];
  (fake.chrome.debugger as { sendCommand: unknown }).sendCommand = async (_target: unknown, method: string) => {
    calls.push(method);
    return method === "Page.getFrameTree" ? { frameTree: { frame: { id: "main", loaderId: "loader-1" } } } : {};
  };
  (fake.chrome.tabs as { get: unknown }).get = async () => ({ id: 7, url: "https://shop.example/downloads" });
  const transport = createTransport(7);
  const session = createSession(transport, {
    cache: { url: "https://shop.example/downloads" },
    files: {},
    attribution: createAttribution(),
    uploadsRoot: () => null,
    cursor: () => false,
    now: Date.now,
  } as unknown as SessionDeps);
  const starts = (url: string, navigationType = "differentDocument", frameId = "main") =>
    transport.receive("Page.frameStartedNavigating", { frameId, url, loaderId: "loader-2", navigationType });
  const hands = (url: string, frameId = "main") =>
    transport.receive("Fetch.requestPaused", { requestId: "paused-1", frameId, resourceType: "Document", request: { url } });
  return { calls, session, transport, starts, hands };
}

const soon = () => new Promise((resolve) => setTimeout(resolve, 30));
const report = "https://shop.example/report.txt";

test("a load a command set off gets its request before requests stop being paused", async () => {
  const { calls, session, starts, hands } = tab();
  const clicked = session.guard(context, new AbortController().signal, async () => starts(report));
  await soon();
  assert.ok(calls.includes("Fetch.enable"));
  assert.ok(!calls.includes("Fetch.disable"), "the load's request is still on its way");
  hands(report);
  await clicked;
  assert.deepEqual(calls.slice(-2), ["Fetch.continueRequest", "Fetch.disable"]);
  session.dispose();
});

test("a load that ends without a request, or has none to hand over, holds nothing up", async () => {
  for (const settle of [
    (at: ReturnType<typeof tab>) => at.transport.receive("Page.frameStoppedLoading", { frameId: "main" }),
    (at: ReturnType<typeof tab>) => at.transport.receive("Page.frameDetached", { frameId: "main", reason: "remove" }),
    (at: ReturnType<typeof tab>) =>
      at.transport.receive("Page.frameNavigated", { frame: { id: "main", loaderId: "loader-2", url: report }, type: "BackForwardCacheRestore" }),
  ]) {
    const at = tab();
    const started = performance.now();
    await at.session.guard(context, new AbortController().signal, async () => {
      at.starts(report);
      settle(at);
    });
    assert.ok(performance.now() - started < 500);
    at.session.dispose();
  }
  for (const [url, type] of [
    [`${report}#part`, "sameDocument"],
    ["about:blank", "differentDocument"],
    ["blob:https://shop.example/1", "differentDocument"],
  ]) {
    const at = tab();
    const started = performance.now();
    await at.session.guard(context, new AbortController().signal, async () => at.starts(url, type));
    assert.ok(performance.now() - started < 500, `${url} was waited for`);
    at.session.dispose();
  }
});

test("a request Chrome never hands over does not hold the command for long", async () => {
  const { calls, session, starts } = tab();
  const started = performance.now();
  await session.guard(context, new AbortController().signal, async () => starts(report));
  assert.ok(performance.now() - started < 3_000);
  assert.equal(calls.at(-1), "Fetch.disable");
  session.dispose();
});

import { test, expect, _electron as electron, chromium } from "@playwright/test";
import { mkdtemp, mkdir, readdir, readFile, rm, stat } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

import { stopChatHome } from "./fixtures/chat-home";

// A brand-new person's first run on Haarness Cloud, end to end: a fresh profile
// with nothing connected, a message typed before anything can answer it, the
// welcome's "Use Haarness Cloud", the browser sign-in, and the answer, without
// sending the message twice. Then, for a new email account, the next step:
// Start free trial lands on the web's trial entry, one press from the card step.
//
// Opt in with a local Cloud stack that grants new accounts starter credits and
// sells at least one live model:
//   HAARNESS_ACCOUNT_E2E_URL=http://127.0.0.1:<api port>
//   HAARNESS_ACCOUNT_E2E_MAIL=<the stack's mail outbox folder>  (optional: signs
//     up a new email account instead of the fixture's test account)
const api = process.env.HAARNESS_ACCOUNT_E2E_URL;
const outbox = process.env.HAARNESS_ACCOUNT_E2E_MAIL;

/** The newest sign-in code the stack mailed to `recipient`. */
async function codeFor(recipient: string): Promise<string> {
  for (let attempt = 0; attempt < 60; attempt++) {
    const names = await readdir(outbox!);
    const mails = await Promise.all(
      names
        .filter((name) => name.endsWith(".json"))
        .map(async (name) => ({ path: join(outbox!, name), at: (await stat(join(outbox!, name))).mtimeMs })),
    );
    for (const mail of mails.sort((a, b) => b.at - a.at)) {
      const body = JSON.parse(await readFile(mail.path, "utf8"));
      if (body.recipient === recipient && body.kind === "auth_signup") {
        const code = /\b(\d{6})\b/.exec(body.subject ?? body.body_text ?? "")?.[1];
        if (code) return code;
      }
    }
    await new Promise((done) => setTimeout(done, 500));
  }
  throw Error(`No sign-in code for ${recipient}`);
}

test("a new person's first message on Haarness Cloud is answered after one sign-in", async () => {
  test.skip(!api, "Set HAARNESS_ACCOUNT_E2E_URL to the local fixture Cloud API");
  test.setTimeout(240000);
  expect(new URL(api!).hostname).toBe("127.0.0.1");
  const root = await mkdtemp(join(tmpdir(), "haarness-cloud-first-run-"));
  await mkdir(join(root, "project"));
  const env: Record<string, string> = {
    ...Object.fromEntries(
      Object.entries(process.env).filter((entry): entry is [string, string] => entry[1] !== undefined),
    ),
    HAARNESS_BIN: resolve(process.env.HAARNESS_BIN ?? "../../target/debug/haarness"),
    HAARNESS_DATA_DIR: join(root, "data"),
    HAARNESS_CLOUD_CONFIG_DIR: join(root, "account"),
    HAARNESS_DESKTOP_DATA: join(root, "desktop"),
    HAARNESS_CLOUD_API_URL: api!,
    HAARNESS_DESKTOP_TEST: "1",
    // Nothing reports this run's usage anywhere.
    HAARNESS_TELEMETRY: "0",
  };
  // A first run: no test provider, nothing connected.
  delete env.HAARNESS_TEST_PROVIDER;
  delete env.ELECTRON_RUN_AS_NODE;
  const app = await electron.launch({ args: ["."], env });
  const browser = await chromium.launch();
  const page = await app.firstWindow();
  const browserPage = await browser.newPage();
  try {
    await app.evaluate(({ shell }) => {
      (globalThis as any).openedUrls = [];
      shell.openExternal = async (url: string) => {
        (globalThis as any).openedUrls.push(url);
      };
    });
    const welcome = page.getByRole("dialog", { name: "Welcome to Haarness", exact: true });
    await expect(welcome).toBeVisible({ timeout: 60000 });
    const cloud = welcome.getByRole("button", { name: /Use Haarness Cloud/ });
    // The way in says what it gives. Free credits are named for the official
    // Cloud only (src/renderer/AccountMenu.tsx); this stack is another one.
    await expect(cloud).toContainText("Top models with one Haarness account. No API keys to manage.");
    await page.screenshot({ path: test.info().outputPath("welcome.png") });

    // The message comes first; the welcome comes back to say what can answer it.
    await welcome.getByRole("button", { name: "Close dialog", exact: true }).click();
    const box = page.getByRole("textbox", { name: "Message", exact: true });
    await box.fill("Without tools, reply with exactly FIRST_RUN_OK");
    await page.getByRole("button", { name: "Send message", exact: true }).click();
    await expect(welcome).toBeVisible();

    await page.evaluate(() => {
      (window as any).accountSignInUrl = "";
      window.haarness.onEvent((event) => {
        if (event.kind === "menu" && (event.data as any).action === "account-login")
          (window as any).accountSignInUrl = (event.data as any).url;
      });
    });
    await cloud.click();
    await expect.poll(() => page.evaluate(() => (window as any).accountSignInUrl)).not.toBe("");
    await browserPage.goto(await page.evaluate(() => (window as any).accountSignInUrl));
    if (outbox) {
      const email = `first-run-${Date.now()}@example.com`;
      await browserPage.getByPlaceholder("you@example.com").fill(email);
      await browserPage.getByRole("button", { name: "Continue with email", exact: true }).click();
      await browserPage.getByRole("textbox", { name: "Code from the email" }).fill(await codeFor(email));
    } else {
      await browserPage.getByTestId("google-sign-in").click();
      await browserPage.getByRole("button", { name: "Continue with test account" }).click();
    }
    await browserPage.getByRole("button", { name: "Approve", exact: true }).click();

    // Back in Desktop: signed in, the welcome gone, and the message sent once.
    await expect(welcome).toHaveCount(0, { timeout: 60000 });
    const sent = page.locator(".message.user").filter({ hasText: "FIRST_RUN_OK" });
    await expect(sent).toHaveCount(1, { timeout: 60000 });
    await expect(box).toHaveValue("");
    await expect(page.locator(".message.assistant").filter({ hasText: "FIRST_RUN_OK" })).toBeVisible({
      timeout: 120000,
    });
    await expect(page.getByRole("button", { name: "Stop", exact: true })).toHaveCount(0, { timeout: 120000 });
    await expect(sent).toHaveCount(1);
    await page.screenshot({ path: test.info().outputPath("first-answer.png") });

    if (outbox) {
      // A new account without a plan: Start free trial opens the web's trial
      // entry, where the trial button is in view and has the focus, one press
      // from the card step (not Billing, where it sits below the fold).
      const view = await page.evaluate(() => window.haarness.account({ action: "status" }));
      await page.getByRole("button", { name: view.user?.displayName || "Haarness account", exact: true }).click();
      const account = page.getByRole("dialog", { name: "Haarness account", exact: true });
      const opened = () => app.evaluate(() => (globalThis as any).openedUrls as string[]);
      const before = (await opened()).length;
      await account.getByTestId("start-trial").click();
      await expect.poll(async () => (await opened()).length).toBe(before + 1);
      const entry = new URL((await opened()).at(-1)!);
      expect(entry.pathname).toBe("/app");
      expect(entry.searchParams.get("trial")).toBe("start");
      await browserPage.setViewportSize({ width: 1280, height: 860 });
      await browserPage.goto(entry.href);
      const trial = browserPage.getByTestId("where-trial");
      await expect(trial).toBeFocused();
      await expect(trial).toBeInViewport({ ratio: 1 });
      await browserPage.screenshot({ path: test.info().outputPath("trial-entry.png") });
      await trial.click();
      await browserPage.waitForURL(/\/checkout\/cs_/);
    }
  } finally {
    await browser.close();
    await app.close();
    // Desktop's server outlives the window; stop it before its folder goes.
    stopChatHome(env.HAARNESS_BIN, env);
    await rm(root, { recursive: true, force: true });
  }
});

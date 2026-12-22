import { app, shell } from "electron";
import { spawn, type ChildProcess } from "node:child_process";
import { Haarness, type ServerAuth } from "@haarness/sdk";
import { executable, environment, invoke, connections } from "./runtime";
import type { Connection } from "../shared";
import type { BillingState } from "../billing";
import { loginEvent } from "./login-output";
import { signInSlot } from "./sign-in-slot";

let billingProcess: ChildProcess | undefined;
let billingTimer: ReturnType<typeof setTimeout> | undefined;
let billingGeneration = 0;
let billingSnapshot: BillingState = { loggedIn: false };
export function billingState() { return billingSnapshot; }
export function stopBillingWatch() {
  billingGeneration++;
  clearTimeout(billingTimer);
  billingProcess?.kill();
  billingProcess = undefined;
}
export function startBillingWatch(publish: (state: BillingState) => void) {
  stopBillingWatch();
  const generation = billingGeneration;
  billingSnapshot = { loggedIn: false };
  publish(billingSnapshot);
  const update = (value: BillingState) => {
    if (generation !== billingGeneration) return;
    billingSnapshot = value;
    publish(value);
  };
  const start = async () => {
    try {
      const binary = await executable();
      if (generation !== billingGeneration) return;
      const child = spawn(binary, ["account", "--watch-billing"], {
        env: environment(), stdio: ["ignore", "pipe", "ignore"], windowsHide: true,
      });
      billingProcess = child;
      let buffer = "";
      child.stdout.on("data", data => {
        buffer += String(data);
        if (buffer.length > 128_000) { child.kill(); return; }
        let end: number;
        while ((end = buffer.indexOf("\n")) >= 0) {
          const line = buffer.slice(0, end); buffer = buffer.slice(end + 1);
          try { update(JSON.parse(line) as BillingState); }
          catch { child.kill(); return; }
        }
      });
      child.on("error", () => {}); // close handles both launch failures and exits
      child.once("close", () => {
        if (generation !== billingGeneration) return;
        billingProcess = undefined;
        update({ ...billingSnapshot, error: "Could not update billing. Reconnecting…" });
        billingTimer = setTimeout(() => void start(), 5000);
      });
    } catch {
      if (generation !== billingGeneration) return;
      update({ ...billingSnapshot, error: "Could not load billing. Retrying…" });
      billingTimer = setTimeout(() => void start(), 5000);
    }
  };
  void start();
}

const login = signInSlot<ChildProcess>();
export async function accountRequest(input: {
  action: string;
  [key: string]: unknown;
}) {
  return (await invoke(app.getPath("home"), false, ["account", "--rpc"], input))
    .value as any;
}
export function cancelAccountLogin() {
  login.cancel();
}
export async function accountLogin(
  device: boolean,
  progress: (value: unknown) => void,
) {
  const turn = login.begin();
  const binary = await executable();
  if (!login.live(turn)) throw new Error("Sign-in cancelled. You can try again.");
  return new Promise<void>((resolve, reject) => {
    const child = spawn(
      binary,
      ["login", "--json", "--no-browser", ...(device ? ["--device"] : [])],
      {
        // Settings → Devices in Cloud names the sign-in "Haarness Desktop on …".
        env: { ...environment(), HAARNESS_LOGIN_APP: "desktop" },
        stdio: ["ignore", "pipe", "pipe"],
        windowsHide: true,
      },
    );
    login.hold(child);
    let buffer = "",
      error = "";
    const timer = setTimeout(() => child.kill(), 16 * 60_000);
    child.stderr.on("data", (data) => {
      error = (error + String(data)).slice(-4000);
    });
    child.stdout.on("data", (data) => {
      buffer += String(data);
      if (buffer.length > 128_000) {
        child.kill();
        return;
      }
      let end: number;
      while ((end = buffer.indexOf("\n")) >= 0) {
        const line = buffer.slice(0, end);
        buffer = buffer.slice(end + 1);
        try {
          const event = loginEvent(line);
          if (event?.type === "login") {
            progress({ url: event.url, code: event.code });
            if (!process.env.HAARNESS_DESKTOP_TEST)
              void shell.openExternal(event.url);
          } else if (event?.type === "complete") {
            // Signed in. The command may still spend a few seconds on the
            // usage report that links this install; nothing waits for it, and
            // a new sign-in may start meanwhile.
            login.release(child);
            resolve();
          }
        } catch {
          error = "Could not start sign-in";
          child.kill();
        }
      }
    });
    child.once("error", reject);
    child.once("close", (code) => {
      clearTimeout(timer);
      login.release(child);
      if (code === 0) resolve();
      else reject(new Error(error || "Sign-in cancelled. You can try again."));
    });
  });
}

/** Only main holds tickets. Saved projects contain identifiers, never credentials. */
export async function connectCloud(
  workspace: string,
  expected?: { id?: string; cloudAccount?: string; cloudApiUrl?: string },
): Promise<Connection> {
  const status = await accountRequest({ action: "status" });
  if (!status.loggedIn)
    throw new Error("Sign in to Haarness to open this workspace.");
  if (
    expected?.cloudAccount &&
    (expected.cloudAccount !== status.selectedAccountId ||
      expected.cloudApiUrl !== status.apiUrl)
  )
    throw new Error("Switch to this workspace’s Haarness account to open it.");
  const metadata = await accountRequest({ action: "workspace", id: workspace });
  const attachAction = "workspace-attach";
  let ticket = await accountRequest({ action: attachAction, id: workspace });
  let pending: Promise<void> | undefined;
  const resolveAuth = async (): Promise<ServerAuth> => {
    if (Date.parse(ticket.expiresAt) < Date.now() + 30_000) {
      pending ??= accountRequest({ action: attachAction, id: workspace })
        .then((value) => {
          ticket = value;
        })
        .finally(() => {
          pending = undefined;
        });
      await pending;
    }
    return { type: "bearer", token: ticket.ticket };
  };
  const url = new URL(ticket.gatewayUrl);
  if (
    url.protocol !== "https:" &&
    !(
      url.protocol === "http:" &&
      ["127.0.0.1", "localhost", "[::1]"].includes(url.hostname)
    )
  )
    throw new Error("Cloud workspaces require HTTPS.");
  // A saved workspace keeps the ID it was saved under (projects opened as
  // Cloud sessions before the rename say `cloud-session:`), so its chats'
  // drafts and layout stay with it.
  const id = expected?.id ?? `cloud:${status.apiUrl}:${status.selectedAccountId}:${metadata.id ?? workspace}`;
  const client = new Haarness({
    baseUrl: url.href,
    resolveAuth,
    timeoutMs: 30_000,
  });
  const info = await client.info();
  // A captured template supplies the default during rolling upgrades of older runtimes.
  if (metadata.agentSnapshot && !info.defaultAgent) info.defaultAgent = "cloud-agent";
  const view: Connection = {
    id,
    label: metadata.title ?? "Cloud workspace",
    workspace: String(info.workspace),
    remote: true,
    trust: false,
    url: url.href,
    cloudWorkspace: metadata.id ?? workspace,
    cloudAccount: status.selectedAccountId,
    cloudApiUrl: status.apiUrl,
    info,
  };
  connections.get(id)?.client.close();
  // Event streams, notifications and file reads use the ticket too.
  connections.set(id, { view, client, url: url.href, auth: { type: "none" }, resolveAuth });
  return view;
}

/** After a sign-out or an account switch: Cloud workspaces and your other
 * computers were reached with the account that just changed. Returns the
 * connections closed. */
export function closeCloudConnections() {
  const closed: string[] = [];
  for (const [id, value] of connections)
    if (value.view.cloudWorkspace || value.view.remoteHost) {
      value.client.close();
      connections.delete(id);
      closed.push(id);
    }
  return closed;
}

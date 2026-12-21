import { accountRequest, accountLogin, cancelAccountLogin, connectCloud, closeCloudConnections, billingState, startBillingWatch, stopBillingWatch } from "./account";
import { createReviewStorage, type ReviewRequest } from "../review-drafts";
import { browserLinkDestination } from "../browser-settings";
import { browserData, removeBrowserData, saveBrowserDownload } from "./browser-data";
import { createBrowserHost } from "./browser-host";
import { chromeSetup, revealChromeExtension, setupChromeOnLaunch } from "./chrome-setup";
import { desktopLog, exportLogs, logLevel } from "./logs";
import { createUpdater, type Updater } from "./updater";
import {
  detectInstall,
  freeSpace,
  launchInstall,
  macTeam,
  openInstaller,
  removeLeftovers,
  stageAppImage,
  stageMacApp,
  stageWindowsSetup,
  windowsPublisher,
} from "./update-install";
import type { UpdateState } from "../updates";
import { createAttachmentDraftStorage } from "./attachment-drafts";
import { createSideChatStorage } from "./side-chat-storage";
import { defaultScreenshotFolder, screenshotThumbnails } from "./screenshot-folder";
import { listScreenshots, readListedScreenshots, type FileIdentity } from "./screenshot-files";
import { createScreenshotIntents, createScreenshotListings, displayFolder, inputKind } from "../screenshots";
import { terminalSockets } from "./terminal-sockets";
import {
  eventIdleMs,
  RELAY_RESUME_FOR_MS,
  relayResumeAfterMs,
  onlineAgain,
  retryWaits,
  TERMINAL_PING_EVERY_MS,
  terminalPingTimeoutMs,
} from "./connection-health";
import { terminalAnswers } from "./terminal-answers";
import { translate } from "../localization";
import { globalAccelerator, globalShortcutError, type GlobalShortcut } from "../global-shortcut";
import { matchesShortcut, shortcutLabel } from "../renderer/search";
import { clearsTerminal } from "../renderer/terminal-keys";
import { cancelled, errorText, failureDetail, failureMessage } from "../renderer/error-text";
/** Native dialogs speak the language chosen in Settings, like the menus do. */
const say = (key: string) => translate(data().preferences.language, key);
import { ApiError, authorizationHeaders, type ServerAuth } from "@haarness/sdk";
import { onceMoreForUnknownSender } from "./unknown-sender";
import { alreadyCompacting, cutOnTheWay, DID_NOT_COME_BACK, withDeadline } from "./api-deadlines";
import { browseRemote, openRemote, remoteLocationId, responseFailure } from "./remote-projects";
import { connectHost, createRelay, hostBrowse, hostCatalog, hostServerId } from "./remote-hosts";
import { withThreadKinds } from "../thread-kinds";
import {
  app,
  BrowserWindow,
  ipcMain,
  dialog,
  shell,
  clipboard,
  Menu,
  Notification,
  powerMonitor,
  nativeTheme,
  nativeImage,
  globalShortcut,
  net,
  systemPreferences,
  type BaseWindow,
} from "electron";
import { readFile, writeFile, realpath, stat } from "node:fs/promises";
import { homedir } from "node:os";
import { join, resolve, basename, sep, isAbsolute } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { randomUUID } from "node:crypto";
import {
  Haarness,
  attachments,
  type PtyConnection,
  type JsonValue,
  type WorkspaceListResponse,
  type WorkspaceOperationResponse,
} from "@haarness/sdk";
import { z } from "zod";
import type { CompactionCut, Connection, DesktopEvent, Recent, NotificationTarget } from "../shared";
import { themeColors } from "../themes";
import { serverKey } from "../servers";
import {
  mergeProjectCatalog,
  projectKey,
  rememberConnected,
  waitBriefly,
} from "../projects";
import {
  connectLocal,
  establish,
  connection,
  connectionAuth,
  connectionClient,
  connections,
  invoke,
  command,
  commands,
  stopCommand,
  onUpgradePending,
} from "./runtime";
import { serverIdle, upgradeCheckMs, upgradeWatcher } from "./server-upgrade";
import {
  load,
  data,
  persist,
  written,
  preferences,
  serverAuth,
  saveServerAuth,
} from "./store";
import { bounded, external, request } from "./validation";
import { fetchRemoteImage } from "./remote-image";
import { createVoiceInput, launchVoice } from "./voice";
import { createProjectQueue } from "./project-queue";
import { createUiSession } from "./ui-session";
import { createNotifications, notificationPlace } from "./notifications";
import { contextMenuItems, systemSpellings, terminalMenuItems } from "./context-menu";
import { chatHomeFolder, chatHomePath, isChatHome } from "./chat-home";
import { quietClosedSocketReads } from "./closed-socket-read";
import { removalSurvivesFailedStart } from "./unlinked-worktree";
import { cliCacheFolder, daemonRunning } from "./daemon-record";

// A connection that went away never interrupts with Electron's error dialog
// (see closed-socket-read.ts); any other uncaught error still shows it.
quietClosedSocketReads(process, (error) =>
  console.warn(
    "Haarness ignored a read that reached a connection already closed; nothing was lost, and later ones are not logged.\n" +
      error.stack,
  ),
);
if (process.env.HAARNESS_DESKTOP_DATA)
  app.setPath("userData", resolve(process.env.HAARNESS_DESKTOP_DATA));
app.setName("Haarness");
// Playwright's loader for an unpackaged app appends --password-store=basic,
// over any store on the command line, and the store refuses plain text for
// remote-server credentials. A Linux test session that brings its own
// unlocked keyring (scripts/linux-desktop-session.sh) names that store here.
if (
  process.platform === "linux" &&
  process.env.HAARNESS_DESKTOP_TEST === "1" &&
  process.env.HAARNESS_DESKTOP_PASSWORD_STORE
)
  app.commandLine.appendSwitch("password-store", process.env.HAARNESS_DESKTOP_PASSWORD_STORE);
let initialized = false;
let quitting = false;
// Pending startup work can resume while Electron destroys web contents. Creating
// a renderer after its main loop exits is a native fatal error, not a JS error.
app.on("before-quit", () => {
  quitting = true;
});
app.on("will-quit", () => {
  quitting = true;
});
// The last saves (open browser tabs, the window size) start as the app quits;
// let them reach the disk before the process exits, for two seconds at most.
// The streams end in a setImmediate of before-quit's, which with no window
// open comes in the same call as this: wait for that turn first, so they end
// and what their ending saves is written too.
let saved = false;
app.on("will-quit", (event) => {
  if (saved) return;
  saved = true;
  event.preventDefault();
  void new Promise((resolve) => setImmediate(resolve))
    .then(() =>
      Promise.race([
        written(),
        new Promise((resolve) => setTimeout(resolve, 2000)),
      ]),
    )
    .then(() => {
      // The staged update installs once this process is gone.
      updater?.atExit();
      app.exit();
    });
});
app.on("quit", () => {
  quitting = true;
});
// A development run boots the stock Electron bundle, which brings its own Dock
// icon. Point it at ours so the app looks like itself before it is packaged;
// a packaged build gets the icon from the bundle instead.
if (!app.isPackaged && process.platform === "darwin")
  app.whenReady().then(() => {
    if (quitting) return;
    const brand = nativeImage.createFromPath(
      resolve(fileURLToPath(new URL(".", import.meta.url)), "../../assets/icon.png"),
    );
    if (!brand.isEmpty()) app.dock?.setIcon(brand);
  });
const here = fileURLToPath(new URL(".", import.meta.url));
let renderer = resolve(here, "../renderer/index.html");
let preload = resolve(here, "../preload/index.cjs");
let uiSession: Awaited<ReturnType<typeof createUiSession>> | undefined;
const windows = new Set<BrowserWindow>();
const subscriptions = new Map<
  string,
  { owner: number; client: Haarness; connection: string }
>();
// Test runs never share usage statistics. Every server and CLI process
// inherits this.
if (process.env.HAARNESS_DESKTOP_TEST === "1" && process.env.HAARNESS_TELEMETRY === undefined)
  process.env.HAARNESS_TELEMETRY = "0";
const commandOwners = new Map<string, number>();
/** Side questions whose answers are still coming, by the id their window gave them. */
const sideQuestions = new Map<string, { owner: number; abort: AbortController }>();
/** Windows whose keyboard is in the side chat, where ⌘W closes its thread in front. */
const sideChatKeyboard = new Set<number>();
/** Windows whose keyboard is in a terminal, where ⌘K clears it on macOS. */
const terminalKeyboard = new Set<number>();
/** When each window last reloaded a page that stopped; one that stops again sooner asks. */
const pageReloads = new Map<number, number>();
const PAGE_RELOAD_EVERY_MS = 60_000;
const terminals = terminalSockets<PtyConnection>();
/** Connections waiting to try again; a wake ends their wait. */
const retries = retryWaits();
/** A terminal socket that no longer reaches its server closes, and its view
 * connects again from its cursor; a healthy one answers and is left alone. */
function checkTerminals() {
  for (const socket of terminals.all()) void socket.ping(terminalPingTimeoutMs());
}
/** The machine woke or its network came back: what waits to reconnect tries
 * now, and terminals say whether they still reach their server. */
function wakeConnections() {
  retries.wake();
  checkTerminals();
}
/** The computer woke: a stream that looks open may have died meanwhile, so
 * the one behind each project's notifications follows again from its last
 * event at once (a healthy one is only asked again), and terminals say
 * whether they still reach their server. */
function wakeFromSleep() {
  for (const watch of notificationWatches.values()) watch.restart();
  wakeConnections();
}
/** One window answers each terminal's programs (see terminalAnswers). */
const answerers = terminalAnswers();
// End-to-end tests end terminal sockets as a server or network outage does,
// and keep the outage going by refusing new ones while
// `haarnessTerminalOutage` is set.
if (process.env.HAARNESS_DESKTOP_TEST === "1")
  Object.assign(globalThis, {
    haarnessTerminalSockets: terminals,
    haarnessTerminalOutage: false,
    haarnessTerminalKeyboard: terminalKeyboard,
  });
const terminalOutage = () =>
  process.env.HAARNESS_DESKTOP_TEST === "1" &&
  (globalThis as { haarnessTerminalOutage?: boolean }).haarnessTerminalOutage === true;
/** Whether a terminal socket still takes input. The SDK keeps its WebSocket
 * to itself; while that cannot be read, the socket counts as open. */
function socketOpen(socket: PtyConnection) {
  const state = (socket as unknown as { socket?: { readyState?: number } }).socket?.readyState;
  return state === undefined || state === 1;
}
const projectTransaction = createProjectQueue();
/** Each window's last screenshot listing; the renderer picks by place in it. */
const screenshotListings = createScreenshotListings<{ path: string; identity: FileIdentity }>();
/** Each window's presses and Attach menu: the screenshots folder is listed for that menu's choice. */
const screenshotIntents = createScreenshotIntents();
const worktreeOperations = new Set<string>();
/** Desktop's native macOS helper: dictation, and spellings for the right-click menu. */
const nativeHelper = app.isPackaged
  ? join(process.resourcesPath, "bin/haarness-voice")
  : resolve(here, "../../resources/haarness-voice");
const voice = createVoiceInput((locale) =>
  launchVoice(
    process.env.HAARNESS_DESKTOP_TEST === "1" &&
      process.env.HAARNESS_VOICE_TEST_HELPER
      ? process.env.HAARNESS_VOICE_TEST_HELPER
      : nativeHelper,
    locale,
  ),
);
const spellings = systemSpellings(process.platform === "darwin" ? nativeHelper : undefined);
// Windows and Linux start the app with a clicked haarness:// link as an
// argument (macOS sends open-url instead); hold it until a window can open it.
let pendingLink: string | undefined =
  process.platform === "darwin"
    ? undefined
    : process.argv.find((arg) => arg.startsWith("haarness://"));
/** Desktop updates (see updater.ts); undefined until the app is ready. */
let updater: Updater | undefined;
const updatesOff: UpdateState = { method: "off", status: "idle", checking: false };
/** Settles once the updater exists, so a window's first look at updates is
 * what they are rather than "off" for a moment. */
let updaterMade: Promise<unknown> = Promise.resolve();
const send = (win: BrowserWindow, event: DesktopEvent) => {
  if (!win.isDestroyed()) win.webContents.send("haarness:event", event);
};
const browserHost = createBrowserHost(send);
const broadcast = (event: DesktopEvent) =>
  windows.forEach((win) => send(win, event));
/** One change of remote access at a time, so two windows' clicks cannot
 * start two connectors. */
let accessQueue: Promise<unknown> = Promise.resolve();
/**
 * Remote access: whether this whole computer can be reached from Haarness
 * Cloud (the title bar's control). The chat home routes Cloud's requests to
 * every project, so this computer is reached even with no project open. A
 * change, and what starting Desktop restores, reaches every window.
 */
/** Turn remote access back on as Desktop starts, if it was on. A computer
 * that starts before its network is up gets more tries, a minute apart. */
function restoreRemoteAccess(attempt = 1) {
  void remoteAccess("restore").catch((error) => {
    console.warn("Haarness remote access: could not restore: " + String(error));
    if (attempt < 10) setTimeout(() => restoreRemoteAccess(attempt + 1), 60_000);
  });
}
function remoteAccess(change?: "on" | "off" | "restore", check?: boolean) {
  if (!change) return chatHomeFolder().then((chatHome) => accountRequest({ action: "remote-access", check: !!check, chatHome }));
  const next = accessQueue.then(async () => {
    const access = await accountRequest({ action: "remote-access", change, chatHome: await chatHomeFolder() });
    broadcast({ kind: "menu", data: { action: "remote-access", access } });
    return access;
  });
  accessQueue = next.catch(() => {});
  return next;
}
const notificationReady = new Set<number>();
const notificationPending = new Map<number, NotificationTarget>();
const notifications = createNotifications({
  enabled: () => data().preferences.notifications && Notification.isSupported(),
  policy: () => data().preferences,
  focused: () =>
    [...windows].some((win) => !win.isDestroyed() && win.isFocused()),
  create: (options) => new Notification(options),
  translate: say,
  open: (target, owner) => {
    const win =
      [...windows].find((win) => win.id === owner) ??
      [...windows][0] ??
      createWindow();
    if (!win || quitting) return;
    if (win.isMinimized()) win.restore();
    win.show();
    // An explicit notification click should activate a background macOS app,
    // not only focus its window within that app.
    if (process.platform === "darwin") app.focus({ steal: true });
    win.focus();
    notificationPending.set(win.id, target);
    if (notificationReady.has(win.id))
      send(win, { kind: "notification-open", data: target });
  },
});
// Independent of renderer/sidebar subscriptions, so collapsing a project or
// reloading/closing the macOS window does not lose a running task's alert.
const notificationWatches = new Map<
  string,
  {
    client: Haarness;
    endpoint: string;
    auth: string;
    owner: number;
    stop: () => void;
    /** Follows again from the last event, at once and with the backoff from
     * the start: after a wake, an open stream may be one that died. */
    restart: () => void;
  }
>();
function watchNotifications(id: string, owner: number) {
  const item = connection(id);
  const previous = notificationWatches.get(id);
  const auth = JSON.stringify(item.auth);
  if (previous?.endpoint === item.url && previous.auth === auth) {
    previous.owner = owner;
    return;
  }
  previous?.stop();
  const client = connectionClient(item);
  let stopped = false;
  let waiting: (() => void) | undefined;
  // Each listen is an attempt of its own; a newer one ends the older.
  let attempt = new AbortController();
  let attempts = 0;
  const watch = {
    client,
    endpoint: item.url,
    auth,
    owner,
    stop() {
      stopped = true;
      waiting?.();
      attempt.abort();
      client.close();
    },
    restart() {
      if (stopped) return;
      waiting?.();
      waiting = undefined;
      retry = 0;
      void listen();
    },
  };
  notificationWatches.set(id, watch);
  let cursor = item.view.info.eventCursor ?? 0;
  let instance = item.view.info.serverInstanceId;
  let retry = 0;
  async function listen() {
    const mine = ++attempts;
    attempt.abort();
    attempt = new AbortController();
    const signal = attempt.signal;
    const current = () => !stopped && mine === attempts;
    try {
      const info = await client.info({ signal });
      if (info.serverInstanceId !== instance) {
        instance = info.serverInstanceId;
        cursor = info.eventCursor ?? 0;
      }
      for await (const event of client.events({
        after: cursor,
        reconnect: true,
        idleTimeoutMs: eventIdleMs(),
        signal,
      })) {
        if (!current()) return;
        if (!("eventId" in event)) {
          const info = await client.info({ signal });
          instance = info.serverInstanceId;
          cursor = info.eventCursor ?? 0;
          break;
        }
        cursor = event.eventId;
        retry = 0;
        const view = connections.get(id)?.view ?? item.view;
        void notifications
          .receive(
            id,
            notificationPlace(projectLabel(view), view, data().servers),
            watch.owner,
            event,
            (thread) => client.getThread(thread),
          )
          .catch(() => {});
      }
    } catch (error) {
      // Retry without disturbing the user's foreground connection; but
      // another computer that refuses the account (signed out, no longer
      // shared) is not asked again until it is opened again.
      if (
        item.view.remoteHost &&
        error instanceof ApiError &&
        [401, 403, 404].includes(error.status)
      ) {
        if (notificationWatches.get(id) === watch) notificationWatches.delete(id);
        watch.stop();
        return;
      }
    }
    // The network coming back ends this wait, and a wake starts over (see
    // wakeConnections).
    if (current())
      waiting = retries.wait(
        () => void listen(),
        Math.min(30000, 1000 * 2 ** Math.min(retry++, 5)),
      );
  }
  void listen();
}
/** The name the sidebar shows for a project: its name from Edit project,
 * else the catalog's. Read when a notification goes out, so a rename since
 * the project was opened is already in it. */
function projectLabel(view: Connection) {
  const presentation = data().values["project-presentation:v1"] as
    | { projects?: Record<string, { name?: unknown } | undefined> }
    | undefined;
  if (view.chatHome) return say("This computer");
  const name = presentation?.projects?.[projectKey(view)]?.name;
  return typeof name === "string" && name.trim()
    ? name.trim()
    : (view.project?.name ?? view.label);
}
function forgetNotifications(id: string) {
  notificationWatches.get(id)?.stop();
  notificationWatches.delete(id);
  notifications.forget(id);
}
/** Projects moving to this build's server right now: their requests wait
 * for the move rather than reach the server that is stopping. */
const handovers = new Map<string, Promise<unknown>>();
/** Projects on this computer still served by an earlier build's server,
 * which had work under way when they opened (see `server-upgrade.ts`): each
 * moves to this build's server once that work is done. Windows showing one
 * follow, as they follow a server that restarted. */
const serverUpgrades = upgradeWatcher({
  pending: (id) => {
    const item = connections.get(id);
    return item &&
      !item.view.remote &&
      item.view.upgradePending &&
      data().recent.some((saved) => saved.id === id)
      ? item.client
      : undefined;
  },
  idle: serverIdle,
  replace: (id) => {
    const move = projectTransaction(id, async () => {
      const before = connections.get(id)?.view;
      if (!before || before.remote || !before.upgradePending) return;
      const view = await connectLocal(before.workspace, before.trust);
      // What opening the project added to its view stays with it.
      if (before.chatHome) view.chatHome = true;
      if (before.askedFolder) view.askedFolder = before.askedFolder;
      if (before.project) view.project = before.project;
      if (before.checkout) view.checkout = before.checkout;
      if (view.upgradePending) return;
      console.info(`Haarness: ${before.workspace} now runs on this build's server`);
      const watch = notificationWatches.get(id);
      if (watch) watchNotifications(id, watch.owner);
    });
    const settled = move.catch(() => {});
    handovers.set(id, settled);
    void settled.then(() => {
      if (handovers.get(id) === settled) handovers.delete(id);
    });
    return move;
  },
  every: upgradeCheckMs(),
  log: (message) => console.info(message),
});
onUpgradePending((id) => serverUpgrades.watch(id));
/** Ends the event streams windows hold for a connection that closed. */
function closeSubscriptions(connection: string) {
  for (const [key, item] of subscriptions)
    if (item.connection === connection) {
      subscriptions.delete(key);
      item.client.close();
    }
}
/** The server each window shows. Another computer is reached through Haarness
 * Cloud only while a window shows it: its projects' notification watches stop
 * when none does, and start again when one of its projects connects. */
const shownServers = new Map<number, string>();
function quietOtherComputers() {
  const shown = new Set(shownServers.values());
  for (const id of [...notificationWatches.keys()]) {
    const view = connections.get(id)?.view;
    if (view?.remoteHost && !shown.has(serverKey(view))) {
      notificationWatches.get(id)?.stop();
      notificationWatches.delete(id);
    }
  }
}
/** After a sign-out or an account switch: Cloud workspaces and your other
 * computers were reached with the account that changed. Returns the projects
 * that closed. */
function closeCloud() {
  const closed = closeCloudConnections();
  for (const id of closed) {
    forgetNotifications(id);
    closeSubscriptions(id);
  }
  return closed;
}
/** Your other computers are reached through Haarness Cloud with the
 * account's sign-in, which only main holds. */
const relay = createRelay((rejected) =>
  accountRequest({ action: "remote-auth", ...(rejected ? { rejected } : {}) }),
);
/** Keeps another computer in the server list once it is opened, under the
 * name the account gives it now. */
function saveHostServer(host: string, label?: string) {
  const id = hostServerId(host);
  const saved = data().servers.find((item) => item.id === id);
  if (saved) {
    if (label) saved.label = label;
  } else data().servers.push({ id, label: label || say("Remote"), host });
}
let projectCatalog: Promise<Recent[]> | undefined;
/** How long an opening waits for the project catalog (see `waitBriefly`). */
const CATALOG_WAIT_MS = 2000;
async function refreshProjects(): Promise<Recent[]> {
  if (projectCatalog) return projectCatalog;
  projectCatalog = (async () => {
    // The chat home is not a project: the catalog never registers it.
    const local = data().recent.filter(
      (item) => !item.remote && !item.chatHome,
    );
    let directory: Recent | undefined;
    for (const item of local) {
      if (
        await stat(item.workspace)
          .then((value) => value.isDirectory())
          .catch(() => false)
      ) {
        directory = item;
        break;
      }
    }
    if (!directory) return data().recent;
    const result = await invoke(directory.workspace, false, ["desktop"], {
      action: "projects",
      directories: local.map((item) => item.workspace),
    });
    const recent = mergeProjectCatalog(
      data().recent,
      result.value as WorkspaceListResponse,
    );
    if (JSON.stringify(recent) !== JSON.stringify(data().recent)) {
      data().recent = recent;
      for (const item of recent) {
        const current = connections.get(item.id);
        if (current)
          Object.assign(current.view, {
            project: item.project,
            checkout: item.checkout,
          });
      }
      await persist();
      broadcast({ kind: "projects", data: recent });
    }
    return data().recent;
  })().finally(() => {
    projectCatalog = undefined;
  });
  return projectCatalog;
}
function source(url: string) {
  return (
    url === pathToFileURL(renderer).href ||
    (!!process.env.ELECTRON_RENDERER_URL &&
      new URL(url).origin === new URL(process.env.ELECTRON_RENDERER_URL).origin)
  );
}
function handle(
  name: string,
  fn: (win: BrowserWindow, ...args: never[]) => unknown,
) {
  ipcMain.handle("haarness:" + name, async (event, ...args) => {
    try {
      const win = BrowserWindow.fromWebContents(event.sender);
      if (
        !win ||
        !windows.has(win) ||
        event.senderFrame !== event.sender.mainFrame ||
        !source(event.senderFrame.url)
      )
        throw new Error("Untrusted desktop request");
      bounded(args);
      return { ok: true, value: await fn(win, ...(args as never[])) };
    } catch (error) {
      // A project's calls name its connection first; one of another
      // computer's went through Cloud's relay.
      const id = name === "api" ? (args[0] as { connection?: unknown } | undefined)?.connection : args[0];
      const relayed = typeof id === "string" && !!connections.get(id)?.view.remoteHost;
      let message = failureMessage(error, { relay: relayed });
      // The window gets plain words; what they stand in for is logged here.
      let detail = !cancelled(error) && errorText(message).known ? failureDetail(error) : "";
      for (const { auth } of connections.values()) {
        const secret =
          auth.type === "bearer"
            ? auth.token
            : auth.type === "basic"
              ? auth.password
              : "";
        if (secret) {
          message = message.replaceAll(secret, "[redacted]");
          detail = detail.replaceAll(secret, "[redacted]");
        }
      }
      for (const secret of relay.secrets()) {
        message = message.replaceAll(secret, "[redacted]");
        detail = detail.replaceAll(secret, "[redacted]");
      }
      if (detail) console.warn(`Haarness: ${name} failed: ${detail}`);
      return { ok: false, error: message.slice(0, 8000) };
    }
  });
}
// Checkout management must quiesce the idle daemon that the sidebar opens.
// Hold the same per-location queue as connects, so a reconnect cannot acquire
// the workspace lease while reset/removal is in progress.
async function manageWorktree(owner: string, method: string, args: unknown[]) {
  if (
    !args[1] ||
    typeof args[1] !== "object" ||
    (args[1] as { confirm?: unknown }).confirm !== true
  )
    throw new Error("Confirm the worktree operation before proceeding.");
  const root = connection(owner);
  if (root.view.remote)
    throw new Error("Manage worktrees from a local project.");
  const workspace = await root.client.getWorkspace(String(args[0]));
  if (!workspace.managed || workspace.kind !== "git_worktree")
    throw new Error("Only managed worktrees can be reset or removed.");
  const id = "local:" + workspace.path;
  if (owner === id)
    throw new Error("Manage this worktree from the project's root folder.");
  return projectTransaction(id, async () => {
    worktreeOperations.add(id);
    try {
      if (workspace.exists) {
        const saved = data().recent.find((item) => item.id === id);
        await connectLocal(workspace.path, saved?.trust ?? root.view.trust).catch(
          (error) => {
            if (!removalSurvivesFailedStart(method, error)) throw error;
          },
        );
      }
      const cached = connections.get(id);
      const target =
        !workspace.exists &&
        cached &&
        !(await cached.client.health({ timeoutMs: 1000 }).then(
          () => true,
          () => false,
        ))
          ? undefined
          : cached;
      if (target) {
        // Fail closed if activity cannot be read. Reset/removal never closes
        // an interactive terminal or answers a pending approval on the user's behalf.
        const [turns, ptys, workflows, permissions, questions] =
          await Promise.all([
            target.client.activeTurns(),
            target.client.listPtys(),
            target.client.listWorkflowRuns(),
            target.client.listPermissions(),
            target.client.listQuestions(),
          ]);
        if (
          turns.length ||
          permissions.length ||
          questions.length ||
          ptys.some((item) => item.status === "running") ||
          workflows.some(
            (item) => item.status === "running" || item.status === "paused",
          )
        )
          throw new Error(
            "Finish this worktree's active tasks and close its terminals before resetting or removing it.",
          );
        await target.client.shutdownServer();
        connections.delete(id);
        target.client.close();
      }
      const operation = (
        root.client as unknown as Record<
          string,
          (...args: unknown[]) => Promise<WorkspaceOperationResponse>
        >
      )[method];
      const deadline = Date.now() + 5000;
      let result: WorkspaceOperationResponse;
      for (;;) {
        try {
          result = await operation.apply(root.client, args);
          break;
        } catch (error) {
          // The listener closes just before the process drops its lease.
          if (
            !target ||
            Date.now() >= deadline ||
            !String(error).includes("workspace has an active server")
          )
            throw error;
          await new Promise((resolve) => setTimeout(resolve, 50));
        }
      }
      if (method !== "resetWorkspace") {
        connections.get(id)?.client.close();
        connections.delete(id);
        data().recent = data().recent.filter((item) => item.id !== id);
        await persist();
      }
      return result;
    } finally {
      worktreeOperations.delete(id);
    }
  });
}

const apis = new Set(
  `manageResource info analyticsStats analyticsInsights providers refreshProviders agents commands lspStatus formatterStatus toolCatalog updateLazyTools updateTool projects workspacesList createWorkspace workspaceRefs resolveWorkspaceRef getWorkspace removeWorkspace openWorkspace resetWorkspace cleanupWorkspace listPtys createPty getPty updatePty deletePty workflows workflowSource startWorkflow listWorkflowRuns getWorkflowRun deleteWorkflowRun waitWorkflowRun cancelWorkflowRun pauseWorkflowRun resumeWorkflowRun skills loadSkill plugins pluginAction mcpServers configureMcp reconnectMcp disconnectMcp mcpTools callMcpTool mcpResources mcpResourceTemplates readMcpResource mcpPrompts getMcpPrompt listThreads createThread getThread updateThread exportSessionArchive forkThread listItems listTodos activeTurn interruptThreadTree listBackgroundTasks promoteBackgroundTasks pendingQuestion startTurn executeCommand listShellCommands backgroundShellCommands getShellCommand readShellCommandOutput stopShellCommand queueInput inputQueue changeInputQueue btw compact getGoal setGoal getApprovalMode setApprovalMode getLoop setLoop threadUsage revertThread unrevertThread lastTurnDiff lastTurnReview vcsDiff searchFiles importSessionArchive activeTurns activeShellCommands getTurn interruptTurn waitTurn listPermissions replyPermission listQuestions replyQuestion shutdownServer health openapi listProfiles uploadProfile getProfile deleteProfile downloadProfile listBrowserHosts`.split(
    " ",
  ),
);
function installHandlers() {
  handle("voice", (win, action: unknown, id: unknown, locale: unknown) => {
    const input = z
      .object({
        action: z.enum(["start", "stop", "cancel"]),
        id: z.string().uuid(),
        locale: z.string().max(80).optional(),
      })
      .parse({ action, id, locale });
    if (input.action !== "start") {
      voice.stop(win.id, input.id, input.action === "cancel");
      return;
    }
    if (process.platform !== "darwin")
      throw new Error("Native dictation is currently available on macOS.");
    voice.start(win.id, input.id, input.locale ?? "en-US", (value) =>
      send(win, { kind: "voice", id: input.id, data: value }),
    );
  });
  handle("browserAttach", (win, connection:string, thread:string) => browserHost.attach(win, z.string().max(2048).parse(connection), z.string().max(128).parse(thread)));
  handle("browserAdopt", (win, connection:string, thread:string) => browserHost.adopt(win, z.string().max(2048).parse(connection), z.string().min(1).max(128).parse(thread)));
  handle("browserCommand", (win, connection:string, thread:string, action:unknown) => browserHost.command(win, z.string().max(2048).parse(connection), z.string().max(128).parse(thread), action));
  handle("browserLayout", (win, connection:string, thread:string, raw:unknown) => browserHost.layout(win, connection, thread, z.object({visible:z.boolean(),bounds:z.object({x:z.number().finite(),y:z.number().finite(),width:z.number().finite(),height:z.number().finite()})}).parse(raw)));
  handle("browserSnapshot", (win, connection:string, thread:string) => browserHost.snapshot(win, z.string().max(2048).parse(connection), z.string().max(128).parse(thread)));
  handle("browserPick", (win, connection: string, thread: string, raw: unknown) =>
    browserHost.pick(
      win,
      z.string().max(2048).parse(connection),
      z.string().max(128).parse(thread),
      z.object({ hint: z.string().max(400), accent: z.string().max(64) }).nullable().parse(raw),
    ),
  );
  handle("projects", () => refreshProjects());
  handle(
    "remoteProjects",
    async (_, rawServer: unknown, rawPath: unknown, rawOptions: unknown) => {
      const id = z.string().parse(rawServer);
      const path = z.string().max(16384).optional().parse(rawPath);
      const server = data().servers.find((item) => item.id === id);
      if (!server?.url && !server?.host) throw new Error("Saved remote server was not found");
      const options = z
        .object({
          prefix: z.string().max(4096).optional(),
          hidden: z.boolean().optional(),
          limit: z.number().int().min(1).max(200).optional(),
          after: z.string().max(4096).optional(),
        })
        .strict()
        .optional()
        .parse(rawOptions);
      return {
        listing: server.host
          ? await hostBrowse(relay, server.host, say, { ...options, ...(path ? { path } : {}) })
          : await browseRemote(server.url!, serverAuth(id), path, options),
      };
    },
  );
  handle("remoteCatalog", async (_, rawServer: unknown) => {
    const id = z.string().max(200).parse(rawServer);
    const host = data().servers.find((item) => item.id === id)?.host;
    if (!host) throw new Error("Saved remote server was not found");
    return hostCatalog(relay, host, say);
  });
  handle("notificationHandled", (win, raw: unknown) => {
    const target = z
      .object({ connection: z.string(), thread: z.string() })
      .strict()
      .parse(raw);
    const pending = notificationPending.get(win.id);
    if (
      pending?.connection === target.connection &&
      pending.thread === target.thread
    )
      notificationPending.delete(win.id);
  });
  handle("notificationReady", (win) => {
    notificationReady.add(win.id);
    const target = notificationPending.get(win.id) ?? null;
    return target;
  });
  handle("boot", async (win) => ({
    preferences: data().preferences,
    recent: data().recent,
    servers: data().servers,
    version: app.getVersion(),
    platform: process.platform,
    doubleClick: doubleClickInterval(),
    fullScreen: win.isFullScreen(),
    // Settings shows this computer's own paths under it as ~.
    home: homedir(),
    chatHome: await chatHomePath().then((workspace) => ({
      id: "local:" + workspace,
      workspace,
    })),
    // Made by then in practice; a slow signature read never holds the window up.
    update: await Promise.race([updaterMade, new Promise((resolve) => setTimeout(resolve, 1500))]).then(
      () => updater?.state() ?? updatesOff,
    ),
  }));
  handle("chatHomeRunning", async () =>
    daemonRunning(await chatHomePath(), { home: homedir() }),
  );
  handle("preferences", async (_, input) => {
    // A shortcut another app holds is refused before it is saved, and the
    // one saved before stays registered.
    const shortcut = (input as { globalShortcut?: GlobalShortcut } | undefined)?.globalShortcut;
    const problem = shortcut && globalShortcutError(shortcut.keys, process.platform, say);
    if (problem) throw new Error(problem);
    if (shortcut && !registerShortcut(shortcut)) {
      registerShortcut();
      throw new Error(
        say("Another app or the system already uses {keys}. Choose another shortcut.").replace(
          "{keys}",
          shortcutLabel(shortcut.keys, process.platform),
        ),
      );
    }
    const value = await preferences(input).catch((error) => {
      if (shortcut) registerShortcut();
      throw error;
    });
    menu();
    repaintWindows();
    broadcast({ kind: "menu", data: { action: "preferences", value } });
    updater?.automaticChanged();
    return value;
  });
  // While Settings records a new global shortcut, the current one must not
  // hide the window.
  handle("globalShortcut", (win, action: unknown) => {
    if (action !== "suspend") return resumeShortcut(win.id);
    shortcutSuspendedBy = win.id;
    registerShortcut();
  });
  const attachmentDraftStorage = createAttachmentDraftStorage(join(app.getPath("userData"), "attachment-drafts"));
  const sideChatStorage = createSideChatStorage(join(app.getPath("userData"), "side-chats"));
  handle("attachmentDraft", (_, key: string, value: unknown) => attachmentDraftStorage(key, value));
  handle("sideChats", (_, key: unknown, value: unknown) =>
    value === undefined ? sideChatStorage.get(key) : sideChatStorage.set(key, value),
  );
  const reviewStorage = createReviewStorage(data().values, persist);
  handle("review", async (_, input: ReviewRequest) => {
    bounded(input, 2 * 1024 * 1024);
    const target = z.object({ connection: z.string().min(1).max(200), thread: z.string().uuid() });
    const draft = z.object({ id: z.string().uuid(), text: z.string(), target: target.optional() });
    const scope = z.string().min(1).max(1000);
    const anchor = z.string().min(1).max(4000);
    const request = z.discriminatedUnion("action", [
      z.object({ action: z.literal("load"), scope }),
      z.object({ action: z.literal("save"), scope, anchor, draft }),
      z.object({ action: z.literal("pin"), scope, anchor, draft }),
      z.object({ action: z.literal("remove"), scope, anchor, id: z.string().uuid() }),
      z.object({ action: z.literal("deliver"), scope, anchor, draft, note: z.string(), current: z.string() }),
    ]).parse(input);
    if (request.action === "deliver") {
      const destination = request.draft.target;
      const source = JSON.parse(request.scope) as unknown;
      if (!destination || !Array.isArray(source) || source[0] !== destination.connection
        || (source[1] && source[1] !== destination.thread))
        throw new Error("The review belongs to another project or chat");
      await connection(destination.connection).client.getThread(destination.thread);
    }
    return reviewStorage(request);
  });
  handle("storage", async (_, key: string, value: unknown) => {
    if (
      typeof key !== "string" ||
      key.length > 400 ||
      ["__proto__", "constructor", "prototype"].includes(key)
    )
      throw new Error("Invalid storage key");
    if (value !== undefined) {
      bounded(value, 2 * 1024 * 1024);
      if (value === null) delete data().values[key];
      else data().values[key] = value;
      await persist();
    }
    return data().values[key] ?? null;
  });
  handle("account", async (win, raw: unknown) => {
    const input = z.object({ action: z.enum(["status", "login", "cancel", "logout", "select", "routers", "select-router", "agents", "workspaces", "workspace", "create-workspace", "workspace-start", "workspace-stop", "billing", "billing-state", "usage", "web", "remote-hosts", "remote-access"]), id: z.string().uuid().optional(), name: z.string().max(200).optional(), configuration: z.record(z.string(), z.unknown()).optional(), page: z.enum(["billing", "trial", "topup", "usage", "agents", "workspaces", "workspace-settings"]).optional(), device: z.boolean().optional(), change: z.enum(["on", "off"]).optional(), check: z.boolean().optional() }).strict().parse(raw);
    if (input.action === "billing-state") return billingState();
    if (input.action === "remote-access") return remoteAccess(input.change, input.check);
    if (input.action === "cancel") { cancelAccountLogin(); return null; }
    const closed: string[] = [];
    if (input.action === "login") {
      await accountLogin(!!input.device, value => send(win, { kind: "menu", data: { action: "account-login", ...value as object } }));
    } else if (input.action === "web") {
      const result = await accountRequest(input); await shell.openExternal(external(result.url)); return null;
    } else {
      if (["logout", "select"].includes(input.action)) cancelAccountLogin();
      if (input.action === "logout") closed.push(...closeCloud());
      const result = await accountRequest(input);
      if (!["logout", "select", "select-router"].includes(input.action)) return result;
      if (input.action !== "select-router") closed.push(...closeCloud());
    }
    // Another computer is opened with the account's own sign-in.
    if (input.action !== "select-router") relay.forget();
    await Promise.allSettled([...connections.values()].filter(c => !c.view.remote).map(c => c.client.refreshProviders()));
    startBillingWatch(state => broadcast({ kind: "menu", data: { action: "account-billing", state } }));
    // After a sign-out or account switch, windows showing another computer
    // leave it; `closed` names the projects that closed.
    broadcast({ kind: "menu", data: { action: "account-changed", ...(["logout", "select"].includes(input.action) ? { closed } : {}) } });
    return accountRequest({ action: "status" });
  });
  handle("connect", async (win, raw: unknown) => {
    const input = z
      .object({
        workspace: z.string().optional(),
        cloudWorkspace: z.string().uuid().optional(),
        remoteHost: z.string().uuid().optional(),
        remoteWorkspace: z.string().min(1).max(200).optional(),
        url: z.string().optional(),
        token: z.string().optional(),
        username: z.string().max(1024).optional(),
        password: z.string().max(8192).optional(),
        label: z.string().optional(),
        trust: z.boolean().optional(),
        recent: z.string().optional(),
        /** The folder came from a haarness:// link rather than the user's own choice. */
        deepLink: z.boolean().optional(),
        /** The chat home ("This computer"): its folder is Haarness's own. */
        chatHome: z.literal(true).optional(),
      })
      .strict()
      .parse(raw);
    if (
      input.chatHome &&
      Object.keys(input).some((key) => key !== "chatHome")
    )
      throw new Error("The chat home is opened on its own");
    // Resolving a network path would already reach its host.
    if (
      input.deepLink &&
      (!input.workspace ||
        !isAbsolute(input.workspace) ||
        /^[\\/]{2}/.test(input.workspace) ||
        input.url ||
        input.recent ||
        input.cloudWorkspace ||
        input.remoteHost)
    )
      throw new Error("A link can only open a folder on this computer");
    const recent = input.recent
      ? data().recent.find((item) => item.id === input.recent)
      : undefined;
    if (input.recent && !recent) throw new Error("Saved project was not found");
    const remoteHost = input.remoteHost ?? recent?.remoteHost;
    const cloudWorkspace = input.cloudWorkspace ?? recent?.cloudWorkspace;
    if (!remoteHost && cloudWorkspace) {
      // Opened from the account dialog, a workspace already in the sidebar
      // is the same project, not a second one.
      const saved =
        recent ??
        data().recent.find((item) => !item.remoteHost && item.cloudWorkspace === cloudWorkspace);
      const view = await connectCloud(cloudWorkspace, saved);
      // Removed from the sidebar while it connected: it stays removed.
      const kept = await rememberConnected({
        recent: () => data().recent,
        saved: view,
        requested: input.recent,
        save: async (next) => {
          data().recent = next;
          await persist();
        },
        watch: () => watchNotifications(view.id, win.id),
      });
      return kept ? view : null;
    }
    if (remoteHost) {
      const opened = await connectHost(
        relay,
        {
          host: remoteHost,
          workspace: input.remoteWorkspace ?? recent?.remoteWorkspace,
          path: input.recent ? undefined : input.workspace,
          apiUrl: recent?.cloudApiUrl,
          project: recent?.project,
          checkout: recent?.checkout,
        },
        say,
      );
      const { view } = opened;
      connections.get(view.id)?.client.close();
      connections.set(view.id, { ...opened, auth: { type: "none" } });
      const kept = await rememberConnected({
        recent: () => data().recent,
        saved: {
          id: view.id,
          label: view.label,
          workspace: view.workspace,
          remote: true,
          remoteHost,
          remoteWorkspace: view.remoteWorkspace,
          cloudApiUrl: view.cloudApiUrl,
          // An older Desktop, which knows nothing of other computers, reads
          // this as a Cloud workspace it cannot attach to, never as a folder
          // of its own computer that happens to have the same path.
          cloudWorkspace: remoteHost,
          trust: false,
          ...(view.project ? { project: view.project } : {}),
          ...(view.checkout ? { checkout: view.checkout } : {}),
        },
        requested: input.recent,
        save: async (next) => {
          saveHostServer(remoteHost, input.label);
          data().recent = next;
          await persist();
        },
        watch: () => watchNotifications(view.id, win.id),
      });
      return kept ? view : null;
    }

    let workspace = input.chatHome
      ? await chatHomeFolder()
      : (input.workspace ?? recent?.workspace);
    const url = input.url ?? recent?.url;
    if (!url && !workspace) {
      const result = await dialog.showOpenDialog(win, {
        title: say("Open project"),
        properties: ["openDirectory", "createDirectory"],
      });
      if (result.canceled) return null;
      workspace = result.filePaths[0];
    }
    if (input.deepLink)
      workspace = await realpath(workspace!).catch(() => {
        throw new Error(say("The folder in this link was not found."));
      });
    else if (!url) {
      // A saved chat home whose folder went missing is made again.
      if (recent?.chatHome && (await isChatHome(recent.workspace)))
        workspace = await chatHomeFolder();
      workspace = await realpath(workspace!);
    }
    // Chats without a project live in the chat home. Whichever way it is
    // asked for, it opens as itself: with project configuration off, and
    // never as a project.
    // A folder inside it, such as a chat's own folder, opens This computer
    // on that chat rather than making a project inside the chat home.
    let askedFolder: string | undefined;
    if (!url && !(await isChatHome(workspace!))) {
      const root = await chatHomePath();
      if (workspace!.startsWith(root + sep)) {
        askedFolder = workspace;
        workspace = await chatHomeFolder();
      }
    }
    const home = !url && (await isChatHome(workspace!));
    // A haarness:// link can name any folder. One already in the sidebar
    // opens as it was saved; any other is confirmed first and opens with its
    // project configuration off, so a link can never start a folder's MCP
    // servers, hooks or extensions without the user choosing to trust it.
    let linkTrust: boolean | undefined;
    if (input.deepLink) {
      const saved = data().recent.find(
        (item) => !item.remote && item.id === "local:" + workspace,
      );
      if (saved) linkTrust = saved.trust;
      else {
        const choice = await dialog.showMessageBox(win, {
          type: "question",
          message: say("Open “{folder}” from a link?").replace(
            "{folder}",
            basename(workspace!) || workspace!,
          ),
          detail:
            workspace +
            "\n\n" +
            say(
              "It opens with its project configuration off: MCP servers, hooks and extensions in this folder do not run. To turn them on, open the folder with Open project.",
            ),
          buttons: [say("Open folder"), say("Cancel")],
          defaultId: 1,
          cancelId: 1,
        });
        if (choice.response !== 0) return null;
        linkTrust = false;
      }
    }
    const serverId = url ? remoteLocationId(url) : "";
    const explicitAuth =
      input.password !== undefined ||
      input.username !== undefined ||
      input.token !== undefined;
    let auth: ServerAuth = input.password
      ? {
          type: "basic",
          username: input.username?.trim() || "haarness",
          password: input.password,
        }
      : input.token
        ? { type: "bearer", token: input.token }
        : explicitAuth
          ? { type: "none" }
          : serverAuth(serverId);
    // A local server already opened by this Desktop has private credentials;
    // reuse them on an exact origin match without asking the user to copy them.
    if (
      url &&
      auth.type === "none" &&
      ["localhost", "127.0.0.1", "[::1]"].includes(new URL(url).hostname)
    ) {
      const local = [...connections.values()].find(
        (item) =>
          !item.view.remote && new URL(item.url).origin === new URL(url).origin,
      );
      if (local) auth = local.auth;
    }

    let remoteWorkspace = recent?.remoteWorkspace;
    let existing = recent;
    if (url && input.workspace && !input.recent) {
      const opened = await openRemote(url, auth, input.workspace);
      workspace = opened.path;
      existing = data().recent.find(
        (item) =>
          item.remote &&
          item.workspace === opened.path &&
          serverKey(item) === serverId,
      );
      remoteWorkspace = existing ? existing.remoteWorkspace : opened.id;
    }
    const id = url
      ? remoteLocationId(url, remoteWorkspace)
      : "local:" + workspace;
    if (worktreeOperations.has(id))
      throw new Error("This worktree is being updated. Please retry shortly.");
    return projectTransaction(id, async () => {
      // Resolve saved policy after earlier operations have committed. A sidebar
      // refresh must not undo an explicit setting while a daemon is restarting.
      const current = data().recent.find((item) => item.id === id);
      const server = data().servers.find((item) => item.id === serverId);
      const view = url
        ? await establish(
            workspace ?? "",
            url,
            auth,
            true,
            false,
            undefined,
            false,
            remoteWorkspace,
          )
        : await connectLocal(
            workspace!,
            !home &&
              (linkTrust ??
                input.trust ??
                (input.recent ? current?.trust : undefined) ??
                true),
          );
      if (home) view.chatHome = true;
      if (askedFolder) view.askedFolder = askedFolder;
      const saved: Recent = {
        id: view.id,
        label: view.label,
        workspace: view.workspace,
        remote: view.remote,
        remoteWorkspace: view.remoteWorkspace,
        trust: view.trust,
        project: view.project ?? current?.project,
        checkout: view.checkout ?? current?.checkout,
        ...(url ? { url } : {}),
        ...(home ? { chatHome: true } : {}),
      };
      // A saved project removed from the sidebar while it connected (a row
      // retrying in the background, a notification opening its chat), or
      // while its folder was looked up afterwards, stays removed: nothing of
      // it is saved or watched again.
      const kept = await rememberConnected({
        recent: () => data().recent,
        saved,
        requested: input.recent,
        save: async (next) => {
          if (url) {
            saveServerAuth(serverId, auth);
            const savedServer = {
              id: serverId,
              url: new URL(url).origin,
              label:
                input.label?.trim() || server?.label || new URL(url).hostname,
            };
            const serverIndex = data().servers.findIndex(
              (item) => item.id === serverId,
            );
            if (serverIndex >= 0) data().servers[serverIndex] = savedServer;
            else data().servers.push(savedServer);
          }
          data().recent = next;
          await persist();
        },
        after: view.remote || home
          ? undefined
          : async () => {
              // The catalog only names the folder's project and checkout for
              // the sidebar. The opening waits a moment for it, then goes on
              // without it rather than failing: a late catalog still reaches
              // the windows as a "projects" event.
              await waitBriefly(
                (async () => {
                  await refreshProjects();
                  if (!data().recent.find((item) => item.id === view.id)?.project)
                    await refreshProjects();
                })(),
                CATALOG_WAIT_MS,
              );
              const annotated = data().recent.find(
                (item) => item.id === view.id,
              );
              if (annotated)
                Object.assign(view, {
                  project: annotated.project,
                  checkout: annotated.checkout,
                });
            },
        watch: () => watchNotifications(view.id, win.id),
      });
      return kept ? view : null;
    });
  });
  handle("forget", async (_, id: string) => {
    const removedLocal: string[] = [];
    for (const item of data().recent)
      if (item.id === id || projectKey(item) === id) {
        forgetNotifications(item.id);
        browserHost.disconnect(item.id);
        void sideChatStorage.drop(item.id + ":").catch(() => {});
        if (!item.remote && !item.chatHome) removedLocal.push(item.workspace);
      }
    data().recent = data().recent.filter(
      (item) => item.id !== id && projectKey(item) !== id,
    );
    await persist();
    broadcast({ kind: "projects", data: data().recent });
    // Hide removed local projects from Remote Control so phones and web stay
    // aligned with Desktop until the project is explicitly reopened.
    if (removedLocal.length > 0) {
      await invoke(homedir(), false, ["desktop"], {
        action: "forget",
        directories: removedLocal,
      }).catch(() => {});
    }
  });
  handle("server", async (win, raw: unknown) => {
    const input = z
      .object({
        id: z.string(),
        action: z.enum(["rename", "remove", "host", "shown"]),
        label: z.string().trim().min(1).max(200).optional(),
      })
      .strict()
      .parse(raw);
    if (input.action === "shown") {
      shownServers.set(win.id, input.id);
      quietOtherComputers();
      return data().servers;
    }
    if (input.action === "host") {
      saveHostServer(z.string().uuid().parse(input.id), input.label);
      await persist();
      return data().servers;
    }
    return projectTransaction(input.id, async () => {
      const server = data().servers.find((item) => item.id === input.id);
      if (!server) throw new Error("Saved server was not found");
      if (input.action === "rename") {
        if (!input.label) throw new Error("Enter a server name");
        server.label = input.label;
      } else {
        for (const item of data().recent)
          if (serverKey(item) === input.id) forgetNotifications(item.id);
        data().servers = data().servers.filter((item) => item.id !== input.id);
        data().recent = data().recent.filter(
          (item) => serverKey(item) !== input.id,
        );
        delete data().credentials[input.id];
      }
      await persist();
      broadcast({ kind: "projects", data: data().recent });
      return data().servers;
    });
  });
  handle("api", async (_, raw) => {
    const input = request.parse(raw);
    if (!apis.has(input.method)) throw new Error("Unsupported API operation");
    if (worktreeOperations.has(input.connection))
      throw new Error("This worktree is being updated. Please retry shortly.");
    if (
      ["resetWorkspace", "removeWorkspace", "cleanupWorkspace"].includes(
        input.method,
      )
    )
      return manageWorktree(input.connection, input.method, input.args);
    await handovers.get(input.connection);
    const client = connection(input.connection).client;
    const fn = (client as unknown as Record<string, unknown>)[input.method];
    if (typeof fn !== "function")
      throw new Error("This server operation is not available");
    // A refusal for want of telling who asked is asked once more, on a new connection.
    const args = withDeadline(input.method, input.args);
    const sent = Date.now();
    const result = await onceMoreForUnknownSender(async () => fn.apply(client, args)).catch(
      (error: unknown) => {
        // The server goes on with a compaction whose request a relay or proxy
        // cut: the window waits for it to land, with what to say if it never does.
        const item = connections.get(input.connection);
        const relay = !!item?.view.remoteHost;
        const path = { relayed: relay, version: item?.view.info.version, outForMs: Date.now() - sent };
        if (input.method !== "compact" || !cutOnTheWay(error, path)) throw error;
        // What is said if the summary never lands: another compaction's wait
        // that runs out did not come back; a cut, what cut it.
        const said = alreadyCompacting(error) ? DID_NOT_COME_BACK : failureMessage(error, { relay });
        return { compactionCut: said } satisfies CompactionCut;
      },
    );
    return input.method === "listThreads"
      ? withThreadKinds(result, (id) => client.listItems(id))
      : result;
  });
  handle(
    "files",
    async (_, id: string, action: string, input: Record<string, unknown>) => {
      await handovers.get(id);
      const item = connection(id);
      const spec = (
        {
          list: ["GET", "list"],
          read: ["GET", "content"],
          preview: ["GET", "preview"],
          previewCurrent: ["GET", "preview/current"],
          restore: ["POST", "preview/restore"],
          write: ["PUT", "content"],
          action: ["POST", "action"],
        } as Record<string, string[]>
      )[action];
      if (!spec) throw new Error("Unknown file operation");
      // End-to-end tests hold a read of a path in `haarnessHeldReads` until
      // they let it go, and see the reads done in `haarnessReadLog`.
      const test = process.env.HAARNESS_DESKTOP_TEST === "1" && action === "read";
      if (test) {
        const held = (globalThis as { haarnessHeldReads?: Set<string> }).haarnessHeldReads;
        while (held?.has(String(input.path))) await new Promise((done) => setTimeout(done, 20));
      }
      const url = new URL(item.url + "/v1/files/" + spec[1]);
      // A chat of This computer asks for its own folder's files: the chat
      // goes in the URL for every action, and paths are its folder's.
      const { threadId, ...fields } = input;
      if (threadId !== undefined) url.searchParams.set("threadId", z.string().min(1).max(200).parse(threadId));
      input = fields;
      if (spec[0] === "GET")
        for (const [key, value] of Object.entries(input))
          url.searchParams.set(key, String(value));
      const response = await (item.fetch ?? fetch)(url, {
        method: spec[0],
        headers: {
          ...authorizationHeaders(await connectionAuth(item)),
          "Content-Type": "application/json",
        },
        body: spec[0] === "GET" ? undefined : JSON.stringify(input),
        signal: AbortSignal.timeout(30000),
        redirect: "error",
      });
      if (test) (globalThis as { haarnessReadLog?: string[] }).haarnessReadLog?.push(String(input.path));
      if (!response.ok) throw await responseFailure(response);
      return response.json();
    },
  );
  handle("native", async (_, id: string, input: Record<string, unknown>) => {
    const item = connection(id);
    if (item.view.remote) {
      if (
        input.action === "asset" &&
        ["agent", "command", "skill"].includes(String(input.kind))
      )
        return item.client.manageResource("assets", {
          ...(input.input as Record<string, JsonValue>),
          kind: String(input.kind),
        });
      throw new Error("Open a local project to manage this installation.");
    }
    return (
      await invoke(item.view.workspace, item.view.trust, ["desktop"], input)
    ).value;
  });
  handle("command", async (win, id: string, args: string[], task: string) => {
    z.string().uuid().parse(task);
    if (commandOwners.has(task))
      throw new Error("This operation is already running");
    commandOwners.set(task, win.id);
    try {
      return await command(id, args, task, (event) => send(win, event));
    } finally {
      commandOwners.delete(task);
    }
  });
  handle("cancel", (win, id: string) => {
    const child = commands.get(id);
    if (child && commandOwners.get(id) === win.id) stopCommand(child);
    const side = sideQuestions.get(id);
    if (side?.owner === win.id) side.abort.abort();
  });
  handle("sideChatFocus", (win, focused: unknown) => {
    if (focused === true) sideChatKeyboard.add(win.id);
    else sideChatKeyboard.delete(win.id);
  });
  handle("terminalFocus", (win, focused: unknown) => {
    if (focused === true) terminalKeyboard.add(win.id);
    else terminalKeyboard.delete(win.id);
  });
  // A side question's answer arrives as "btw" events with the id the window
  // chose, and the call answers with the last of them (done or error), so the
  // window never depends on an event outrunning the reply. Cancelling that id
  // ends the request, which stops the provider. A server from before streamed
  // side questions answers in one piece.
  handle("btw", async (win, id: string, thread: string, raw: unknown, stream: string) => {
    z.string().uuid().parse(stream);
    z.string().min(1).max(200).parse(thread);
    const body = z
      .object({
        question: z.string().trim().min(1).max(200_000),
        history: z
          .array(z.object({ question: z.string().trim().min(1), answer: z.string().trim().min(1) }).strict())
          .max(100)
          .optional(),
      })
      .strict()
      .parse(raw);
    const item = connection(id);
    if (sideQuestions.has(stream)) throw new Error("This side question is already being answered");
    const abort = new AbortController();
    sideQuestions.set(stream, { owner: win.id, abort });
    try {
      if (!item.view.info.capabilities.includes("btw.stream.v1")) {
        const answer = await item.client.btw(thread, body, { signal: abort.signal, timeoutMs: 310_000 });
        return { type: "done" as const, ...answer };
      }
      for await (const event of item.client.btwStream(thread, body, {
        signal: abort.signal,
        idleTimeoutMs: eventIdleMs(),
      })) {
        if (event.type === "done" || event.type === "error") return event;
        send(win, { kind: "btw", id: stream, data: event });
      }
      return undefined;
    } finally {
      sideQuestions.delete(stream);
    }
  });
  handle("subscribe", (win, id: string, cursor: number) => {
    if (!Number.isSafeInteger(cursor) || cursor < 0)
      throw new Error("Invalid event cursor");
    const item = connection(id);
    const key = randomUUID();
    // The window learns when the stream's response arrived ("opened"): only
    // a stream that stays open from then counts as working, not one a proxy
    // holds without an answer and then refuses.
    const opened = (response: Response) => {
      if (response.ok && subscriptions.has(key))
        send(win, { kind: "connection", connection: id, id: key, data: "opened" });
      return response;
    };
    const client = connectionClient(item, opened);
    subscriptions.set(key, { owner: win.id, client, connection: id });
    // Cloud ends a stream relayed to another computer when the sign-in it
    // opened with expires, and when that computer's connector renews its own
    // (each about every ten minutes; the computer is back within seconds). A
    // stream that worked for a while follows on from its last event, as if
    // nothing happened, trying for up to 15 s; a computer gone longer is
    // reported. Following on needs the same server: one that started again
    // meanwhile numbers its events afresh, so the window reads it again
    // ("resync") instead of waiting for numbers it already has.
    const relayed = !!item.view.remoteHost;
    void (async () => {
      try {
        let after = cursor;
        let instance: string | undefined;
        let quietUntil = 0;
        let resuming = false;
        for (;;) {
          const started = Date.now();
          let failure: unknown;
          try {
            if (resuming) {
              const info = await item.client.info();
              if (info.serverInstanceId !== (instance ?? item.view.info.serverInstanceId)) break;
            }
            for await (const event of client.events({
              after,
              reconnect: false,
              idleTimeoutMs: eventIdleMs(),
            })) {
              send(win, { kind: "server", connection: id, id: key, data: event });
              if ("eventId" in event) {
                after = event.eventId;
                instance = event.serverInstanceId;
              }
            }
          } catch (error) {
            failure = error;
          }
          if (!relayed || !subscriptions.has(key)) {
            if (failure) throw failure;
            break;
          }
          if (Date.now() - started > relayResumeAfterMs()) quietUntil = Date.now() + RELAY_RESUME_FOR_MS;
          if (Date.now() >= quietUntil) {
            if (failure) throw failure;
            break;
          }
          resuming = true;
          if (Date.now() - started < 1_000) await new Promise((resolve) => setTimeout(resolve, 1_000));
        }
        send(win, {
          kind: "connection",
          connection: id,
          id: key,
          data: "resync",
        });
      } catch (error) {
        if (subscriptions.has(key))
          send(win, {
            kind: "connection",
            connection: id,
            id: key,
            data: error instanceof Error ? error.message : "Connection lost",
          });
      } finally {
        subscriptions.delete(key);
        client.close();
      }
    })();
    return key;
  });
  handle("unsubscribe", (win, id: string) => {
    const item = subscriptions.get(id);
    if (item?.owner === win.id) {
      subscriptions.delete(id);
      item.client.close();
    }
  });
  handle(
    "terminal",
    async (win, id: string, action: string, pty: string, input: unknown) => {
      const key = win.id + ":" + id + ":" + pty;
      if (action === "detach") {
        // Only the view's own socket: a newer view of the terminal keeps its.
        // A socket the view let go of ends without a "closed" event.
        terminals.detach(key, z.string().max(100).parse(input));
        return;
      }
      // "write" is the person at the terminal; "answer" is xterm answering a
      // program's query, which only one window does for a terminal.
      if (action === "write" || action === "answer") {
        const value = z
          .array(z.number().int().min(0).max(255))
          .max(65536)
          .parse(input);
        // False while there is no open socket, so the view keeps the input
        // for the reconnect instead of losing it. A socket the server closed
        // (it drops a reader that fell behind) stays listed until its last
        // output is forwarded, and what is sent on it meanwhile is lost.
        const current = terminals.get(key);
        if (!current || !socketOpen(current.socket)) return false;
        const terminal = id + ":" + pty;
        if (action === "write") answerers.use(terminal, win.id);
        else if (
          !answerers.answers(terminal, win.id, (other) => {
            const socket = terminals.get(other + ":" + terminal)?.socket;
            return !!socket && socketOpen(socket);
          })
        )
          return true;
        current.socket.send(new Uint8Array(value));
        return true;
      }
      if (action !== "connect") throw new Error("Unknown terminal action");
      const request = z
        .object({ cursor: z.number().int().min(0), view: z.string().min(1).max(100) })
        .parse(input);
      terminals.begin(key, request.view);
      if (terminalOutage()) throw new Error("The terminal server cannot be reached");
      const socket = await connection(id).client.connectPty(pty, {
        cursor: request.cursor,
      });
      if (!terminals.accept(key, request.view, win.id, socket))
        throw new Error("Terminal connection replaced");
      answerers.use(id + ":" + pty, win.id);
      const view = request.view;
      void (async () => {
        let failure: string | undefined;
        try {
          for await (const message of socket)
            send(win, {
              kind: "pty",
              connection: id,
              id: pty,
              data:
                message instanceof Uint8Array
                  ? { bytes: Array.from(message), view }
                  : { ...message, view },
            });
        } catch (error) {
          failure = String(error);
        } finally {
          // The server ends a socket whose reader fell behind, and a network
          // or server outage ends it too. Unless the view detached or
          // connected again, tell it, so it reconnects from its cursor.
          if (terminals.ended(key, socket)) {
            send(win, {
              kind: "pty",
              connection: id,
              id: pty,
              data: { type: "closed", view, ...(failure ? { error: failure } : {}) },
            });
          }
        }
      })();
    },
  );
  handle("pick", async (win, kind: string) => {
    if (!["file", "directory"].includes(kind))
      throw new Error("Invalid picker");
    const result = await dialog.showOpenDialog(win, {
      properties:
        kind === "directory"
          ? ["openDirectory", "createDirectory"]
          : ["openFile"],
    });
    return result.canceled ? null : result.filePaths[0];
  });
  handle("attachments", async (win) => {
    const result = await dialog.showOpenDialog(win, {
      title: say("Attach files"),
      properties: ["openFile", "multiSelections"],
      filters: [
        {
          name: say("Media and documents"),
          extensions: [
            "png",
            "jpg",
            "jpeg",
            "webp",
            "gif",
            "heic",
            "heif",
            "bmp",
            "tif",
            "tiff",
            "pdf",
            "mp3",
            "wav",
            "mp4",
            "webm",
            "m4a",
            "ogg",
            "flac",
            "mov",
          ],
        },
      ],
    });
    if (result.canceled) return [];
    const values = await attachments(result.filePaths);
    return values.map((data, i) => ({
      data,
      name: basename(result.filePaths[i]),
    }));
  });
  // The composer's Attach menu opened: a token its Attach screenshots choice lists with.
  handle("screenshotMenu", (win) => screenshotIntents.menu(win.id));
  // The Screenshots dialog: the newest images of the screenshots folder, with
  // thumbnails. The renderer gets names, times and thumbnails, never paths,
  // and attaches by place in this listing.
  handle("screenshots", async (win, raw: unknown) => {
    const input = z
      .object({ choose: z.boolean().optional(), token: z.string().max(100).optional() })
      .strict()
      .parse(raw ?? {});
    let folder: string | undefined;
    if (input.choose) {
      const result = await dialog.showOpenDialog(win, {
        title: say("Choose your screenshots folder"),
        properties: ["openDirectory"],
      });
      if (result.canceled || !result.filePaths[0]) return { canceled: true };
      folder = result.filePaths[0];
      // Linux has no screenshots folder of its own: the picker opens the
      // chosen one next time. Elsewhere it opens the system's folder again.
      if (process.platform === "linux") {
        data().screenshotFolder = folder;
        await persist();
      }
    } else {
      // The person chose Attach screenshots in the Attach menu, with presses
      // main saw on their way to this window. Otherwise (VoiceOver's VO-Space
      // and Voice Control press a control without either) Desktop asks
      // first, so a page never lists the folder unseen.
      if (!screenshotIntents.chosen(win.id, input.token)) {
        const choice = await dialog.showMessageBox(win, {
          type: "question",
          message: say("Show your newest screenshots?"),
          detail: say(
            "Haarness shows previews of the newest images in your screenshots folder so you can pick some to attach.",
          ),
          buttons: [say("Show screenshots"), say("Cancel")],
          defaultId: 0,
          cancelId: 1,
        });
        if (choice.response !== 0) return { canceled: true };
      }
      folder = await defaultScreenshotFolder(data().screenshotFolder);
    }
    if (!folder) {
      screenshotListings.forget(win.id);
      return { needsFolder: true };
    }
    const images = await listScreenshots(folder);
    const thumbnails = await screenshotThumbnails(images);
    return {
      folder: displayFolder(folder, homedir()),
      listing: screenshotListings.remember(
        win.id,
        images.map(({ path, identity }) => ({ path, identity })),
      ),
      items: images.map((image, index) => ({
        name: image.name,
        modified: image.modified,
        thumbnail: thumbnails[index],
      })),
    };
  });
  handle("screenshotAttach", async (win, listing: unknown, indexes: unknown) => {
    try {
      const picks = screenshotListings.resolve(win.id, listing, indexes);
      // Only files that are still the ones listed: a name swapped for a link
      // or another file since is refused, never followed.
      const values = await readListedScreenshots(picks);
      // A listing attaches once: another pick needs the dialog opened again.
      screenshotListings.forget(win.id);
      return values.map((data, index) => ({ data, name: basename(picks[index].path) }));
    } catch (error) {
      throw new Error(say(error instanceof Error ? error.message : String(error)));
    }
  });
  handle("save", async (win, name: string, content: string) => {
    bounded(content);
    const result = await dialog.showSaveDialog(win, {
      defaultPath: basename(name),
    });
    if (result.canceled || !result.filePath) return false;
    await writeFile(result.filePath, content, { mode: 0o600 });
    return true;
  });
  handle("openArchive", async (win) => {
    const result = await dialog.showOpenDialog(win, {
      filters: [{ name: say("Chat archive"), extensions: ["json"] }],
      properties: ["openFile"],
    });
    if (result.canceled) return null;
    const path = result.filePaths[0];
    if ((await stat(path)).size > 64 * 1024 * 1024)
      throw new Error("Archive exceeds 64 MiB");
    return JSON.parse(await readFile(path, "utf8"));
  });
  handle("windowAction", (win, action: string) => {
    if (action === "new") {
      createWindow();
      return;
    }
    if (action === "fullscreen") {
      win.setFullScreen(!win.isFullScreen());
      return;
    }
    if (action === "devtools") {
      win.webContents.toggleDevTools();
      return;
    }
    if (action === "zoom-reset") {
      win.webContents.setZoomLevel(0);
      return;
    }
    if (action === "zoom-in" || action === "zoom-out") {
      win.webContents.setZoomLevel(
        Math.max(
          -5,
          Math.min(
            5,
            win.webContents.getZoomLevel() +
              (action === "zoom-in" ? 0.5 : -0.5),
          ),
        ),
      );
      return;
    }
    throw new Error("Unknown window action");
  });
  handle("external", (_, url: string) => shell.openExternal(external(url)));
  // Haarness for Chrome is set up on this computer, whichever project is open.
  handle("chromeSetup", (_, action: unknown) =>
    chromeSetup(z.enum(["setup", "status"]).parse(action)),
  );
  handle("chromeReveal", () => revealChromeExtension());
  // This computer's logs: Detailed logging, and the zip to share.
  handle("logLevel", (_, action: unknown) =>
    logLevel(z.enum(["status", "detail-on", "detail-off"]).parse(action)),
  );
  handle("exportLogs", (win) => exportLogs(win, say));
  // The terminal's right-click menu (see Terminal.tsx), with the text
  // selected there. Clear goes back to the window, whose terminal clears.
  handle("terminalMenu", (win, raw: unknown, clearable: unknown) =>
    showContextMenu(
      win,
      terminalMenuItems(z.string().parse(raw), {
        t: say,
        copy: (text) => clipboard.writeText(text),
        platform: process.platform,
        ...(clearable === false
          ? {}
          : { clear: () => send(win, { kind: "menu", data: "terminal-clear" }) }),
      }),
    ),
  );
  // An image a reply links to on another host, once the person asks for it.
  // End-to-end tests pin fixture host names with `haarnessImageHosts`.
  handle("remoteImage", (_, raw: unknown) =>
    fetchRemoteImage(raw, {
      hosts:
        process.env.HAARNESS_DESKTOP_TEST === "1"
          ? ((globalThis as { haarnessImageHosts?: Record<string, string> }).haarnessImageHosts ?? {})
          : {},
    }),
  );
  handle("openLink", async (win, id: string | undefined, thread: string | undefined, raw: string) => {
    const url = external(raw);
    if (id && browserLinkDestination(url, data().preferences) === "browser") {
      await browserHost.command(win, id, thread ?? "", { type: "tabs.open", url });
      return "browser";
    }
    await shell.openExternal(url);
    return "external";
  });
  handle("browserData", async (win, id: string, raw: unknown = { action: "get" }) => {
    connection(id);
    const input = z.object({ action: z.enum(["get", "remove", "clear", "save"]), kind: z.enum(["history", "downloads", "all"]).optional(), id: z.string().max(128).optional() }).parse(raw);
    if (input.action === "save") {
      if (!input.id) throw new Error("Choose a download");
      await saveBrowserDownload(win, id, input.id);
    } else if (input.action === "remove" || input.action === "clear") {
      if (!input.kind || (input.action === "remove" && !input.id)) throw new Error("Choose browsing records to remove");
      if (input.kind === "all") await browserHost.clear(id);
      await removeBrowserData(id, input.kind, input.action === "remove" ? input.id : undefined);
    }
    return browserData(id);
  });
  handle("reveal", async (_, id: string, path: string = "") => {
    // A saved project can be revealed before it has been opened this session.
    const view =
      connections.get(id)?.view ?? data().recent.find((item) => item.id === id);
    if (!view) throw new Error("Saved project was not found");
    if (view.remote) throw new Error("This path belongs to a remote server");
    const root = await realpath(view.workspace);
    const target = await realpath(resolve(root, path));
    if (target !== root && !target.startsWith(root + sep))
      throw new Error("Path escapes workspace");
    shell.showItemInFolder(target);
  });
  handle("update", async (_, action: unknown) => {
    if (!updater) return updatesOff;
    if (action === "check") await updater.check();
    else if (action === "download") void updater.download(true);
    // Answers at once ("Restarting…"); the quit follows once the newest version is in hand.
    else if (action === "restart") void updater.restart();
    else if (action === "move") updater.move();
    else if (action === "open-installer") await updater.openInstaller();
    else throw new Error("Unknown update operation");
    return updater.state();
  });
}
/**
 * The system-wide shortcut (Settings → Keyboard shortcuts, off by default):
 * from another app it brings Haarness's last window to the front, and with
 * Haarness in front it hides it again (minimizes it outside macOS).
 */
let registeredShortcut = "";
/** The window whose Settings is recording a new global shortcut. */
let shortcutSuspendedBy: number | undefined;
/** Recording ends with the window that started it (closed, reloaded or
 * crashed), so the shortcut never stays off. */
function resumeShortcut(win: number) {
  if (shortcutSuspendedBy !== win) return;
  shortcutSuspendedBy = undefined;
  registerShortcut();
}
function toggleFromShortcut() {
  const focused = BrowserWindow.getFocusedWindow();
  if (focused && windows.has(focused)) {
    if (process.platform === "darwin") app.hide();
    else focused.minimize();
    return;
  }
  const win = [...windows].at(-1);
  if (!win) return void createWindow();
  if (win.isMinimized()) win.restore();
  win.show();
  win.focus();
  if (process.platform === "darwin") app.focus({ steal: true });
}
/** Registers `value` (the saved one by default) in place of the current one;
 * false when another app or the system holds it, with nothing registered. */
function registerShortcut(value: GlobalShortcut = data().preferences.globalShortcut) {
  if (registeredShortcut) globalShortcut.unregister(registeredShortcut);
  registeredShortcut = "";
  const accelerator = value.enabled ? globalAccelerator(value.keys) : undefined;
  if (!accelerator) return true;
  try {
    if (!globalShortcut.register(accelerator, toggleFromShortcut)) return false;
  } catch {
    return false;
  }
  // While Settings records a new one, a free combination is only tried.
  if (shortcutSuspendedBy !== undefined) globalShortcut.unregister(accelerator);
  else registeredShortcut = accelerator;
  return true;
}
/**
 * The saved theme's page colour. The window paints it before its page draws
 * anything, and the page leaves it showing until it applies the theme
 * (base.css), so a light theme never shows a dark first frame, nor a dark one
 * a light frame.
 */
function windowBackground() {
  const { theme, palette } = data().preferences;
  const dark = theme === "dark" || (theme === "system" && nativeTheme.shouldUseDarkColors);
  return themeColors(palette, dark ? "dark" : "light").page;
}
function repaintWindows() {
  for (const win of windows) if (!win.isDestroyed()) win.setBackgroundColor(windowBackground());
}
function createWindow() {
  if (!initialized || quitting) return;
  const state = data().values.window as
    | { width?: number; height?: number }
    | undefined;
  const win = new BrowserWindow({
    // Test runs keep windows hidden, except on Linux: X11 (and Xvfb in CI)
    // draws no frames for a window that was never shown, so every screenshot
    // and visual check would wait forever.
    show: process.env.HAARNESS_DESKTOP_TEST !== "1" || process.platform === "linux",
    // macOS fits a window to its screen, and a CI runner's is 1024×768: test
    // runs keep the size they ask for, as a person's larger screen gives it.
    enableLargerThanScreen: process.env.HAARNESS_DESKTOP_TEST === "1",
    width: state?.width ?? 1420,
    height: state?.height ?? 940,
    minWidth: 900,
    minHeight: 640,
    title: "Haarness",
    backgroundColor: windowBackground(),
    titleBarStyle: process.platform === "darwin" ? "hiddenInset" : "default",
    trafficLightPosition: { x: 18, y: 17 },
    webPreferences: {
      preload,
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true,
      spellcheck: true,
    },
  });
  windows.add(win);
  // Full screen hides macOS's window buttons; the title bar gives their room back.
  win.on("enter-full-screen", () => send(win, { kind: "window", data: { fullScreen: true } }));
  win.on("leave-full-screen", () => send(win, { kind: "window", data: { fullScreen: false } }));
  win.webContents.setWindowOpenHandler(({ url }) => {
    void shell.openExternal(external(url)).catch(() => {});
    return { action: "deny" };
  });
  win.webContents.on("will-navigate", (event, url) => {
    if (!source(url)) event.preventDefault();
  });
  win.webContents.on("input-event", (_event, input) => {
    const kind = inputKind(input);
    if (kind) screenshotIntents.input(win.id, kind);
  });
  // The right-click menu (see context-menu.ts), for the window's own page and
  // its frames (previews, app frames). A page in the Browser panel is a view
  // of its own, which this does not reach.
  // A menu waiting for the system's spellings (macOS) is called off by the
  // next press or key, as by the next right-click.
  let spelling: AbortController | undefined;
  win.webContents.on("input-event", (_event, input) => {
    if (input.type === "mouseDown" || input.type === "rawKeyDown" || input.type === "keyDown") spelling?.abort();
  });
  win.webContents.on("context-menu", async (_event, params) => {
    spelling?.abort();
    let dictionarySuggestions = params.dictionarySuggestions;
    if (process.platform === "darwin" && params.misspelledWord && !dictionarySuggestions.length) {
      const pending = (spelling = new AbortController());
      dictionarySuggestions = await spellings(params.misspelledWord, pending.signal);
      if (pending.signal.aborted || win.isDestroyed()) return;
      spelling = undefined;
    }
    showContextMenu(
      win,
      contextMenuItems({ ...params, dictionarySuggestions }, {
        t: say,
        replace: (word) => win.webContents.replaceMisspelling(word),
        learn: (word) => win.webContents.session.addWordToSpellCheckerDictionary(word),
        copy: (text) => clipboard.writeText(text),
      }),
      { x: params.x, y: params.y, ...(params.frame ? { frame: params.frame } : {}) },
    );
  });
  win.webContents.session.setPermissionRequestHandler(
    (_web, permission, callback) =>
      callback(permission === "clipboard-sanitized-write"),
  );
  win.webContents.on("will-prevent-unload", (event) => {
    const choice = dialog.showMessageBoxSync(win, {
      type: "warning",
      buttons: [say("Keep editing"), say("Discard and close")],
      defaultId: 0,
      cancelId: 0,
      message: say("There are unsaved file edits."),
      detail: say("Save your files before closing, or discard the edits."),
    });
    if (choice === 1) event.preventDefault();
    else {
      quitting = false;
      // A restart to update waits for the edits too.
      updater?.quitCancelled();
    }
  });
  win.webContents.on(
    "did-start-navigation",
    (_event, _url, _inPlace, mainFrame) => {
      if (mainFrame) {
        voice.stop(win.id);
        notificationReady.delete(win.id);
      }
    },
  );
  win.webContents.on("render-process-gone", (_event, details) => {
    resumeShortcut(win.id);
    voice.stop(win.id);
    void desktopLog(`a window's page stopped: ${details.reason}, exit code ${details.exitCode}`);
    if (quitting || win.isDestroyed()) return;
    // Tasks run in the servers, not the page: a page that stops comes back on
    // its own, and only one that keeps stopping asks what to do.
    const now = Date.now();
    if (now - (pageReloads.get(win.id) ?? -Infinity) > PAGE_RELOAD_EVERY_MS) {
      pageReloads.set(win.id, now);
      win.reload();
      return;
    }
    void dialog
      .showMessageBox(win, {
        type: "error",
        message: say("The window stopped responding."),
        detail: say("Your tasks keep running when you close this window."),
        buttons: [say("Reload window"), say("Close")],
      })
      .then((result) => {
        if (quitting || win.isDestroyed()) return;
        if (result.response === 0) win.reload();
        else win.close();
      });
  });
  win.on("close", () => {
    const [width, height] = win.getSize();
    data().values.window = { width, height };
    void persist();
  });
  win.webContents.on("did-start-navigation", (event) => {
    browserHost.hide(win);
    resumeShortcut(win.id);
    // A reloaded page has forgotten the answers it was waiting for; an
    // iframe that navigates (a preview, an MCP app) has not.
    if (!event.isMainFrame || event.isSameDocument) return;
    sideChatKeyboard.delete(win.id);
    for (const side of sideQuestions.values())
      if (side.owner === win.id) side.abort.abort();
  });
  // A new page starts with no terminal holding the keyboard. A navigation the
  // window refuses (a file dropped on it) leaves the page, and so the flag,
  // as they were: only one that took place clears it.
  win.webContents.on("did-navigate", () => terminalKeyboard.delete(win.id));
  win.webContents.on("before-input-event", (event, input) => {
    if (input.type !== "keyDown") return;
    const keys = {
      key: input.key,
      code: input.code,
      metaKey: input.meta,
      ctrlKey: input.control,
      altKey: input.alt,
      shiftKey: input.shift,
    };
    // The side chat's key reaches the window once: neither the page nor the
    // menu hears it as well. (The menu still hears it while a page in the
    // Browser has the keyboard, which this window's contents do not see.)
    const side = data().preferences.shortcuts.sideChat;
    if (side && matchesShortcut(keys, side, process.platform)) {
      event.preventDefault();
      send(win, { kind: "menu", data: "side-chat" });
      return;
    }
    // ⌘K with the keyboard in a terminal clears it, as in Terminal and
    // iTerm2; neither the page nor the menu's Search hears it, and Search
    // keeps it everywhere else.
    if (terminalKeyboard.has(win.id) && clearsTerminal(keys, process.platform)) {
      event.preventDefault();
      send(win, { kind: "menu", data: "terminal-clear" });
      return;
    }
    // ⌘W (Ctrl+W elsewhere) closes the side chat's thread in front while the
    // keyboard is there, and the window everywhere else.
    const mod = process.platform === "darwin" ? input.meta : input.control;
    if (!sideChatKeyboard.has(win.id) || !mod || input.shift || input.alt || input.key.toLowerCase() !== "w") return;
    event.preventDefault();
    send(win, { kind: "menu", data: "side-chat-close" });
  });
  win.on("closed", () => {
    screenshotListings.forget(win.id);
    screenshotIntents.forget(win.id);
    resumeShortcut(win.id);
    voice.stop(win.id);
    windows.delete(win);
    notificationReady.delete(win.id);
    notificationPending.delete(win.id);
    for (const [id, item] of subscriptions)
      if (item.owner === win.id) {
        subscriptions.delete(id);
        item.client.close();
      }
    for (const side of sideQuestions.values())
      if (side.owner === win.id) side.abort.abort();
    sideChatKeyboard.delete(win.id);
    terminalKeyboard.delete(win.id);
    pageReloads.delete(win.id);
    terminals.close(win.id);
    answerers.forget(win.id);
    shownServers.delete(win.id);
    quietOtherComputers();
  });
  if (process.env.ELECTRON_RENDERER_URL)
    void win.loadURL(process.env.ELECTRON_RENDERER_URL);
  else void win.loadFile(renderer);
  win.webContents.once("did-finish-load", () => {
    if (pendingLink) {
      send(win, {
        kind: "menu",
        data: { action: "deep-link", url: pendingLink },
      });
      pendingLink = undefined;
    }
  });
  return win;
}
/** Opens a right-click menu at the place clicked; nothing for no items.
 * End-to-end tests read each menu from `haarnessContextMenus` instead of a
 * native menu they could not close. */
function showContextMenu(
  win: BrowserWindow,
  items: Electron.MenuItemConstructorOptions[],
  place: Omit<Electron.PopupOptions, "window"> = {},
) {
  if (!items.length || win.isDestroyed()) return;
  const menu = Menu.buildFromTemplate(items);
  if (process.env.HAARNESS_DESKTOP_TEST === "1") {
    const record = globalThis as { haarnessContextMenus?: Menu[] };
    (record.haarnessContextMenus ??= []).push(menu);
    return;
  }
  menu.popup({ window: win, ...place });
}
function menu() {
  const t = (key: string) => translate(data().preferences.language, key);
  // Electron names the window a menu item was chosen for; the focused one otherwise.
  const action = (name: string, target?: BaseWindow) => {
    const win = target instanceof BrowserWindow ? target : BrowserWindow.getFocusedWindow();
    if (win) send(win, { kind: "menu", data: name });
  };
  Menu.setApplicationMenu(
    Menu.buildFromTemplate([
      ...(process.platform === "darwin"
        ? [
            {
              label: t("Haarness"),
              submenu: [
                { label: t("About"), role: "about" as const },
                { label: t("Check for updates") + "…", click: () => checkForUpdates() },
                {
                  label: t("Settings") + "…",
                  accelerator: data().preferences.shortcuts.settings.replace(
                    /\bMod\b/g,
                    "CmdOrCtrl",
                  ),
                  click: () => action("settings"),
                },
                { type: "separator" as const },
                { label: t("Hide Haarness"), role: "hide" as const },
                { label: t("Hide others"), role: "hideOthers" as const },
                { label: t("Show all"), role: "unhide" as const },
                { type: "separator" as const },
                { label: t("Quit Haarness"), role: "quit" as const },
              ],
            },
          ]
        : []),
      {
        label: t("File"),
        submenu: [
          {
            label: t("New chat"),
            accelerator: data().preferences.shortcuts.new.replace(
              /\bMod\b/g,
              "CmdOrCtrl",
            ),
            click: () => action("new"),
          },
          {
            // The window's chat stops what it is doing, as its Stop button does.
            label: t("Stop response"),
            accelerator: "CmdOrCtrl+.",
            click: (_item, win) => action("stop-response", win),
          },
          {
            // The window's chat lets its running commands and subagents go on
            // in the background; no key until the person gives it one.
            label: t("Send to background"),
            accelerator: data().preferences.shortcuts.background
              ? data().preferences.shortcuts.background.replace(/\bMod\b/g, "CmdOrCtrl")
              : undefined,
            click: (_item, win) => action("send-to-background", win),
          },
          {
            label: t("Open project") + "…",
            accelerator: "CmdOrCtrl+O",
            click: () => action("open"),
          },
          {
            label: t("New window"),
            accelerator: "CmdOrCtrl+Shift+N",
            click: () => createWindow(),
          },
          { type: "separator" },
          { label: t("Close"), role: "close" },
        ],
      },
      {
        label: t("Edit"),
        submenu: [
          { label: t("Undo"), role: "undo" },
          { label: t("Redo"), role: "redo" },
          { type: "separator" },
          { label: t("Cut"), role: "cut" },
          { label: t("Copy"), role: "copy" },
          { label: t("Paste"), role: "paste" },
          { label: t("Select all"), role: "selectAll" },
        ],
      },
      {
        label: t("View"),
        submenu: [
          {
            label: t("Command palette"),
            accelerator: data().preferences.shortcuts.palette.replace(
              /\bMod\b/g,
              "CmdOrCtrl",
            ),
            click: () => action("palette"),
          },
          {
            label: t("Files"),
            accelerator: data().preferences.shortcuts.files.replace(
              /\bMod\b/g,
              "CmdOrCtrl",
            ),
            click: () => action("files"),
          },
          {
            label: t("Changes"),
            accelerator: data().preferences.shortcuts.diff.replace(
              /\bMod\b/g,
              "CmdOrCtrl",
            ),
            click: () => action("diff"),
          },
          {
            label: t("Terminal"),
            accelerator: data().preferences.shortcuts.terminal.replace(
              /\bMod\b/g,
              "CmdOrCtrl",
            ),
            click: () => action("terminal"),
          },
          {
            label: t("Browser"),
            accelerator: data().preferences.shortcuts.browser.replace(
              /\bMod\b/g,
              "CmdOrCtrl",
            ),
            click: () => action("browser"),
          },
          {
            label: t("Pick an element"),
            accelerator: (data().preferences.shortcuts.pick ?? "").replace(
              /\bMod\b/g,
              "CmdOrCtrl",
            ),
            click: (_item, win) => action("pick", win),
          },
          {
            label: t("Side chat"),
            accelerator: data().preferences.shortcuts.sideChat
              ? data().preferences.shortcuts.sideChat.replace(/\bMod\b/g, "CmdOrCtrl")
              : undefined,
            // Heard here too while a page in the Browser has the keyboard;
            // the window toggles once however many hear one press (App.tsx).
            click: () => action("side-chat"),
          },
          { type: "separator" },
          { label: t("Actual size"), role: "resetZoom" },
          { label: t("Zoom in"), role: "zoomIn" },
          { label: t("Zoom out"), role: "zoomOut" },
          { label: t("Toggle full screen"), role: "togglefullscreen" },
          { label: t("Developer tools"), role: "toggleDevTools" },
        ],
      },
      { label: t("Window"), role: "windowMenu" },
      {
        label: t("Help"),
        submenu: [
          { label: t("Keyboard shortcuts"), click: () => action("shortcuts") },
          { label: t("Export logs") + "…", click: (_item, win) => action("export-logs", win) },
          ...(process.platform === "darwin"
            ? []
            : [{ label: t("Check for updates") + "…", click: () => checkForUpdates() }]),
          { label: t("About Haarness"), click: () => action("about") },
        ],
      },
    ]),
  );
}
/** The menu's Check for updates: Settings → About shows the check and what it found. */
function checkForUpdates() {
  void updater?.check();
  const open = BrowserWindow.getFocusedWindow() ?? [...windows].at(-1);
  if (!open) {
    // A new window hears the menu once its page has loaded.
    const win = createWindow();
    win?.webContents.once("did-finish-load", () => send(win, { kind: "menu", data: "about" }));
    return;
  }
  if (open.isMinimized()) open.restore();
  open.show();
  open.focus();
  send(open, { kind: "menu", data: "about" });
}
/**
 * The longest a double click may take, in milliseconds: on macOS the time set
 * in System Settings, elsewhere the common default (Windows and most Linux
 * desktops start there too).
 */
function doubleClickInterval() {
  if (process.platform === "darwin") {
    const seconds = systemPreferences.getUserDefault("com.apple.mouse.doubleClickThreshold", "double");
    if (typeof seconds === "number" && seconds > 0 && seconds <= 5) return Math.round(seconds * 1000);
  }
  return 500;
}
/**
 * Starts Desktop's updater (see updater.ts) against the Haarness release
 * service, `HAARNESS_RELEASE_URL` when set (HTTPS, or loopback HTTP for
 * tests), as `install.sh` reads it. A development build stays off, except in
 * an end-to-end test that names the installed app it stands in for.
 */
async function startUpdates() {
  const test = process.env.HAARNESS_DESKTOP_TEST === "1" && !app.isPackaged;
  const install = await detectInstall({
    platform: process.platform,
    execPath: process.execPath,
    packaged: app.isPackaged,
    env: process.env,
    testTarget: test ? process.env.HAARNESS_UPDATE_TARGET : undefined,
  });
  let releaseUrl = "https://haarness.ai";
  const configured = process.env.HAARNESS_RELEASE_URL?.trim();
  if (configured)
    try {
      const url = new URL(configured);
      if (
        !url.username &&
        !url.password &&
        (url.protocol === "https:" || (url.protocol === "http:" && ["127.0.0.1", "localhost", "[::1]"].includes(url.hostname)))
      )
        releaseUrl = url.origin + url.pathname.replace(/\/+$/, "");
    } catch {}
  const arch = process.arch === "arm64" || app.runningUnderARM64Translation ? "arm64" : process.arch === "x64" ? "x64" : undefined;
  const os = process.platform === "darwin" ? "macos" : process.platform === "win32" ? "windows" : "linux";
  // The new app must come from the team that signed this one.
  const team = install.method === "restart" && install.kind === "zip" ? await macTeam(install.target) : undefined;
  // On Windows, the new setup must come from the publisher that signed this one.
  const publisher = install.method === "restart" && install.kind === "exe" ? await windowsPublisher(process.execPath) : undefined;
  // What an install stopped halfway left beside the app.
  if (install.method === "restart" && install.kind !== "exe") void removeLeftovers(install.target);
  updater = createUpdater({
    version: app.getVersion(),
    os,
    arch: arch ?? "x64",
    install: arch ? install : { method: "off" },
    releaseUrl,
    dir: join(app.getPath("userData"), "updates"),
    fetch: (url, init) => net.fetch(url, init),
    automatic: () => data().preferences.autoUpdate,
    emit: (state) => broadcast({ kind: "update", data: state }),
    log: (message) => console.info(message),
    stage: ({ file, version, folder }) =>
      install.method === "restart" && install.kind === "zip"
        ? stageMacApp({ file, version, folder, team })
        : install.method === "restart" && install.kind === "AppImage"
          ? stageAppImage({ file, target: install.target })
          : install.method === "restart" && install.kind === "exe"
            ? stageWindowsSetup({ file, publisher })
            : Promise.resolve(file),
    launch: ({ staged, version, relaunch, result }) => {
      if (install.method !== "restart") return;
      launchInstall({
        platform: process.platform,
        target: install.target,
        staged,
        version,
        relaunch,
        result,
        env: process.env,
        argv: process.argv,
        // Windows: Desktop's own servers stop on their own terms before the setup replaces them.
        windows:
          process.platform === "win32"
            ? {
                bin: join(process.resourcesPath, "bin"),
                records: join(cliCacheFolder(process.env, homedir()) ?? join(homedir(), ".cache", "haarness"), "workspaces"),
                app: process.execPath,
              }
            : undefined,
        // An end-to-end test notes the reopening instead of starting its stand-in app.
        reopen: test && process.env.HAARNESS_UPDATE_REOPEN_LOG ? ["/usr/bin/touch", process.env.HAARNESS_UPDATE_REOPEN_LOG] : undefined,
      });
    },
    openInstaller: (file) => openInstaller(file, app.getPath("downloads"), (path) => shell.openPath(path)),
    move: () => app.moveToApplicationsFolder(),
    quit: () => void quitToInstall(),
    freeSpace,
  });
}
/**
 * Restart to update: each window closes first, so one with unsaved file
 * edits asks about them while nothing else has shut down yet; keeping them
 * calls the restart off and leaves every window and connection as it was.
 */
async function quitToInstall() {
  for (const win of [...windows]) {
    if (win.isDestroyed()) continue;
    const closed = await new Promise<boolean>((resolve) => {
      win.once("closed", () => resolve(true));
      // A window that neither closes nor asks in time is taken to have stayed.
      setTimeout(() => resolve(win.isDestroyed()), 30_000).unref();
      // Runs after the handler that asks, which allows the unload or not.
      win.webContents.once("will-prevent-unload", (event) => {
        if (!event.defaultPrevented) setImmediate(() => resolve(win.isDestroyed()));
      });
      win.close();
    });
    if (!closed) {
      updater?.quitCancelled();
      return;
    }
  }
  app.quit();
}
if (!process.env.HAARNESS_DESKTOP_TEST && !app.requestSingleInstanceLock())
  app.quit();
else {
  app.on("second-instance", (_, args) => {
    const url = args.find((arg) => arg.startsWith("haarness://"));
    if (url) pendingLink = url;
    const win = [...windows][0];
    if (win) {
      win.show();
      win.focus();
      if (url) send(win, { kind: "menu", data: { action: "deep-link", url } });
    }
  });
  app.on("open-url", (event, url) => {
    event.preventDefault();
    pendingLink = url;
    const win = [...windows][0];
    if (win) send(win, { kind: "menu", data: { action: "deep-link", url } });
  });
  void app
    .whenReady()
    .then(async () => {
      if (quitting) return;
      if (!app.isPackaged && !process.env.ELECTRON_RENDERER_URL) {
        const session = await createUiSession(resolve(here, ".."));
        if (quitting) {
          session.dispose();
          return;
        }
        uiSession = session;
        renderer = uiSession.renderer;
        preload = uiSession.preload;
      }
      await load();
      if (quitting) return;
      // Made before the first window asks for it; checking starts later.
      updaterMade = startUpdates().catch((error) => console.warn("Haarness update: could not start: " + String(error)));
      installHandlers();
      startBillingWatch(state => broadcast({ kind: "menu", data: { action: "account-billing", state } }));
      menu();
      registerShortcut();
      initialized = true;
      createWindow();
      void refreshProjects().catch(() => {});
      // Remote access left on stays on across restarts.
      restoreRemoteAccess();
      setupChromeOnLaunch();
      void updaterMade.then(() => updater?.start());
      if (app.isPackaged) app.setAsDefaultProtocolClient("haarness");
      // A plain quit during a logout or shutdown installs nothing.
      powerMonitor.on("shutdown", () => updater?.systemShutdown());
      powerMonitor.on("resume", () => {
        broadcast({ kind: "connection", data: "resume" });
        wakeFromSleep();
        updater?.wake();
      });
      onlineAgain(
        () => net.isOnline(),
        () => {
          wakeConnections();
          updater?.wake();
        },
      );
      setInterval(checkTerminals, TERMINAL_PING_EVERY_MS).unref();
      nativeTheme.on("updated", () => {
        repaintWindows();
        broadcast({ kind: "menu", data: "theme" });
      });
    })
    .catch((error) => {
      if (quitting) return;
      dialog.showErrorBox("Haarness could not start", String(error));
      app.quit();
    });
  app.on("activate", () => {
    if (!windows.size) createWindow();
  });
  app.on("window-all-closed", () => {
    if (process.platform !== "darwin") app.quit();
  });
  app.on("child-process-gone", (_event, details) => {
    if (details.reason === "clean-exit") return;
    void desktopLog(
      `${details.name ?? details.serviceName ?? details.type} stopped: ${details.reason}, exit code ${details.exitCode}`,
    );
  });
  app.on("will-quit", () => {
    globalShortcut.unregisterAll();
    uiSession?.dispose();
  });
  app.on("before-quit", () => {
    // A sign-in still waiting for the browser ends with the app.
    cancelAccountLogin();
    stopBillingWatch();
    notifications.dispose();
    voice.stop();
    for (const child of commands.values()) stopCommand(child);
    // The streams end in a callback of their own: app.quit() may run inside
    // a read of one of them (an inspector's evaluate, as Playwright quits the
    // app), and a socket ended in its own read makes Node throw (see
    // closed-socket-read.ts).
    setImmediate(() => {
      browserHost.dispose();
      for (const watch of notificationWatches.values()) watch.stop();
      for (const item of subscriptions.values()) item.client.close();
      terminals.closeAll();
    });
  });
}

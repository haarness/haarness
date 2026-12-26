# Haarness reference

The long-form reference for the `haarness` executable, the server and its clients, for developers,
contributors and integrators who need exact behaviour: every command family, how the server and clients
share work, worktrees, the terminal UI, agents and workflows, schedules, plugins, providers and the full
configuration. The [README](../README.md) is the short tour.

> **User guides:** [Find the right command](https://haarness.ai/docs/cli/overview), [Configure Haarness](https://haarness.ai/docs/cli/configuration), [Using the terminal UI](https://haarness.ai/docs/tui/tour), [Slash commands](https://haarness.ai/docs/tui/slash-commands), [Keyboard shortcuts](https://haarness.ai/docs/tui/keyboard-shortcuts), [Start a Haarness server](https://haarness.ai/docs/server/run-the-server), [Choose a provider and model](https://haarness.ai/docs/providers/overview).

## Install options

`haarness --update` installs the newest release of the build's channel in place (stable, or preview for a prerelease build); `haarness upgrade` installs the newest stable one and takes `--channel preview` or `--version X.Y.Z`. Neither replaces the `haarness` inside Haarness Desktop, which updates with Desktop (see [Desktop updates](DESKTOP.md#updates)). When a newer release is out, the terminal UI's home screen says so on one line under its tagline, with `haarness --update`; it asks the release service at most every six hours, off its loop, says nothing when it cannot reach it, keeps the answer in `tui-state.toml`, and does not ask at all with `HAARNESS_NO_UPDATE_CHECK=1` or in a copy that came with Desktop. There is no slash command for it: updating replaces the program the TUI runs in. Installers verify SHA-256 before replacement, and
macOS curl installations clear quarantine on the verified payload, including nested Desktop
executables. Use `HAARNESS_CHANNEL=preview` for preview builds and `HAARNESS_VERSION` to pin
one. See the [release testing skill](../skills/haarness-release/SKILL.md) for local installation,
publishing, platform validation and rollback.

## What works

- [Haarness for Chrome](CHROME-EXTENSION.md): agents in the TUI, CLI, Desktop and SDKs
  can use your own Chrome profile, signed in as you, alongside Desktop's isolated browser.
  Agents work only in their own tab groups, every site asks per chat (scripts separately), and
  the Haarness button in Chrome pauses, stops or answers. Set up with `haarness browser setup`,
  `/chrome` or Settings → Browser → Chrome; see [Browser alongside chat](BROWSER.md).

- [Computer use](COMPUTER-USE.md): on macOS, agents see the screen and work in native apps
  with the `mac_*` tools. It stays off until you switch it on (Settings → Computer use, `/mac` or
  `haarness mac on`); each app asks once per chat unless you allow it (in Auto with its reviewer on,
  the reviewer answers, except for terminals and apps set to ask every time), the agent works behind
  your window, a bar on the screen offers Pause and Stop, and a paused chat offers Resume too.

- [Haarness Router integration](ROUTER.md): connect a self-hosted router by
  address in Desktop, TUI, or CLI. Access keys are optional, models refresh
  automatically, and multiple named connections are supported.

- Bundled ripgrep (`rg`) works offline in agent shell calls and integrated
  terminals, with no separate installation. `haarness doctor` verifies the
  embedded executable. See [bundling details](../vendor/ripgrep/README.md).

- Unpublished [TypeScript and Python SDKs](../sdks/README.md) cover the complete
  server API, including sync/async Python, events, PTYs, and owned local servers.
  Run `./scripts/test-sdks.sh` for generation, typing, packaging, and real-server
  end-to-end coverage of every SDK operation.

- Optional TypeScript/JavaScript runtime extensions: local or npm installation,
  typed custom tools and chat/lifecycle hooks, explicit trust, process isolation,
  cancellation, and idle-time reload. Start with `haarness extension init ./my-extension`.
  See [Extensions](EXTENSIONS.md).

- Portable configuration profiles: `haarness profile save/inspect/restore`,
  global/project scopes, and authenticated cloud upload, discovery, download,
  restore, and deletion through a self-hosted server. See [Profiles](PROFILES.md).

- Cross-project analytics: `haarness stats --days 7` shows project/model/tool usage;
  `haarness insights --days 7` generates a private HTML report with findings.
  The TUI exposes `/stats` and `/insights`. See [Insights](INSIGHTS.md).

- Usage statistics, on by default: a daily summary of chats, turns, tokens, models and
  tool calls, with each failed turn's kind, model, version and scrubbed error message (never
  prompts, code, file names or paths) shared with Haarness Cloud.
  `haarness telemetry preview` shows exactly what is sent;
  `haarness telemetry off`, `HAARNESS_TELEMETRY=0` or `DO_NOT_TRACK=1` turns it off.
  See [Usage statistics](USAGE-STATISTICS.md).

- [Automatic approvals](AUTO-APPROVALS.md): each chat is in Review, Auto or Yolo, kept by the server
  for every client. In Auto a reviewer model approves routine requests once, blocks with a reason, or
  leaves a request to a person with a note; in Yolo every request that would ask is approved once.
  Ctrl+Y in the TUI, the composer's approvals menu in Desktop, or `haarness --auto` /
  `--approvals <mode>` / `haarness run --approvals <mode>` switch it.

- [Prompt files](PROMPT-FILES.md) replace or extend the built-in prompts
  (`haarness prompt list|show|eject|diff`), and a read-only
  [system folder](CONFIGURATION-SCOPES.md#system-folder) (`HAARNESS_SYSTEM_CONFIG_DIR`) lets a team or
  device management ship configuration below the global one.

- [Remote computers through Haarness Cloud](REMOTE-ACCESS.md): `haarness remote enable` lets Cloud
  web, the SDKs and Desktop on another computer reach this machine over an outbound connection.

- Logs: `haarness logs --tail 50`, `haarness logs level debug --for 1h` (every Haarness process on
  this machine, for a while), and `haarness logs export` (a zip with known secret shapes removed).
  See [Observability](OBSERVABILITY.md#logs-and-log-levels).

- Durable UUIDv7 Thread → Turn → Item history in SQLite, idempotent turn requests, ordered events, bounded SSE replay, interruption, compaction records, forking, and restart recovery without tool replay.
- Agent Client Protocol v1 over stdio for editor integrations, including durable create/load, streamed text and reasoning, tool lifecycle and approvals, plans, PDF/image/audio/video context, cancellation, and stdio/HTTP/SSE MCP handoff.
- Persistent goals with runtime-owned token/time accounting, bounded autonomous continuations, negotiated evidence-backed completion criteria, strict blocked/complete exits, durable lifecycle events, and localized completion actions.
- Dynamic workflows with static project/global/plugin discovery, native and restricted-portable runtimes, permission-checked agents/tools/shell/nesting, immutable source snapshots, durable logs and child sessions, lifecycle controls, live events, and TUI/CLI/model-facing management.
- Durable native scheduling with CLI and model-facing management, overlap locks, run history, and OS registration through launchd on macOS, systemd user timers on Linux, and Task Scheduler on Windows.
- Native OpenAI Responses, Anthropic Messages, Gemini, Azure OpenAI, Google Vertex AI, GitHub Copilot, Amazon Bedrock, and OpenAI-compatible adapters with authenticated model discovery, provider-specific authentication and tool-schema transforms, required schema-constrained workflow output, durable Gemini thought signatures, PDF/image input across native adapters, Gemini audio/video understanding, and provider-neutral text, reasoning, tools, usage, cancellation, and error events.
- Built-in read/list/glob/grep/write/edit/multiedit/apply-patch/bash/web-fetch tools (`apply_patch` for the models trained on its patch format: OpenAI's GPT models from GPT-4.1 on, its o-series and Codex models, by model name under any provider; every model has `edit`, `multiedit` and `write`, and gpt-oss uses them, as it names the patch tool's argument wrongly), PDF/image/audio/video-aware file reads, optional image/video generation, permission-preserving batch calls, confined JavaScript orchestration over MCP tools, exact ordered permissions, blocking approvals/questions, durable child agents, plan/review/explore profiles, and configurable child-agent concurrency (four at a time by default).
- MCP stdio, Streamable HTTP, and legacy SSE initialization; generic OAuth 2.1/PKCE discovery; durable authorization state; explicit connection status; capability discovery; namespaced tools; and direct calls through the official Rust SDK.
- Recursive Agent Skill discovery and loading from global, project, and Haarness plugin roots, plus CLI create/get/list/remove lifecycle and `AGENTS.md` project context.
- Recursive slash-command and custom-agent discovery with project/global CLI lifecycle, collision-safe plugin namespaces, command model/agent overrides, and custom-agent model pinning for primary and child sessions.
- Opt-in native OpenTelemetry tracing with batched OTLP/HTTP protobuf export, W3C inbound trace-context propagation, configurable sampling/resources, and command, HTTP, agent-turn, provider-request, and tool-call spans.
- A quiet editorial OpenTUI interface built from edges rather than boxes: a launch masthead that becomes scrollback, a prompt that floats on the page over a rule that breathes while a turn runs, a command-driven custom status line, 17 selectable UI languages shared with Desktop (English by default), compact activity rows, PDF/image/audio/video drag-and-drop chips, filtered slash/file autocomplete, borderless command/thread/model/agent selectors, reasoning controls, permission prompts, persistent tabbed workspace terminals, and reliable terminal cleanup.
- Owner-only credential and runtime-discovery files, loopback-by-default binding, explicit authenticated network exposure, host/origin validation, and redacted-by-construction normal logs.

## Build from source

The repository vendors OpenTUI v0.5.9's native source and checksummed libraries for every supported target, then embeds the selected archive. Normal builds are offline and end users do not need Bun, Node.js, TypeScript, Zig, or OpenTUI. Terminal capabilities are forwarded across the Rust/native boundary; terminals without truecolor use OpenTUI's palette-aware ANSI-256 renderer, including Apple Terminal when `COLORTERM` incorrectly claims truecolor support. Haarness queries the terminal's default background to select a readable dark/light variant. In the default `auto` background mode it preserves that background when exact RGB page colors are unavailable, unless you explicitly choose or preview a theme. Explicit choices paint their own background, including light themes on dark terminals, and survive restart. Page, sidebar, transcript, code, and status surfaces then use the terminal background together; menus, dialogs, selections, and emphasized diffs remain solid. Set `[tui] background_mode = "theme"` or `"terminal"` in `~/.config/haarness/config.toml` to force either behavior.

The default `haarness` theme pairs warm charcoal with paper-white focus in dark mode, and warm paper with ink focus in light mode, matching Desktop. Use `/themes haarness dark` or `/themes haarness light`, or open `/themes` to preview the collection. Existing saved theme choices are preserved. Every built-in light palette has light surfaces and contrast-checked body, secondary, syntax, and diff text.

```sh
cargo build --release
./target/release/haarness doctor
./target/release/haarness
```

## Command examples

The full list is in [Find the right command](https://haarness.ai/docs/cli/overview) and in `haarness --help`.

```sh
haarness serve --port 4096
haarness serve --daemon              # start/reuse the workspace server
haarness serve --stop                # explicit graceful server shutdown
haarness acp --provider openai --model gpt-5.6 # ACP agent for editors
haarness tui --attach http://127.0.0.1:4096 # no credentials needed by default
HAARNESS_SERVER_PASSWORD="$PASSWORD" haarness serve --host 0.0.0.0 --port 4096
haarness attach http://server.example:4096 --username haarness --password "$PASSWORD"
haarness attach http://server.example:4096 --continue --fork --password "$PASSWORD"
haarness run --attach http://server.example:4096 --password "$PASSWORD" \
  --provider openai --model gpt-5.6 "Inspect this workspace"
haarness                               # first run: the connect picker is the welcome screen
haarness auth login openai             # ChatGPT Plus/Pro browser OAuth (same flow as /connect)
haarness auth login openai --method headless
haarness auth login xai                # SuperGrok device OAuth
haarness auth set openai                # asks for the key; a piped key works too
haarness auth logout openai
haarness run "Inspect this repository"  # your default model, else a connected provider's
haarness "Inspect this repository" -m openai/gpt-5.6-sol
haarness run --provider openai --model gpt-5.6 "Inspect this repository"
git diff | haarness run "Review this change"  # piped stdin is appended to the prompt; an idle pipe is ignored when a prompt is given
haarness run --goal --provider openai --model gpt-5.6 "Ship and verify the migration"
haarness run --ultracode --provider openai --model gpt-5.6 "Audit every API boundary"
haarness run --provider gemini --model gemini-3.5-flash --file ./brief.pdf --file ./clip.mp4 "Compare these"
haarness run --auto "Fix the failing tests"  # Auto's reviewer answers; without a terminal, exits 3 if it refused anything
haarness run --approvals yolo "Regenerate the fixtures"  # the chat stays in Yolo: every request that would ask is approved once
haarness login                          # Haarness account (--device on a headless machine)
haarness desktop                        # open Desktop, installing it first if needed
haarness browser setup                  # let agents use your own Chrome
haarness mac on                         # let agents see and use this Mac (macOS)
haarness remote enable --name "Studio Mac"
haarness models openai --verbose
haarness doctor                         # install check, where files live, configuration warnings
haarness providers
haarness agents
haarness agent create reviewer --description 'Review changes' --model anthropic/claude-sonnet-5-6 --tool bash=false --permission 'edit:*=deny' --prompt 'Review for correctness.' --project
haarness command create audit --description 'Audit a subsystem' --template 'Audit $ARGUMENTS' --agent reviewer --project
haarness skill create release-check --description 'Check release readiness' --instructions 'Verify build, tests, and artifacts.' --project
haarness prompt list                   # built-in prompts and the prompt files that change them
haarness prompt eject system           # ~/.config/haarness/prompts/system.md to edit; see docs/PROMPT-FILES.md
haarness prompt diff system
haarness sessions list --all            # archived chats too
# a title is printed on one line without escape sequences or other control characters; --json writes DEL and C1 controls as \u escapes
haarness sessions fork SESSION_ID --title "Try another approach"
haarness btw SESSION_ID "Which file did it change last?"  # side question; the chat is unchanged
haarness sessions export SESSION_ID --output session.json
haarness sessions export SESSION_ID --sanitize --output shareable-session.json
haarness sessions import session.json
haarness worktree list
haarness worktree create review-fix --from main
haarness worktree open review-fix
# destructive operations require an explicit acknowledgement; dirty files
# need the additional discard flags shown by `--help`
haarness worktree reset review-fix --confirm
haarness worktree remove review-fix --confirm --delete-branch
haarness mcp ls
haarness mcp add files --command my-mcp-server --arg=--root --arg=. --env TOKEN='${TOKEN}'
haarness mcp add remote --url https://example.test/mcp --header 'Authorization=Bearer ${TOKEN}'
haarness mcp add protected --url https://example.test/mcp --oauth --oauth-scope mcp:tools
haarness mcp auth protected       # standards-based browser OAuth + PKCE
haarness mcp call files search --arguments '{"query":"needle"}'
haarness mcp resources files
haarness mcp read files file:///workspace/README.md
haarness mcp prompts files
haarness mcp prompt files review --arguments '{"target":"src"}'
haarness mcp disconnect files
haarness mcp reconnect files
haarness mcp logout protected
haarness mcp get remote # hides env/header values and URL/argument credentials; add --show-secrets explicitly
# connection and sign-in errors quote a server's address without its user name, password or keys
haarness mcp disable remote
haarness mcp tools files
haarness workflow list
haarness workflow run audit --args '{"scope":"server"}'
haarness schedule add --name morning-review --cron '0 9 * * 1-5' --model openai/gpt-5.6 --prompt 'Review this workspace and summarize urgent work'
haarness schedule add --natural 'in 30 minutes to check the release status' --model openai/gpt-5.6
haarness schedule list
haarness schedule history morning-review
haarness schedule run morning-review
haarness logs level debug --for 1h       # raise every Haarness process here; `haarness logs level stop` ends it
haarness logs export -o haarness-logs.zip
```

## Servers and clients

A plain `haarness`, `haarness tui`, `haarness run`, or workflow command starts
or reuses one loopback workspace server. The TUI, the CLI and Desktop are all
clients of that server: switching chats, `/new`, closing the terminal, or losing an SSE connection
only detaches that client and does not cancel turns, child agents, or workflows.
Reopening Haarness hydrates an authoritative process-wide activity snapshot and
continues streaming. Use `/cancel` for one turn or `haarness serve --stop` for
an explicit server-wide shutdown. `haarness run` is the exception: Ctrl-C (or
SIGTERM from a cancelled CI job) stops its chat's turns, helpers and workflows
on the server before it exits with status 130 (143), and so does closing the
terminal window a run is attended in (SIGHUP, status 129; the second
hang-up a closing shell such as zsh sends does not cut that stop short, while
a second Ctrl-C or SIGTERM still exits at once); a run without a terminal,
such as one under `nohup`, leaves SIGHUP as it found it. A permission prompt during
`haarness run` is asked at the terminal; without one (a script, CI), the run
refuses it and stops, naming what was asked: allow it with a permission rule,
or pass `--yolo`. `haarness run --auto` without a terminal instead refuses each
request that still needs a person and goes on, stopping after five refusals in
a row; it exits with status 3 when it finished but refused any (see
[Auto approvals](AUTO-APPROVALS.md)). A command's or skill's `` !`…` ``
snippet in a run keeps the `execution.shell_timeout_ms` deadline, so one that
hangs fails the run instead of holding it until the job is cancelled; in the
terminal UI, Desktop and an editor over ACP, where you can stop it, a snippet
runs until it finishes. After an ungraceful server/process failure,
Haarness preserves recorded transcript work and marks orphaned effects
interrupted; it never blindly replays shell, edit, or other side-effecting tools.
Any active goal is restored as paused—not falsely pursuing—until new user input
or an explicit resume safely restarts it.

`haarness acp` exposes the selected workspace as an ACP v1 agent over
newline-delimited JSON-RPC on stdin/stdout. It starts or reuses the same
workspace server as the TUI and CLI, so editor-created sessions are durable and
visible everywhere. Configure an ACP client to launch `haarness acp`, optionally
with `--workspace`, `--provider`, `--model`, and `--agent`. Session working
directories must resolve to that workspace; additional workspace roots are
rejected rather than advertised. PDF/image/audio/video prompts and embedded
context, MCP servers, approvals, streamed tool results, and session reload are
supported. Approvals and tool calls of the subagents and workflow agents a
prompt starts reach the client on the session itself, while that prompt runs:
their titles start with the subagent's name (`Write the proof · Edit notes.md`,
from the `task` call's `description`, otherwise its chat title) and `_meta`
carries `{"haarness": {"childSessionId", "childTitle"}}`. A subagent's own
messages and plan stay in its chat. The client is asked one request at a
time; the others wait. Each request is sent on the tool call that raised it
(a batch's step on its batch call), from the `callId` the server names; an
older server that names none leaves ACP to match the call by its input. A request the server settles first (answered in
another Haarness app, or covered by a sibling's Reject, which rejects every
request in the conversation, or Always) is never shown, or is withdrawn with
`$/cancel_request` when it already is, and an answer that arrives too late is
ignored. A request still shown when the turn ends stays up, and the prompt
ends once it is answered or settled. A background subagent that asks while no prompt runs is asked when
the next prompt starts, or can be answered from another Haarness app; after a
reconnect or a gap in the event stream, the requests the server holds are read
again, so one raised or settled meanwhile is not missed. "Allow
while Haarness is running" is offered only where the request allows more
than once. In a session in Auto, a request Auto's reviewer leaves to a person
carries its note in the title, and a call it blocks, the session's own or a
subagent's, live or replayed by `session/load`, reads "Stopped by Auto's reviewer:
<reason>" with the note as its raw output, never the text written for the
model.

`haarness attach <url>` is the first-class interactive client for an existing
server; `tui --connect` remains an alias-shaped compatibility entrypoint, and
`run --attach` provides the same server-owned chat path without a terminal UI.
All three accept `--session`/`--thread` and `--continue`; interactive and
headless attach also support `--fork`, which clones the chosen session before
new work. An explicit attach validates the server identity, API schema, and
required history capability before opening. Given no token or password, it
uses the token a project's server on this computer keeps in its private
record, found from any folder by the exact address the server printed
(`http://127.0.0.1:<port>`); an attach registers no folder as a project. Only a
loopback address is looked up: for a server listening on the network
(`--host 0.0.0.0`), give `--token` or `--password`. The record of a server that
has ended is not used; on Windows, where that cannot be told, the newest record
with the address is, if it was written since Windows last started. Local
PDF/image/audio/video media selected by an attach client is bounded to 20 MiB
and uploaded inline, so the server never attempts to read a path that exists
only on the client machine.

Servers bind loopback by default. An explicit `haarness serve` on loopback accepts
connections without credentials unless `--password` / `HAARNESS_SERVER_PASSWORD` is set.
On a network address (`--host 0.0.0.0`) it refuses to start without a password or
token unless `--anonymous` says that unauthenticated access is intended.
Password authentication uses HTTP Basic; the username defaults to `haarness`
and can be set with `--username` / `HAARNESS_SERVER_USERNAME`. Attach, TUI and
headless clients accept the same options. `--token` / `HAARNESS_SERVER_TOKEN`
remain supported for existing integrations. Stop a running server before
changing its authentication settings; `serve --daemon` never silently changes them.

`haarness serve` listens on port 4096, or on a free port (it says so) while another
program holds 4096; a `--port` you give must be free. A folder has one server, which
owns its chats, terminals and schedules. When the terminal UI, Desktop or another
`serve` already started it, `haarness serve` listens at its own address with its own
credentials and passes every request to that server, which keeps its runtime record,
so clients go on finding it. Stopping that `serve` (Ctrl-C, or `POST /v1/shutdown` at
its address) closes only its address; `haarness serve --stop` stops the folder's
server. A server that holds its folder but no longer answers is ended on macOS and
Linux with SIGTERM, then SIGKILL, and only while its process is still that server:
the runtime record keeps when the server started, so a program the system later
gave the same pid (after a crash or a restart) is never signalled. A record written
by 0.1.23 or older counts only for a process running the executable it names that
started before the record was written. On macOS and Linux, finding or starting a
folder's server (Desktop, the terminal UI, `run`, `serve`) sends nothing to the
address of a recorded server that has ended: another program may have its port by
then. When the recorded server has ended and a new one is starting, `serve --stop`
waits up to 10 seconds for the new one to listen and stops it then; if it does not,
or if the process cannot be read to tell, nothing is stopped and the command says
why. `serve --yolo` refuses while a server runs: it
cannot change how that server approves.

Desktop's **Connect to server** form requires only a Server URL. Name is optional,
and **Username and password** expands to optional username/password fields. Saved
credentials are encrypted by the operating system. Private local servers started
automatically by Desktop or TUI still use managed internal credentials, which
users do not need to copy. Existing saved bearer connections remain compatible.

Cross-host browser Origins are rejected in every authentication mode. The built-in
listener is HTTP; Desktop requires HTTPS or a local SSH tunnel for remote hosts.
A server controls the selected project's files and tools, so configure a password
when making it reachable by other users. Each project has a separate session
database, runtime record and server lease; project routing keeps the host's
credentials at the gateway and uses private credentials for child daemons.

## Worktrees

`haarness worktree list` groups local checkouts and linked worktrees by
project ([the chat home](#the-chat-home) is none). `worktree create NAME [--from REF] [--branch NAME] [--path PATH]`
creates a new non-tracking branch and Git worktree; omitted branch/path values
are collision-resistant, and the checkout goes inside Haarness's data folder
unless `--path` says otherwise. `worktree open NAME-OR-ID` opens that worktree
in the TUI, starting or attaching its independent server (`--path-only` prints
its path instead). `worktree reset NAME --confirm [--to REF]` moves its branch
back to the ref it started from, or to the one given. The TUI exposes the same flow through
`/worktree`: its create modal discovers local branches, remote branches, and
tags, validates custom refs before creation, and supports open, reset, and
remove without stopping work in another workspace. Explicit remote attaches
can create and maintain server-side workspaces but cannot reinterpret a remote
filesystem path locally, so the unavailable Open action is hidden and no
server-local path is exposed as a relaunch instruction.
Reset and removal apply only to Haarness-managed Git worktrees, always require
`--confirm`, refuse active servers, and preserve dirty/untracked work unless
the matching discard flags are supplied. Removal from inside the target
directory is refused; branch deletion uses Git's safe merged-branch check.
A worktree belongs to its project when the two share one Git repository, so a
project that is itself a worktree of a bare repository (`git clone --bare`, then
`git worktree add`) creates, opens, resets and removes worktrees like any other.
A worktree whose link to its repository broke (its `.git` names a Git folder that
is gone) cannot be opened or checked; `worktree remove` (and the stale-folder
cleanup) then only forgets it, leaving its folder and its branch as they are,
and says so in one line (`worktree forgotten: …`). For a repository that moved,
run `git worktree repair` in it instead: the worktree then opens, resets and is
removed again although the project's old folder is gone. A worktree whose
repository is on a disk that is not connected is kept, so its chats stay with
it, until the disk is back. That is a repository under `/Volumes`, `/mnt` or
`/media` whose disk's folder is gone; one in a folder a disk is usually mounted
on (one `/etc/fstab` names, or one directly in `/mnt`, as a WSL drive is) that
is empty, with no disk on it now; and, on Linux, one behind an automount that
found no disk when it was tried.

## Terminal UI

Inside the TUI, type `/` to browse commands; `/help` lists them with their descriptions whole where the terminal is wide enough, and `/keybinds` lists the shortcuts you can rebind and, above them, the main fixed ones (Esc Esc stops work, Ctrl+C clears the draft, which ↑ or Ctrl+- brings back, and then stops, Alt+Enter queues, Ctrl+G moves the keyboard between the prompt and a waiting approval card, Tab switches agent, Ctrl+Y steps the chat through Review, Auto and Yolo, Ctrl+B shows or hides the sidebar, Ctrl+T cycles the thinking display, Ctrl+Z suspends the TUI to the shell, also while a dialog, an approval card or a question is open, and `fg` brings it back as it was; on Windows it does nothing). The rebindable ones live in `[tui.keybinds]` of `config.toml` and, once `/keybinds` saves them, in `tui-state.toml`, which wins per action. Press **F2** to switch models without submitting your draft (Ctrl+M is Enter in conventional terminals). The catalog includes `/new`, `/sessions` (`/resume`, `/continue`, and `/threads` are aliases), `/worktree`, `/connect`, `/chrome`, `/mac`, `/models`, `/providers`, `/agents`, `/marketplace`, `/plugin`, `/workflow`, `/btw`, `/goal`, `/loop`, `/plan`, `/review`, `/build`, `/explore`, `/compact`, `/diff`, `/terminal`, `/undo`, `/redo`, `/timeline`, `/messages`, `/fork`, `/rename`, `/archive`, `/reasoning`, `/ultracode`, `/approvals`, `/queue`, `/input-mode`, `/stash`, `/usage`, `/mcp`, `/skills`, `/tools`, `/schedules`, `/hooks`, `/memory`, `/servers`, `/router`, `/billing`, `/share`, `/remote-control`, `/status`, `/tasks`, `/background`, `/copy`, `/export`, `/editor`, `/logs` (export this computer's logs or turn on detailed logging; see [logs](OBSERVABILITY.md#from-desktop-and-the-tui)), `/cancel`, `/help`, and `/exit`. Use the arrow keys and Enter to select, or Tab to complete a command. Connected providers and their discovered models sort first; selecting a disconnected provider explains how to connect it.

`/sessions` (**Ctrl+L**) lists the chats newest first, with the ones that wait for you on top: `⚠` and *waiting for approval* for a permission request, `?` and *waiting for your answer* for a question (in place of *working*), whether the chat or one of its child agents asked; an approval outranks a question. It follows requests in every chat as they come and go, as Desktop's sidebar does, and the cursor stays on its chat when the order changes under it. → (or Tab) opens a chat's actions (resume, fork, rename, archive, copy its ID); ← or Esc goes back to the list as it was. `/sessions --all` includes archived chats. `/rename <title>` renames the open chat; `/rename <id> <title>` renames another, its first word taken as a chat only when it is that chat's full ID or the short ID shown after `#` (the rename action fills it in), so `/rename db migration` names the open chat "db migration". A short ID that more than one chat ends in is refused with a request for the full ID.

On an approval card, `y` (Allow once) and `n` (Reject) light their chip at once and answer 300 ms later unless the next key shows a message was begun ("yes but…"); Enter or the same letter answers at once, and Esc, Backspace or Ctrl+C takes it back. Choices that reach past one request (Always `a`, This folder `w`, Repository `r`, Once + Auto) are staged and confirmed with Enter. A call waiting on a person shows ⚠ (a question ?), and the calls queued behind it ○. Answering or cancelling a question the computer has already closed (answered from elsewhere, or its turn ended) drops the card with "Already answered", and an answer you typed for it comes back to the prompt as typed, pastes still folded, as it does when the reply fails; while another question waits, which the prompt would answer, ↑ brings it back instead. See [Permissions and execution](PERMISSIONS-AND-EXECUTION.md#choose-what-an-approval-remembers) and [Automatic approvals](AUTO-APPROVALS.md#tui).

A terminal under 40 columns or 12 rows drops the masthead, the sidebar and the band's segments but keeps the newest of the conversation above the prompt (PgUp scrolls it); an approval card there shrinks to one line with its answers and keys.

A child agent opened from its row shows its own conversation under a header naming the one it came from; **↑ parent** goes back. When that conversation started several agents, ← and → (or **← previous** and **next →**) step through them in the order the conversation started them (the steps of one `batch` call in step order), which is the order of their rows there, in the sidebar and in `/tasks`, wrapping at either end; an agent that another agent started is not among them; the header names the agent and its place among them (`explore · 2 of 3`), and a lone agent shows its short id instead. A terminal too narrow for the controls' words shows their arrows alone.

Option (Alt) with an arrow, Home, End or Page Up/Down is one key in every terminal. macOS Terminal, and iTerm2's Terminal.app preset, send Option+Up as Escape followed by the arrow (`ESC ESC [ A`); tmux usually re-encodes that as `ESC [1;3A` but can pass it on as it is. The TUI reads it as Alt+Up whenever it arrives in one read, several in a row included, never as Escape (which would arm an interrupt or reject a focused approval) and typed text. So an Escape followed by an arrow within the same read is taken as Alt with that arrow.

Digits typed on the number pad reach the prompt even after another program switched the terminal's keypad to application mode and left it there, since the TUI resets the keypad to numeric mode whenever it takes over the screen. Its Enter key sends; inside tmux, which passes that key on as a line feed, it starts a new line, as Ctrl+J does.

`/terminal` opens a full-screen VT terminal backed by a server-owned workspace PTY. `Ctrl+]` (or `F12`, for keyboards where `]` is hard to reach) detaches without stopping it, `Ctrl+Shift+T` opens another tab (in terminals with enhanced key reporting; elsewhere use `/terminal new`), `Ctrl+Shift+W` closes and terminates the active tab, `Alt+Left/Right` switches tabs, and `Shift+PgUp` scrolls back. A shell that exits closes its tab, and closing the last one returns to the chat. Reopening `/terminal` reconnects and replays bounded output.

The server keeps the last two megabytes of a terminal's output. Reopening `/terminal` after more output than that replays from the first whole line still kept, in the terminal modes the dropped output left on (alternate screen, cursor and keypad keys, mouse reporting, bracketed paste).

A program that turns on application cursor keys (vim, less, htop and other full-screen programs) receives the arrows, Home and End as `ESC O x`, which is what the `xterm-256color` entry its `TERM` names says they send.

Bare `/tools` opens the searchable runtime catalog with enabled, resident, deferred, source/group, and estimated-token state; Enter toggles durable workspace availability. `/tools lazy auto|always|off` controls context scaling and `/tools lazy reset` returns to the configured/default mode, while `/tools show|hide` retains the transcript-detail toggle. **Ctrl+R** (`fold` in `/keybinds`) opens or closes the fold nearest the prompt among those on screen, a tool's output, a long prompt or a thought, as a click on it does. Output opened that way, and a failure's, wraps under its gutter so an error reads to its last word; a quiet preview keeps one row per line. Colours, window titles, cursor moves and the other escape sequences a command or an MCP server writes are left out of what is drawn, each sequence whole, there and in a workflow run's errors and logs, so no `[31m` is left of them; a title that is never ended is left out to the end of its line. The model still reads the output as it was written.

`/diff` opens a full-screen review: a nested file tree, syntax-highlighted patches with real line numbers and word-level emphasis, and a line cursor. `/diff` starts on the Git working tree, `/diff branch` compares the current branch with its detected base, and `/diff last` shows the latest completed mutating turn — and `s` cycles between the three without leaving the viewer. Inside it, `tab` moves between the tree and the patches, `n`/`p` jump between edits, `]`/`[` between files, `v` switches side-by-side and stacked layouts, `x` cycles context lines (4, 12, 50, all), `t` hides the tree, `o` shows one patch at a time, `r` marks a file reviewed, `c` queues a comment on the line under the cursor, and `?` lists every shortcut. Queued comments are handed to the composer when the viewer closes, so a review travels with your next message. Layout choices persist between sessions.

`/undo` and `/redo` walk paired, conflict-checked workspace checkpoints one change at a time and report how far the history reaches in either direction; undo safely stops an active turn first, and submitting new work after undo confirms that boundary. Ignored files and files outside the folder stay as the turn left them. A file over 2 MiB is first copied into the data folder (up to 256 MiB a file and 1 GiB a project while the disk has room, dropped when the undo is confirmed or fully redone), so undo and redo take it with the rest; one it cannot copy, or whose earlier content no copy holds, stays too, until the last `/redo`. Under the undone marker, a line in the text colour names the files left for their size (`1 file left as it was · too large for Undo · data/model.bin`) and a quiet one the others the agent changed (`2 files weren't restored · .env, ~/notes.txt`). If a copy `/redo` needs is gone, it changes nothing and a toast says so whole, in the interface language. After a reply the provider's safety check stopped, which later requests leave out, a line under its error says `/undo to edit and resend`: it puts the message back in the prompt to reword (where the folder has no checkpoints, without taking the turn back). `/timeline` (`/history`) lists every checkpoint in the session by the request that produced it and undoes back to the one you pick, one conflict-checked step at a time — a human edit in the way stops the walk and says so rather than clobbering it.

Every discovered workflow is also a first-class slash command: a definition whose invocation is `release` runs as `/release [plain text or JSON]`; plugin workflows keep their namespaced invocation. `/workflow` opens a searchable dashboard of reusable definitions and durable runs and accepts run/inspect/pause/resume/cancel/delete commands.

Drop a local PDF, image, audio file or short video into the terminal to attach it, or up to eight at once to attach each. A dropped path to any other file, a README or a `.pdf` that holds no PDF, stays in the prompt as text, written where the cursor is as the terminal wrote it, even when it came in the same drop as media, which are attached; when those media are over a limit below, the notice says so and the whole drop stays text. Only a drop is split this way, one line of absolute paths as terminals write it: pasted text that just names files, such as a command run on an image or a list of changed files, stays text unless every file in it is media. In shell mode (`!`) every dropped file stays its path, since the command reads only the prompt's text. A message's media are capped at 20 MiB together, those already in the prompt included and each image counted as the server shrinks it (a few MB at most; attached to a server on another computer, the TUI uploads files whole, so there an image counts whole and one over 20 MiB is refused by name when it is dropped), and Backspace removes the latest chip.

`/usage` (**Alt+U**) lists the session's tokens, cost and context, and, once a request has finished cleanly, `Last request: first token 1.2s · 85 tok/s`: the wait from sending the newest timed request to its first streamed content, and its output tokens per second while they streamed (left out under half a second of streaming). The sidebar's usage section shows the same figure under the token counts. The server records both times on each request's usage item (`first_token_ms`, `stream_ms`), read off a monotonic clock, with the tokens that streamed (`stream_tokens`, counted with the model family's token weights); stopped and failed requests record none of them. A tool call counts from its first argument fragment. The speed divides the streamed tokens, not the provider's output count, which also holds hidden reasoning produced before the first token.

A paste longer than eight lines or 1,000 bytes stays one `[#1 pasted 20 lines]` chip in the prompt and is sent whole; Desktop folds a paste at the same size. On Windows, where the console hands a paste over as key presses, lines that arrive faster than anyone types are one paste too, so a line end in it never sends the prompt. To edit a pasted block of up to 256 KiB in the prompt, paste it a second time with the cursor just after its chip: the chip opens into the text, and Ctrl+- folds it back. A prompt taller than twelve rows shows its first eight with `… +N more lines · ctrl+r or click to expand` (N counts the lines it was written in, one cut part way included), and a paste sent from Desktop reads as `▸ Pasted text · 20 lines` until the prompt is clicked open; one quoted inside an attached file, or typed in a code fence, stays part of that text. A slash command reads as the line typed (`/review src/foo.rs`), with `▸ Show prompt · 24 lines` under it once the command has expanded to a longer prompt, the text the model received; click the prompt to read it. The message browser, `/undo` and `/export` use the line typed, so a restored command runs again when sent.

↑ in the prompt goes back through the prompts sent in this project, this chat's first; with text typed, only those that begin with it. The TUI keeps the newest 200 of each project's prompts in `tui-history-v2.json`, as text and up to 1.5 MiB a project; a prompt too large for that (a long paste) is recalled in the session that sent it but not saved.

**Ctrl+T** cycles the thinking display through Compact, Show and Hide, and the TUI keeps the choice for its next launch (`thinking` in `tui-state.toml`; `/reasoning` offers the same switch). Compact, the default, gives a thought one row: `⠋ Thinking · ` and the newest line of thought while the model thinks, then `▹ Thought for 12s` (a hollow mark, apart from a reply's `▸`), which a click or Ctrl+R opens, so the transcript never jumps. Show writes the thinking out in full, and Hide leaves it out, marked `thinking hidden` on the prompt band. The line Claude 5.5 and later, Fable and Mythos 5 write for you before a tool call ("I'll run the tests now") comes as thinking, but Haarness shows it as reply text between the tool rows in all three modes; `/copy` copies the answer, not those lines.

**Project files in answers.** When an answer mentions a file of the project, as inline code (`src/app.rs:42`; `:42-60`, `:42:7` and `#L42` work too) or as a Markdown link (`[parser](src/parse.rs#L10)`), a click opens that file at that line. Answers look the same as before: code keeps its accent colour and links their underline, and the path under the pointer is underlined while a click would open it. Text that does not point at an existing project file is not clickable, and neither is an answer still being written; thoughts you have opened and plans are. Haarness hands the file to the editor named by `$VISUAL`, and to the one named by `$EDITOR` if `$VISUAL` is empty. GUI editors such as Zed, VS Code, Sublime Text or a JetBrains IDE are started in a process group of their own and keep running on their own, with any `--wait` in the variable dropped; an editor that runs inside the terminal (vim, nano, Helix, Kakoune and the like) gets the whole screen, as with **Alt+E**, and the TUI returns as it was once you quit it. Without either variable Haarness uses the system's plain-text editor: `open -t` on macOS, Notepad on Windows, `vi` elsewhere. The editor receives the file's resolved absolute path as one argument, so no file name can act as an editor option; the system's general opener, which would launch scripts and applications, is never used, even when `$EDITOR` names it; a path that leaves the project through a symbolic link is refused; and a share on another computer (`//host/…`, `\\host\…`) is never looked at, not even behind a symbolic link in the project. A project kept on a network share gets no links. A path confirmed in the last two seconds opens at once; an older one is checked again, and when the disk takes more than 300 ms to answer, nothing opens and the status line says so. Links inside a table cell are plain text, with their address after their words. Clicking paths works only while the chat's files are on this computer (a local server, or one at a loopback address); through Haarness Cloud or at any other address they are not clickable.

**Ctrl+B** shows or hides the sidebar. Where the terminal is wide enough to dock it beside the conversation, the TUI keeps that choice for its next launch (`sidebar` in `tui-state.toml`); on a narrower one it opens over the conversation until hidden, which is not kept.

**Ctrl+X** (`background` in `/keybinds`) sends the work running in the foreground to the background, as `/background` does: the chat's foreground child agents and the shell commands its agent is waiting on keep running while you and the agent carry on, and the draft stays as it is. A command the agent has waited on for three seconds names the key on its row (`ctrl+x sends to background`); one that runs past `execution.shell_move_after_ms` (a minute) goes there by itself, since the TUI tells the server it follows background work. A command in the background reads `in background · 1m 12s` on its row, then how it ended: `completed`, `exit 2`, `stopped`, `ran out of time` or `cut off by a restart` (Haarness stopped while it ran); a shell step of a batch reads the same under the batch row, and `bash_output` and `bash_stop` rows name the command by its line. A command the chat's record calls running that its server no longer lists (a forked chat's copy) reads `in background` with no timer. The end of a command in the background reaches the agent as a message of its own, which starts a turn. A command whose own `&` processes outlived it says `stopped what it left running` on its row, or `left processes running` when they had left its process group and run on; a command you stopped while the agent waited for it reads `⊘ stopped`. When the command the agent waits on cannot move (the chat already runs as many commands in the background as `execution.shell_background_per_chat` allows), the band says `Nothing could move to the background`, or the server's own reason when it gives one; when subagents moved but every command was held back, it says what moved, then that reason. In a working subagent's view, where nothing it started may move, it says `A subagent's own agent tasks stay in the foreground`. While such commands run, the sidebar lists them under **background**, the band counts them (`1 command in background`) when no reply runs, beside running child turns too, and `/sessions` reads `running in background` for a chat with nothing else running. Click a command's row while it runs or once it is in the background (a finished foreground command's row still opens its result in place), its sidebar entry, or pick it in `/tasks` (**Ctrl+O**: child agents first, then commands), to read its output full screen. The view follows the end as output comes, each finished line as it was last rewritten and the line still being written as a terminal shows it; PgUp/PgDn, ↑/↓ and `g` scroll back, End or `G` follows again, `s` stops the command (it reads `stopping` until it has exited, and the view reads on until all of its output is in), and Esc or `q` goes back. Esc Esc while the agent replies stops the reply and the commands it waits on but leaves the ones in the background running; with no reply running, it stops the chat's work, commands in the background included, and its first press says what it stops (`Press Esc again to stop 1 command in background`, or `… session work and 1 command in background`). Ctrl+C twice never stops commands in the background: with child agents running it stops them, and with only commands running it quits, the server keeping them running.

Drag with the mouse to copy text: the release copies what is highlighted, through OSC 52 and the system clipboard tool (`pbcopy` on macOS; `wl-copy`, else `xclip -selection clipboard`, else `xsel --clipboard` on Linux, so Ctrl+Shift+V pastes it), which gets the text on its input and is stopped after 10 seconds if it has not finished; the TUI never waits for it. Inside tmux, whose default `set-clipboard external` drops the OSC 52 a program in a pane writes, every copy also goes to tmux's paste buffer through `tmux load-buffer -w`, whatever the clipboard tool did, and tmux 3.2 and later pass the text on to the clipboard of the terminal tmux runs in, which over SSH is the one on your own machine (under `set -g set-clipboard on` tmux also takes the TUI's own OSC 52, so the copy arrives twice and fills two paste buffers). To a tmux too old for `-w` (before 3.2, the versions that do not set `TERM_PROGRAM` to `tmux`) the TUI also sends the OSC 52 wrapped to pass through tmux, which tmux before 3.3 always lets through, so the copy reaches that clipboard too (except under GNU screen, which would print the wrapper). When tmux runs on your own machine and the TUI on the far side of SSH inside it, the TUI cannot see that tmux, so add `set -g set-clipboard on` to your local tmux configuration to let its OSC 52 reach your clipboard. A drag stays in the pane it started in, so a drag down the conversation never picks up the sidebar beside it, a dialog's text never the chat behind it, and the review's patch never its file tree nor, side by side, the other side (a drag that starts on a file's header takes the side it ends on). Gutters, the prompt's bar, the reply marker, a quote's bar and the review's line numbers and +/− signs are drawn but not copied; the same characters written in a message are. A click is a press released on the control it was made on (a chip, a tool row, a list row), for what that control stood for at the press: a permission or a question by its id, a list row by the list on screen and its item. So a card or list that appeared or was replaced under a held press, or a press that began beside a control, acts on nothing. A press that leaves the control and comes back acts on nothing either, when the terminal reports the motion; without motion reports only the press and the release are compared. A press on a control may slip one cell and still click it. The review's code and file-tree rows are text for this: any movement over them selects. Any other movement selects too, so a one-cell drag copies a wide character or a two-letter word.

Use **Alt+M** or **`/messages [search]`** to browse prompts and replies, jump to an earlier message, read/copy its full text, add it to a draft, or fork at that message. **Alt+Up**/**Alt+Down** move the transcript to the previous or next message, **Alt+Shift+Up**/**Alt+Shift+Down** between your prompts, **Alt+Home** to the start and **Alt+End** to your last prompt. See [TUI message browser](TUI-MESSAGES.md#move-between-messages).

See [Side questions with `/btw`](SIDE-QUESTIONS.md) for isolated questions that leave the main transcript unchanged.

`/ultracode` is a durable session preference for difficult work and independent verification, not a command to orchestrate every request. A standalone `ultracode` in an ordinary prompt enables the same reasoning policy for that turn only. Each enabled turn receives conservative execution-shape guidance, child tasks inherit the mode, and the runtime selects the strongest concrete reasoning effort advertised by the active model (Claude-compatible catalogs cap at `xhigh`). Models that do not publish concrete efforts keep their provider default instead of receiving a guessed value. `haarness run --ultracode` applies the same one-turn semantics from the CLI. Focused and short sequential work stays in the main agent; a few isolated investigations use task subagents; only broad, genuinely multi-stage work uses one durable top-level workflow. Workflow completion is event-driven, repeated model polling is refused, and workflow children cannot recursively launch workflows unless their definition explicitly opts in.

## Agents, goals and workflows

The `task` tool creates a durable child session. It inherits the parent model,
reasoning mode, automatic-approval setting, and permission ceilings unless a
configured child agent pins a model or narrows tools. Calls are foreground by
default. Passing `background: true` returns a child ID immediately; pass that
ID back as `task_id` to continue the same child context. A continued child
keeps its agent and the model of its last run (a `model` in the call moves it;
a model whose provider is gone gives way to the parent's, with a notice);
naming another agent with its `task_id` is refused. If it is still
running, the follow-up is queued without another child or completion watcher. A
subagent's own `task` calls (with `execution.subagent_depth` of 2 or more)
always run in the foreground and nothing moves them to the background, since
their results belong in the subagent's answer. The same
child continues on the server and its terminal result is injected into the
parent automatically. A chat's `task` description ends with the custom agents
it can start, so the model can delegate to one nobody named: those of mode
`subagent` or `all` that are not hidden, sorted by id, one line each with the
description on one line and cut at 250 characters. The list takes at most
4 KB; past that it names the remaining agents without a description and counts
the ones that still do not fit. It depends only on the agents defined, not on a
chat's rules, so it is the same in every chat and turn and the cached prompt
holds until an agent file changes. A subagent's own `task` has no list. `/background [id]` (**Ctrl+X** in the TUI) promotes an
already-running foreground child, and the shell commands the agent waits on,
without cancelling or restarting them; `/tasks` lists them and opens a child's
live transcript or a command's output. `haarness run --wait-background` drains
background subagents, workflows and shell commands for headless callers;
without it they remain owned by the workspace server. At most four child agents
run at a time per delegation depth
(`execution.subagent_concurrency`, see
[execution budgets](PERMISSIONS-AND-EXECUTION.md#configure-execution-budgets)).

Commands the agent runs carry `AGENT=1`, `HAARNESS=1`, `AI_AGENT=haarness` and
`HAARNESS_SESSION_ID` (the chat they run in), so scripts can tell an agent's
command from a person's; a person's own `!` commands and terminals get none of
them. See [Permissions and execution](PERMISSIONS-AND-EXECUTION.md).

### Commands in the background

An agent can keep a shell command running while it works on: `bash` with
`run_in_background: true` answers at once with the command's id, and when the
command ends the chat gets a hidden message with its exit code and the last 40
lines of its output, which starts a turn when the chat is idle (as a background
subagent's result does). The agent reads a command's output, lists the chat's
commands or waits for one with `bash_output` (until it ends, prints nothing for
a while, or prints a line matching a pattern, searching from where it last
read) and stops one with `bash_stop` (interrupt, terminate, then kill,
`execution.shell_stop_grace_ms` apart, with every process in its process
group, its process tree on Windows; there the first two steps only ask the
command's windows to close, which a console program does not heed, so it ends
with the kill). Its
instructions say to run servers, watchers and multi-minute builds or test
suites this way, and never to leave a process running with a trailing `&` or
`nohup`. Any shell command, yours too, ends with its shell: something it
started that still holds its output open (`(sleep 1; echo late) & echo
early`) gets a quarter of a second of quiet, two seconds at most, to finish
printing, and is then stopped with the command's process group, and the
result says so. A process that left that group (a job started with job
control on, `set -m`, one started by `setsid`, or a session of its own, as
`ssh -f` makes) cannot be stopped that way: it runs on, and when it holds the
output open, that output is no longer read and the result says so instead.

In a chat open in Desktop, the terminal UI or the phone and web apps, an
agent's foreground command that has no `timeout` of its own moves to the
background by itself once it has run for `execution.shell_move_after_ms` (a
minute), and the reply goes on while a slow build runs; you can also send one
there sooner. A command in the background there is stopped after
`execution.shell_background_max_ms` (no limit by default) or the `timeout` the
agent gave. Everywhere else (an editor over ACP, scripts and SDK calls,
`haarness run`, schedules) a foreground command stays in the foreground until
it ends or reaches its deadline, as before, and a command the agent starts in
the background is stopped `execution.shell_timeout_ms` after it started, also
when the agent gave a `timeout` of 0.
A subagent's commands never move, and its background commands stop, untold,
when its turn ends. Your own `!` commands and a workflow's `shell()` always
run in the foreground.

Stop while the agent replies ends the reply and its foreground commands and
leaves commands in the background running, so a dev server survives a change
of course, and so does a click on Stop that lands just after the reply ended;
an explicit stop of everything while nothing runs (Esc Esc in the terminal UI)
stops them too, and so does archiving the chat. A command ended by a person or its time limit tells the agent; one the
agent stopped itself does not. `haarness run --wait-background` and scheduled
runs wait for their commands and print what the agent says when they end; a
waiting run that stops waiting (its `--background-timeout-ms`, Ctrl-C) stops
them. A scheduled run also waits for its own subagents and workflows, for a
limited time, then stops what is left of its own work and nothing else (see
[Schedules](SCHEDULES.md#what-a-run-does)). A run waits for the commands started in its chat once its turn began:
continuing a chat (`--session`, `--continue`) where someone else may start
commands meanwhile, give it a `--background-timeout-ms`. Without the flag `run` leaves the commands the agent started in the
background running on the server, until their time limit, and says how many. A command
running when Haarness stops is stopped with it; after the next start its chat
gets a hidden note and a notice that it was cut off, and no turn starts by
itself. Clients follow commands through
[`/v1/threads/{id}/commands`](API.md#agent-commands-in-the-background).

Every provider request receives one provider-neutral system scaffold with the
exact provider/model ID, working directory, git-repository status, OS,
architecture, and the thread's stable creation date. The global `AGENTS.md` in
the Haarness configuration folder is layered before workspace `AGENTS.md` files;
each source is labeled. Global instruction imports are
trusted configuration, while project imports are confined to the workspace.
Custom-agent role text augments this runtime contract rather than replacing
the environment or safety facts.

`/goal <objective>` persists the objective and starts pursuing it immediately (input beyond 4,000 characters is retained through the limit and marked `[truncated]`). While the goal is active, the runtime re-presents an untrusted user-role goal doctrine on every logical continuation, accounts non-cached input plus output tokens and elapsed wall time, and allows the model to exit only through `update_goal` after proving completion or a recurring blocker. New goals negotiate 2–5 proposed completion criteria through the normal inline multi-select/custom-answer UI; completion evidence is checked against every approved criterion. Bare `/goal` opens management; exact `status`, `edit`, `pause`, `resume`, `clear`, `complete`, and `block` controls manage state, while longer text remains a literal objective. Clear is confirmed and completion opens localized Edit/New/Clear/Dismiss actions. `haarness run --goal` exposes the same lifecycle headlessly, accepts an ordinary multi-word objective, can target or fork `--session`/`--continue`, resolves criteria noninteractively, and returns success only for an achieved goal.

See [WORKFLOWS.md](WORKFLOWS.md) for workflow roots, source formats, context APIs, lifecycle behavior, and the native-code trust boundary.

## Schedules

Schedules are stored as owner-private JSON under the Haarness configuration
root, while run records, locks, and logs live under its state root. Enabled jobs
are registered with the current user's native scheduler: launchd agents on
macOS, `systemd --user` service/timer pairs on Linux, and per-user Task
Scheduler tasks on Windows. Interval schedules have a one-minute minimum;
five-field cron and one-shot RFC 3339 timestamps are also accepted. Windows
cron conversion intentionally supports the realistic daily/weekly subset and
rejects expressions it cannot represent faithfully. On Linux an interval
timer first fires one interval after it starts, then one interval after each
run. One-shot jobs disable themselves after their terminal run, and an overlap
is recorded as skipped (a fire the operating system's scheduler drops because
the previous run is still going leaves no record). A run keeps its overlap
lock for as long as it runs, writing it again every minute; the next run
clears a lock whose process has exited, or whose process ID now belongs to a
process started after the lock was taken. Where the process cannot be checked
(Windows, or a lock without a readable process ID), a lock not written for an
hour is cleared.

Each run creates an ordinary durable Haarness thread using the selected
provider/model and the schedule's captured workspace. Headless runs explicitly
approve tool permissions and hide the interactive question tool, including in
delegated workflow agents, so they cannot wait forever for a detached terminal.
This grants application-level tool permission only; it does not bypass OS
permissions. Provider credentials are read from the normal stored `haarness
auth` records or environment at run time—no keytab or copied secret is placed
in a scheduler definition. Workspace servers and their session stores are
namespaced, so scheduled work in one registered workspace does not collide
with an active server in another workspace under the same data root.

## Plugins, skills and tools

Haarness loads only its own installed and explicitly configured plugin bundles. It never imports Claude Code settings, plugins, hooks or MCP configuration; Claude Code instructions (`CLAUDE.md`), agents, commands and skills load only when you turn them on under `compatibility.claude_code` (see [Configuration](#configuration)). Commands, skills, nested agents, hooks, workflows, manifest or `.mcp.json` MCP servers, and dynamic MCP header helpers are mounted together. Commands, invocable skills, and agents use collision-safe plugin namespaces; plugin processes receive `CLAUDE_PLUGIN_ROOT` plus `HAARNESS_PLUGIN_ROOT` and compatibility aliases. `/plugin` lists them; `/plugin install <name@marketplace|local-path>`, `/plugin update|enable|disable|remove`, `/plugin marketplace add` and `/plugin marketplace update [name]` manage Haarness-owned installs. Configuration, provider definitions, skills, commands, agents, hooks, workflows, MCP definitions, and plugin roots hot reload as one generation; changes wait for active turns to become idle, and an invalid edit leaves the last-known-good generation running. The CLI accepts both `haarness plugin marketplace add <source>` and the shorter `haarness plugin marketplace <source>`. A Git address, a URL or `owner/repo`, may end in `#<branch or tag>` (`haarness plugin marketplace add team/plugins#release`), wherever a marketplace is added, Desktop and `/plugin marketplace add` included: Haarness clones that ref and from then on follows it rather than the default branch, and lists the marketplace with its address and ref. `owner/repo@<ref>` reads the same, as in Claude Code. A full ref name (`refs/heads/release`, `refs/tags/v2`) is read as its short one, and a tag named in full is refused where a branch has the same name, since the branch would be followed; a full commit id is refused, since it never moves, and a folder is read as written, `#` and all. Add the marketplace again with another ref, or with none, to move it: when that lands on another commit, its installed plugins come along at once, as an update would bring them (local edits and plugins that ask for more still wait); on the same commit they stay as they are; either way, whether it updates automatically stays as it was, and the CLI, `/plugin marketplace add` and the agent's `add_plugin_marketplace` (as `marketplaces`, the shape `update_plugin_marketplace` answers with) say what moved. A Git marketplace follows its repository: the server Haarness runs in the background fetches it again when the branch or tag it follows has new commits (every 30 minutes by default, once per computer) and updates the installed plugins whose files changed, keeping each on or off as it was; a plugin it stops listing stays as it is. An installed copy with local edits is never replaced, and a new version that would add hooks, MCP servers, extensions or programs, or change any file but Markdown in a plugin that runs code of its own, waits until you run `haarness plugin update <name>`; both are listed with the reason. `haarness plugin marketplace update [name]` does that now, `haarness plugin marketplace auto-update <name> --off` stops the background refresh for one, and Desktop's **Settings → Plugins** lists the marketplaces with the same two controls. A folder registered as a marketplace is read as it is, and one registered by an older Haarness is refreshed only by hand. Installs of the latest version from the Haarness marketplace follow its new versions the same way (see [Marketplace](MARKETPLACE.md)); `HAARNESS_AUTO_UPDATE=0` turns both off. The agent can do the same when asked: its `marketplace_manage` tool lists registered plugin marketplaces (`plugin_marketplaces`), registers one (`add_plugin_marketplace`), fetches one again (`update_plugin_marketplace`) or changes whether it follows its repository (`plugin_marketplace_auto_update`), and installs, updates, enables, disables or removes `name@marketplace` plugins. A source given as a URL with a token in it (`https://oauth2:<token>@git.example.com/team/market.git`) is still cloned as written, but a failed clone names it, and every address in git's own error, with the user name, password and credential-named query parameters as `<redacted>`.

Explicit administration requests expose `skill_manage`, `plugin_manage`, `mcp_manage`, `agent_manage`, `command_manage`, `capability_manage` (list, enable or disable what is installed) and `marketplace_manage` (search the Haarness marketplace, install, update, enable, disable or remove its resources, turn their automatic updates on or off and check for new versions, and the Claude Code plugin marketplaces described above). Durable project knowledge uses the `memory_list`, `memory_read`, `memory_search`, `memory_save`, and `memory_delete` tools; it is stored under Haarness data rather than committed into the workspace, and its bounded index is refreshed into subsequent turns. Lifecycle requests expose `task_abort`, `session_manage`, `session_rename`, `session_message`, `session_wait`, and `agent_switch`. `session_manage search` reads the visible text of every chat (archived ones too with `includeArchived`), the calling chat first, then the most recently active first, and answers each match with its chat, its sequence, its kind and about 300 characters around the hit, never the whole item; the calling chat's own searches, which hold the query, are left out: its `session_manage` calls and the `batch`, Code Mode and `workflow` calls that made one (its other calls are searched like any). It stops at its `limit` of matches, when the matches would fill its answer (kept within the 50 KiB a tool's text reaches the model whole), or after 15 seconds, and then says how many chats it searched of how many and how to go on: `before` set to the point it gives for the chats it did not reach (a time and a chat id, so chats last active at the same moment are told apart, and when the first of the searches began: a chat active since then is read last, perhaps again, rather than skipped, even in a run that began with a bare `before` time it was not last active before), and, when it stopped inside a chat, `threadId` and `after` for that chat's later matches. These schemas are intent-gated (or fully available in Ultracode) so ordinary coding turns do not pay for a large rarely-used tool catalog. The definition tools' schemas intentionally omit marketplace search, installation, updates, and versions, which only `marketplace_manage` offers; none of them publishes. Managed skill, plugin, MCP-definition, command, agent, and memory mutations queue the same idle-time generation refresh; operational MCP reconnect, disconnect, authentication, and logout actions remain live. Agent switching requires user approval and continues in a fresh turn.

Tool availability is enforced twice: disabled schemas are omitted from provider requests, and a fabricated/direct call is rejected before execution. Lazy mode applies after permissions and intent gating. Essential coding tools and configured pins remain resident; optional native/MCP schemas are replaced by the compact `load_tool` search schema when the estimated savings crosses the `auto` threshold (or unconditionally in `always` mode). The `skill` tool stays resident too while it lists a skill the model may load, as its description is where the model learns which skills exist; with no such skill, or in a window of 16K or less, it waits behind `load_tool` like the other optional tools. Each skill appears with its name and description, and a list under 8 KB is sent exactly as written. A longer one (many skills, or very long descriptions) lists the skills of your projects and your own folder before those that come with plugins, shortens descriptions to 250 characters, describes as many skills as fit and names the rest without one, in at most 4 KB of names. Names that do not fit there are only counted, and the list then tells the model how to reach them: a call naming no skill is answered with the names it may load, those sharing a word with the name it tried first. Since the list is part of the tool list, adding, editing, removing, turning on or turning off a skill in the middle of a chat changes the chat's tool list once, and its next request misses the prompt cache, as it already did without lazy loading. A loaded schema appears on the next provider round and remains promoted for that session, with a 64-tool bound; a deferred tool the model calls by name without loading it (`schedule` when asked to schedule something) is loaded then, and the call is checked and run like any other; so does an optional tool the model called while every schema was sent (a `batch` step's included) once the call started, whether or not it succeeded. The loads outlast a restart (a Desktop update among them) and carry into a fork, both read back from the chat's history in the order the calls were made, so a loaded tool needs no second load; tools reached only from Code Mode are not in the history and are not read back. Once `auto` defers schemas for a chat, the chat keeps deferring them for its model until you change the lazy mode, its model or the `lazy_tools` settings, whatever the catalog does meanwhile (a server joining or leaving, the model's window learned from a live catalog, the model loading most of what was deferred). A chat whose history holds a `load_tool` call keeps deferring after a restart and in a fork too, for the model of the turn that made the last one, so its tool list, which opens the cached prompt, is the one it had; a chat that never loaded a tool decides again there. The choice itself is not stored: when `auto` decided again after the last load (the mode switched away and back, the lazy settings changed, the chat moved to another model and back), a restart takes up deferring again, which changes the tool list once more. A chat sent every schema can still start deferring once, so a server added later does not crowd a small model's window. A turn that runs on another model (a command's or an agent's own) decides for that model; the tool catalog and side questions show the choice for the chat's own model. Asked to load a tool it already has, `load_tool` says so and tells the model to call it, loading only the deferred tools whose ids begin or end with that id (`skill_manage` for `skill`, and in a window of 16K or less `bash_output` and `bash_stop` for `bash`) rather than an MCP tool holding it inside its id or every tool whose description mentions it, and it says when the 64-tool bound kept a match out. One call loads at most 20 tools. A query that is a deferred tool's exact id loads first, whichever query of the call names it, so a server's wildcard in the same call cannot push it out; a query that names a group holding deferred tools (`browser`, `devtools`, `cloud`) loads that group's tools, then those of an MCP server or extension of the same name (a `memory` server beside Haarness's memory tools), rather than every tool whose id or description holds the word; the browser group comes in the order a page needs it, so in a window of 64K or less, where all 24 of its tools wait, one load brings the tab, page and wait tools first. The answer names the matches past the twenty (in at most 2 KB, the rest counted) and, unless the chat already holds the most loaded tools it can, tells the model to load the ones it needs by exact id. With lazy loading on and a window above 64K, the browser keeps eleven tools in every request, about 2.2K tokens: `browser_tabs_open`, `browser_tabs_list`, `browser_tabs_focus`, `browser_navigate`, `browser_frames`, `browser_snapshot`, `browser_click`, `browser_fill`, `browser_press`, `browser_dialog` and `browser_screenshot`, which are also every browser tool their descriptions and errors tell the model to call. Its other 33 wait, about 6.3K tokens less in each request of a chat with a browser: 13 for working a page in the `browser` group (scrolling, waiting, selecting, hovering, history) and 20 for looking into it and moving files in the `devtools` group (scripts, console, network, traces, profiles, audits, uploads and downloads), each group one load in such a window. In a window of 64K or less all of them wait, and with lazy loading off all of them are sent. While schemas are deferred, the model is told where they come from in a hidden message stored with a turn, as the memory index is, and sent just before the prompt that opened that turn, so the person's words stay the last of it: each MCP server and extension with its count of deferred tools, then each group of Haarness's own (`browser`, `devtools`, `cloud`, `media` and so on), about ten tokens a line. Tools a turn has only because its prompt's words ask for them (`workflow`, memory, sessions, the managers) are left out, as they come and go turn by turn; those it has whatever the prompt says (the memory tools of a project with saved memory, all of them in Ultracode) are listed. The reminder is sent again only when that list changes (a server joins or leaves, a browser attaches) or a compaction leaves it out, and once, as a short line, when nothing is deferred any more; a load changes nothing in it, so the system prompt, the tool list and every earlier message stay byte-identical. Catalog estimates use deterministic serialized-schema bytes rather than claiming model-specific tokenizer precision.

Marketplace plugin sources accept `.` or `./` when the marketplace root is itself the plugin. Git sources (`github`, `url`, `git-subdir`) honour `ref` (a branch or tag) and `sha` (a full commit id, which wins), so `install` and `update` fetch exactly the pinned commit; a `url` source may also name a `path` inside the repository. Other relative sources must identify a safe in-marketplace path, while `git-subdir` must identify a real child path. Haarness materializes relative plugins into an owned cache, preserves internal symlinks, excludes `.git`, rejects symlinks that escape the plugin root, and never removes the registered marketplace when uninstalling a root-source plugin. Marketplace and plugin names are one folder name each: a name with `/`, `\`, `:` (on Windows `C:` names a drive), a control character, or `.`/`..` is refused.

Haarness starts a project's MCP servers in the background, when its server starts and for each server a configuration change adds or edits, so one slow to start (a first `npx -y` or `uvx` download) never keeps Haarness from opening: `haarness mcp ls` and Desktop's Settings → MCP servers show it as `connecting` until it has connected or failed. A message sent meanwhile, from the TUI, Desktop, `haarness run`, a schedule or an editor over ACP, waits for the servers still starting before it reaches the model, so it is offered their tools as a later message would be; Stop ends the wait. The servers an editor gives its ACP session hold up only that session's prompts; one of them that does not start is named in the reply to the next prompt. `haarness mcp tools`, `haarness mcp call` and the other requests to such a server wait for it too, the CLI up to 150 seconds. A server that failed holds up nothing, and a start you no longer need (the server disconnected or removed) stops with its process. **Reconnect** (or `haarness mcp reconnect`) during a start waits for it while it has run less than 30 seconds, and starts the server again once it has run longer, so a start that hangs can be retried without waiting out its limit. A local server that sets no timeout (`timeoutMs`, or `timeout` in a JSON entry) has 2 minutes to start; a remote one, and every other request, 30 seconds. A remote server's `url` reads its `${VAR}` and `${VAR:-fallback}` references from the environment once, when the server starts, as its `headers` and `env` do, whatever setting it comes from; what a variable holds is used as it is, so a `${OTHER}` inside a value (a branch name from CI, say) is never read and cannot put a key into the address. The server is started only when the `url` then names a web address (http or https) with a host. One that is not is shown as `failed` with one sentence, the same in `haarness mcp ls`, the TUI and Desktop (in the interface language there), that never holds the URL, which may carry a token: `Its URL names an environment variable that is not set: DOCS_HOST.` for `https://${DOCS_HOST}/mcp` while `DOCS_HOST` is not set (wherever in the URL the reference is), and `Its URL is not a web address (http or https) with a host.` for one such as `https:///mcp`. Nothing is sent anywhere for it, its headers helper and OAuth sign-in included, and `haarness mcp auth docs` refuses it with `MCP server "docs" cannot be reached.` and the same sentence. To fix it, correct the `url`, or start Haarness with the variable set. A tool that a server lists in a form MCP does not allow no longer fails the whole server. One whose only fault is an optional field (an `outputSchema` that is not an object, `annotations` of the wrong kind) is offered without that field and keeps the rest; one that cannot be read at all (no name, no `inputSchema`, or a `_meta` that is not an object, since that is where a tool is marked as one only its page calls) is left out, the server's other tools are offered as usual, and its status names what was left out, as a warning in the log does: `3 tools discovered; left out as not valid MCP tools: "broken"` in `haarness mcp ls` and the TUI, and quietly under the server's name in Desktop's Settings → MCP servers.

An MCP server's `env` and `headers` values may name a secret kept in the system's keychain instead of holding it: `"Authorization": "Bearer ${keychain:github-token}"`. Store it with `haarness mcp secret set github-token` (a hidden prompt, or standard input when piped; `haarness mcp secret remove` takes it out again), or in Desktop with the key toggle a secret-looking value offers in **Add MCP server**. Entries live under the service `haarness-mcp` with the entry's name as its account, reached through the system's own interfaces so a secret never passes through a command line or a script: the login Keychain on macOS, the Credential Manager on Windows (whose entries hold at most 2560 bytes), and the Secret Service of GNOME Keyring or KWallet on Linux, through `secret-tool` (from `libsecret-tools`) with the secret on standard input. A name starts with a letter or digit, then uses letters, digits, `.`, `_` and `-`. Haarness reads an entry only when the server starts (each lookup waits at most 10 seconds, or the server's connection timeout when shorter), once per entry, and never logs it; saving or editing settings keeps the reference as written, and comparing settings for a reload never reads the store, so an updated secret is used on the server's next start. An entry that is missing fails that server with “`${keychain:github-token}` is not in the Keychain; store it with `haarness mcp secret set github-token`”, and one the store refuses or cannot give says so, naming the reference and never a value; `${keychain:NAME:-fallback}` uses the fallback when the entry is missing or the store cannot be reached. A profile carries the reference and never the secret.

Who can read an entry depends on the store. On macOS an entry Haarness stores belongs to Haarness: another program, `security` included, has to ask you first, and a release signed with the same Developer ID keeps reading it after an update without asking (a development build, signed anew on each build, asks again); an entry you made yourself with `security add-generic-password -s haarness-mcp -a NAME -w` belongs to `security`, so the first read asks you to allow Haarness (choose **Always Allow**). On Windows any program running as you can read your Credential Manager entries, and on Linux any program in your session can read an unlocked keyring, as with the other secrets kept there. Name keychain entries only in settings you trust: Haarness sends a referenced secret wherever the settings say, to the URL in a server's entry or to the program it starts, so a project's settings that name `${keychain:github-token}` hand that token to the server they configure; project settings load only for a project you opened with its configuration on (see [Configuration](#configuration)).

MCP settings never show their credentials, wherever they are displayed (`haarness mcp get`, the TUI and Desktop settings, the model's `mcp_manage` tool): environment and header values, a password or user name in the server URL, credential-named query parameters such as `?api_key=`, and command arguments such as `--api-key VALUE`, `--token=VALUE`, `-H 'Authorization: …'` or a proxy's `user:password@proxy:3128` read `<redacted>`, while the host, path and other arguments stay readable. A setting saved back unchanged keeps the values it stands for; in edited arguments a hidden value stays with its own flag (`--token <redacted>` keeps the token wherever it moves), and one that cannot be matched without doubt is refused with a request to give it in full. A server that cannot be reached is named the same way in its status.

In Haarness an MCP tool is named `mcp__<server>__<tool>`, with the server's and the tool's names as they are written. A call reaches the server that lists the tool, with the tool's own name, so the tools of a server whose name holds `__` (`a__b` offering `d` as `mcp__a__b__d`) reach that server and not `a`. Two servers' tools whose names come out the very same (`a` offering `b__c` and `a__b` offering `c` are both `mcp__a__b__c`) are one tool, the first server's by name, and the log says so once. The tool settings in Desktop list a tool under the server that offers it.

Only the model sees an MCP tool under another name, and only when its own name holds a character providers refuse or is longer than 64, since a provider refuses a whole request over one tool name outside letters, digits, `_` and `-` (OpenAI, Anthropic and Bedrock take at most 64 of them). Each request to a provider then gives the tool a name of those characters, its other characters as `_` (`mcp__Docs Server__files.read` goes out as `mcp__Docs_Server__files_read`); when that name would be longer than 64, or another tool of the request, or of the tools it was chosen from, already has it (`Docs_Server` offering `files_read` beside `Docs Server`), the name keeps its start and ends with `_` and eight characters of a hash of the tool's own name. The calls and results of the chat's history go out under the same names, and what the model writes back is read back as the tools' own names: its calls, a Code Mode or `batch` step (stored with the steps' own names), a `load_tool` query, a workflow it writes, and a tool named in a workflow agent's `tools` or in an agent it creates with `agent_manage`; a pattern there (`mcp__Docs_Server__*`) matches the tools' own names, as everywhere else. Adding a server whose tool names come out as one already sent can move that tool's name (`Docs_Server` added beside `Docs Server` gives `Docs Server`'s tools the hash), which costs the chat one prompt-cache miss, so a script that names a tool should use its own name, which never changes. Everything else uses the tools' own names: permission rules and Always answers, `tool_availability`, an agent's tools, `lazy_tools.pin`, hooks (their matchers and payloads), workflows, transcripts, approvals, the API, Desktop and the TUI. A name providers take is sent as it is, so a request whose tools all have such names is unchanged.

An MCP tool's text, images and audio reach the model as its result. Its images, in an image block or embedded as a resource, are made ready the way `read` makes ready an image file: one larger than providers take (a full-page screenshot, say) is shrunk to at most 2000 pixels on its longest side, with the size the model sees it at on the line that stands for it (`[image/png image attachment, shown to you as 2000×1167]`), one of another type (BMP, TIFF, or HEIC on macOS) is converted, and one whose bytes cannot be read, or that is larger than the 64 MiB an image file may be, is named in the text instead. An image whose type is mislabelled (`image/jpg`) is read as what its bytes are, an SVG reaches the model as its text, and an image or audio of a type Haarness does not carry to providers (`audio/webm`) is named in the text with its size rather than attached; base64 broken over lines is read without the breaks. A result's media come to at most 10 MiB together, an image counted at the size it is sent: one past that is named in the text with its size, and the rest of the result reaches the model as usual. A resource the tool embeds in its result reaches it as a read of that resource does: its text, sent as text or as base64 of a text type, on lines of its own under a line naming it (`[notes://today: text/markdown]`), an image or PDF as an attachment, and anything else by its type and size, never as base64 text. As with a native tool, text past 50 KiB or 2,000 lines reaches the model cut, with a note that says where the whole of it was saved for the model to read with offset/limit or grep, or why it could not be saved (a full disk, a folder that cannot be written); the cut text comes either way. JSON written on one line, the whole text or a long line of it (under a heading, say, or in an embedded resource), is saved, and shown, laid out a value a line, with only spaces and line breaks added, so the file reads by line and every number and key stays as the server wrote it, and JSON that fits once laid out (written with wide indents, say) reaches the model whole, with no note. Indenting goes 32 levels deep, below which a container's values stay on its line, and where indenting every level would make the text more than four times as long (and longer than 50 KiB), all its lines of JSON counted together, lines are indented only as many levels as keep it within that, each value still on a line of its own, so a result laid out is never more than four times the size the server sent (or 50 KiB, when that is more), however deep its nesting and however many lines of JSON it holds. Any other long line fills the 50 KiB rather than being left out. A failure's text is cut the same way, and so is what Code Mode's `execute` returns: a string as its own text, so a long one reads back by line, and any other value as JSON laid out a value a line, or on one line when only that fits within the limits. The result's structured content and MCP App page stay whole; a workflow's `tool()` call and a Code Mode script get the whole text and the server's own metadata of that very call, even when an earlier call gave the same text (and a Code Mode call's saved file is removed once the script has it, since the model never sees that call), and `haarness mcp call` prints all of it. A tool that answers with structured content and no text (as one with an output schema may, or beside only an image, audio or a link) has that content passed on as JSON text, to the model and to a workflow's `tool()` call alike; a failure with no text at all says which tool failed. A tool that ran is not reported as failed because its server shaped the answer wrong: an empty answer (`{}` or `[]`, as a REST API's 204 comes back) is a result with nothing in it, and a content block that is not valid MCP (an image without its type, a block of a type MCP does not define) is named in its place (`[image content, left out: it is not valid MCP content]`), the rest of the result kept. An `isError` that is not a boolean counts as a failure unless it reads `false`, and an answer with none of a result's fields (`{"error": "quota exceeded"}`) still fails the call. Structured content that uses a name Haarness fills itself in a result's metadata (`attachments`, `diffs`, `mcp_app`) is kept under `structuredContent` instead, so a tool cannot add media, file changes or a page by naming them. A tool that an [MCP App](https://modelcontextprotocol.io/extensions/apps) marks as one only its own page calls (`_meta.ui.visibility: ["app"]`) is left out of the model's tools, `haarness mcp tools` and workflows; a visibility list naming neither `model` nor `app` counts as both.

When a connected server declares resources (documents, records and other data it exposes beside its tools), the model gets two more tools: `mcp_resource_list` lists the resources and resource templates of one server, or of every server that has resources, each entry naming the server to read it from, and `mcp_resource_read` reads one by server and URI. They are offered only while such a server is connected (or reconnecting with the same settings), so a session whose servers expose tools only keeps the tool list it had, and with it its prompt cache; with lazy tools on they load like other MCP schemas. A read returns text as text, cut with a note that says where the whole of it was saved when it is long (as other tools' output is), images and PDFs as attachments for models that take them (at most 10 MiB per read), and other binary content by its type and size, never as base64 text. Content a server sends as base64 that is text (`text/*`, JSON, XML, YAML, CSV, an SVG and the like) is read as UTF-8 text, up to 10 MiB of it, and a type is matched whatever its letter case and parameters, so `IMAGE/PNG; charset=binary` is attached as a PNG; an image labelled with a type Haarness does not attach (`image/jpg`) is attached as what its bytes are, and base64 broken over lines is read without the breaks. A long resource's JSON on one line is laid out a value a line before it is cut, as an MCP tool's text is. A read or listing of a server that is not connected, or declares no resources, names the servers that do. A server whose tools a rule or setting takes away entirely (`"mcp__docs__*": "deny"`, or `"mcp__docs__*": false` under `tools`, for the chat or its agent) keeps its resources from the model too: a listing of every server leaves it out without asking about it, a read naming it is refused, and with no resource server left the two tools are not offered. A rule about one of its tools leaves its resources alone. A listing or read waits as long as the server's connection timeout (`timeoutMs`, or `timeout` in seconds in a JSON entry; 30 s by default) and then fails saying so; Stop ends it at once. Either way the server is told a read was cancelled. Listing a server's prompts and getting one (`haarness mcp prompts`, `haarness mcp prompt`, `GET /v1/mcp/{name}/prompts` and `POST /v1/mcp/{name}/prompts/{prompt}`) wait as long and fail the same way; the server is then told to stop getting the prompt, and a listing nobody waits for any more holds up none of that server's later requests. Requests to one server go out in the order they come. A tool call, read or prompt is then answered as soon as the server answers it when the server answers over a stream (a local stdio server, a legacy SSE server, or a Streamable HTTP server that answers with an event stream), so a slow one holds up no other request to that server; a Streamable HTTP server that answers each request with plain JSON is still answered one request at a time, and listings always run one after another. Both tools run without asking unless a permission rule says otherwise; their permissions are `mcp_resource_list` (the server name) and `mcp_resource_read` (`<server>:<uri>`), described under [MCP resources](PERMISSIONS-AND-EXECUTION.md#mcp-resources). Desktop rows read “Read an MCP resource `docs://setup`” and “Listed MCP resources `docs`”; the TUI names the tool with the resource or server beside it.

A person can mention a resource too: typing `@` in Desktop's composer (or the TUI's) lists the resources of the connected servers after agents and files, and picking one adds it to the message, where only its address waits until the message is sent. The server then reads it from its MCP server, as `mcp_resource_read` would, and the message carries what was read: a block under `MCP resource: <name> · <server>:<uri>` with the text (cut past 50 KiB, and past 128 KiB for all of a message's resources, with a note that says where the whole was saved, or why it could not be; JSON on one line is laid out a value a line first, and comes whole when it then fits, and a long line under a heading comes in part rather than not at all) and images and PDFs as attachments. All of a message's reads get 10 s together. A person's own pick is never asked about, as attaching a file is not, and no `PreToolUse` hook runs for it (it is no tool call), but the rules still apply, those of the agent the message runs under (the one it or its command names, else the chat's): a deny for `<server>:<uri>`, or a server whose tools are all taken away (and whose rows the `@` lists leave out), keeps the resource from the message. A message sent while a turn runs, steered or queued, may join that turn or start one of its own, so a deny under either the running turn's agent or the chat's keeps it out, and the `@` lists then leave out the servers either takes away. The rules are those when the message arrives: a known limit is that a queued message keeps what was read even if the chat's agent changes before it runs. One that is not read (its server gone, the read failing or too slow, a rule) is named in the message as not read, with the reason, and the rest of the message goes as typed. The list is asked for the first time `@` opens in a project, each server on its own and off the typing path, and kept for a minute; at most 50 rows, matched by name, each server's below the rows already shown. In the TUI the rows read `@setup   Setup guide · docs` under **files · agents · resources**; a pick is a `[@setup]` chip in the prompt that Backspace removes and drafts and prompt history keep, and it is sent as `@setup` in its place in the sentence plus the mention, while the prompt stays live and says **Reading @setup…**. Only a chip a TUI picked is read: the TUI keeps its picks beside its history, drafts and stash (`tui-resource-picks.json`, forgetting those no saved prompt names), so a chip recalled after a restart is still read. One it does not know (picked on another computer, or forgotten) is not sent: it comes back to the prompt as plain `@name` with **Pick @setup again to include it**, the cursor right after it and its `@` list open with that resource highlighted (even below a project file of the same name), so one Enter picks it again, unless you move in the list first; Esc closes the list (rows that come later leave it closed), and Enter then sends the text as it is. Composer text that leaves another way (a question's answer, a `!` command, a queued message's edit) carries a pick as its `@name`. Text from elsewhere (a prompt piped to `haarness run`, an editor over ACP, a scheduled prompt) is sent as the text it is and nothing is read. The transcript shows the sent message's resource as `@setup`, or `@setup (not read): <reason>`. See [Desktop](DESKTOP.md#prompt-context) and the [API](API.md).

A local (stdio) server answers one JSON message per line, and one message may hold up to 64 MiB, so results of 20 MB and more pass. A server whose message passes that (one stuck writing without ever ending its line) is stopped with its whole process tree before it can fill memory: its status reads "Its reply was larger than 64 MB, so Haarness stopped it. Reconnect it to use it again.", whether that happened while it started or later, and a tool call, resource read or prompt request waiting on it ends with `MCP server "<name>" sent a reply larger than 64 MB, so Haarness stopped it. Calling it again fails until the user reconnects it.`, so the model tells you instead of trying again. Haarness does not restart such a server on its own, for a later call (which gets the same answer) or on a configuration reload that leaves its settings as they were; **Reconnect** in Settings → MCP servers or `haarness mcp reconnect <name>` starts it again, as does an edit of its own settings. The log names the server and the limit, never what it sent.

Haarness tells every MCP server it connects to that it renders [MCP App](https://modelcontextprotocol.io/extensions/apps) pages (the `io.modelcontextprotocol/ui` extension), unless that server's interactive apps are turned off with `"apps": false` in its entry (Desktop's **Interactive apps** switch writes it; on is the default and is saved as no key). A server with its apps off is a plain MCP server to Haarness: it is not told pages render, its results carry no page, its `ui://` pages are not served, and changing the setting reconnects it once the configuration reloads. Otherwise a server may pair a tool with a `ui://` page (`_meta.ui.resourceUri`, or the older `_meta["ui/resourceUri"]`). The model, workflows and the TUI still get the tool's text; a successful result of such a tool also carries `mcp_app` in its metadata, beside its structured content: the server, the page's URI, the tool as declared and the whole `CallToolResult` for the page (images, audio and binary resources are left out of that copy past 512 KB, and a result still larger is left out with `result_too_large: true`). Haarness Desktop shows the page under the tool's row (see [Desktop](DESKTOP.md#mcp-app-pages)); the TUI says under the row that the tool has an app to open in Desktop. A page cannot yet call tools, change what the model reads, download files or go full screen.

The commercial extension boundary is provider-neutral. Remote MCP authorization uses only public OAuth metadata discovery, authorization code + PKCE, optional dynamic client registration, and owner-only local credential storage. Haarness contains no company-internal identity broker, authentication transport, hostname, marketplace, or service dependency. When the browser comes back from the provider, its page says the authorization was received, or, when the provider refused it (`error=access_denied`) or sent no code, that the sign-in did not finish, with the provider's own description as plain text; it names no particular app, and the one that started the sign-in (`haarness mcp auth`, Desktop, the TUI) reports how the rest of it went.

## Providers

Connecting a provider is one flow everywhere. In the TUI, `/connect` (alias `/login`) opens a picker of every provider with how it can be connected; choosing one either asks for a key (masked, with the console link and the environment variable that also works) or signs in: ChatGPT, xAI, GitHub Copilot and Haarness Cloud open the browser, poll the daemon and land in the model picker when the browser comes back. The TUI's checks run beside its loop, so a server that stops answering never holds up keys; once checks have gone unanswered for five seconds, or twice in a row, the waiting row reads *Can't reach the server · still waiting* and the sign-in keeps going, and only 20 seconds without an answer, or the server refusing the check, ends it. Esc leaves at once and tells the server to stop waiting; so do giving up after those 20 seconds and Retry, for the sign-in they leave, and Esc from a failed sign-in is back at the providers without asking the server again. xAI and GitHub Copilot also show a code to enter, and every sign-in offers a code method for SSH sessions and remote servers. `/connect openai` skips the picker; `/providers` remains the manager for disconnecting, custom endpoints and the Router. With nothing connected the picker opens on launch and the home screen says so; `HAARNESS_NO_CONNECT_PROMPT=1` suppresses the launch prompt. Desktop opens the same dialog on first run (see the [Desktop first run](DESKTOP.md#first-run)), from the composer's "Connect a provider" pill, and from Settings → Providers; it uses the management API, so it also works against a remote server, where the device-code method replaces the browser callback. The sign-in issuer can be pointed at a fixture with `HAARNESS_OPENAI_OAUTH_ISSUER` (and `HAARNESS_OPENAI_OAUTH_CALLBACK_PORT`), which is how `scripts/test-tui-connect.sh` and the Desktop e2e suite exercise the OAuth handshake without OpenAI. A debug build also sends ChatGPT requests to a fixture named by `HAARNESS_OPENAI_CODEX_ENDPOINT` (a URL ending in `/responses`), so the backend's refusals can be tested end to end; a release build ignores it. Any web page can send a request to a sign-in's local callback port (ChatGPT's is fixed at 1455), so the ChatGPT, Haarness Cloud and MCP sign-ins end only on a return that carries the `state` of the authorization page Haarness opened, with a code or the provider's error; any other request gets `400` or `404`, never ends the sign-in or words its error, and the sign-in keeps waiting until its usual timeout. Each connection is read on its own, so idle ones (a page's preconnect, a browser's spare socket) do not hold up the real return, and one that fails before it is accepted (its client reset it, or no file descriptor was free) ends only itself, not the sign-in. A sign-in whose port could take no connection at all says why when it times out. A sign-in link a server sends (an MCP server's authorization page; the verification page of an xAI, GitHub Copilot or Haarness Cloud device code) is shown and opened only when it is http or https: a `file:` link or an app's own scheme would open a local file or start an app, so it stops the sign-in with `MCP server "name" sent a file: sign-in link; only http and https links open` (or the device-code equivalent). What is printed and opened is the parsed address, and a device code with control characters stops the sign-in too, so nothing a server sends can write escape sequences to the terminal.

Provider environment variables override stored credentials: `OPENAI_API_KEY` and `ANTHROPIC_API_KEY`. Native Gemini checks `GOOGLE_API_KEY`, `GEMINI_API_KEY`, then `GOOGLE_GENERATIVE_AI_API_KEY`, in that order, before falling back to a stored `gemini` credential. `haarness auth login openai` implements a public-client PKCE browser flow, while `--method headless` uses its ChatGPT device-code flow; neither installs Codex nor requires registering a separate OpenAI app. `haarness auth login xai` implements the RFC 8628 SuperGrok device flow, and `haarness auth login github-copilot` implements GitHub's device flow with its public-client authentication and API headers. Access, refresh, expiry, and ChatGPT account records use typed `auth.json` fields. Haarness refreshes ChatGPT five minutes and xAI two minutes before expiry, coalesces concurrent refreshes, persists rotated tokens (a request stopped mid-refresh returns at once while the refresh still saves, so the next one never sends a spent refresh token; a refresh gives up after 30 seconds without an answer, and an exiting process waits up to 5 seconds for one still running; a refresh the sign-in server answers with 429 or 5xx spends no token and is tried again like a busy provider), scopes ChatGPT requests with its account/residency headers, and uses an inter-process compare-before-write guard so a late refresh cannot undo logout or re-login. Anthropic/Claude and Gemini use API keys because built-in subscription OAuth is unavailable for those providers; `haarness auth login anthropic` and `haarness auth login gemini` therefore prompt for a key. A running server reads native and compatible-provider credentials live, so login/logout and refreshed tokens do not require restart. What each credential can run is discovered rather than assumed: an OpenAI API key lists the public `/models` catalog, and a ChatGPT sign-in reads that account's own Codex catalog, which carries the models the subscription serves, the reasoning tiers each accepts, hidden internal models, and retirement notices. Pickers offer only the listed, non-retiring models; a model outside the account catalog fails before the request with the available alternatives, and provider error bodies (including the ChatGPT backend's `detail` field) are surfaced instead of a bare HTTP status.

The `read` tool returns UTF-8 text normally and exposes PDF, image, audio, and
video files as provider-visible attachments instead of decoding binary bytes as
text. Text is read a line at a time, so a file of any size, or one with a line
that never ends (a minified bundle, a JSON dump), holds only what is shown: a
line longer than 2000 characters shows its first 2000 and ends in
`… (line truncated to 2000 characters)`. One read returns at most 2000 lines or
50 KB, whatever `limit` asks, and then ends with `(stopped at 50 KB; read on
with offset=N)` (or `2000 lines`); a read whose `limit` (2000 when none is
given) ends before the file does ends with `(more lines follow; read on with
offset=N)`. An offset at or past the end returns `(the file has N lines, so
offset M is past its end)` instead of nothing. Text that is not UTF-8 (a
Latin-1 file) shows `�` for what does not decode, with a note that `edit`
cannot change it and `write` would replace those bytes (`edit` and `multiedit`
refuse it as not UTF-8 text). A file with a NUL byte in its first 8 KiB counts
as binary data: its lines are shown only when they are UTF-8, and a read that
meets one that is not is refused (`… holds binary data, not text`). A folder, pipe or device is refused instead of waited on. `write`, `edit`, `multiedit` and `apply_patch` look before they open a path too: a pipe, socket or device there, or a link to one, is refused in the same words (`… is not a regular file`), so a call never waits for a pipe's other end (a reader to write to, a writer to read from) or reads `/dev/zero` without end; the file is checked again once it is open, so a pipe put in its place meanwhile is refused too. A new file, and a file a link leads to, are written as before. A
`read` of a name that is not there, when exactly one file in that folder has the same name once
each no-break space (U+00A0, U+202F) counts as a space, reads that file: macOS names screenshots
and recordings with U+202F before AM or PM, so `Screenshot 2026-11-05 at 10.00.00 PM.png` typed
with a plain space opens the screenshot. The call is then judged as a read of that file, by its
real name, for rules, secret files, folders outside the project and `PreToolUse` hooks (which see
that name in `tool_input.path`, also after one rewrites the input); two such files, or a folder,
leave the name not found, and `write` and the other tools keep the name they are given. Since
`read` shows lines without their `\r`, in a file whose lines mostly end in CRLF
`edit` and `multiedit` give an `old` of several lines those ends when it does
not occur as written (one that does, a stretch of LF lines, keeps its own), and
the lines `new` adds end as the line `old` is found in does: CRLF there, LF in
an LF stretch or a CSV cell holding bare LF; two matches still refuse the edit.
An `edit` whose `old` is empty is refused with a pointer to `write` (an empty
file still takes its first text that way). Direct prompt attachments use a 20 MiB aggregate limit; Gemini retains
its 10 MiB aggregate adapter budget for inline request overhead. OpenAI,
Anthropic, and Bedrock accept PDF/images; Gemini accepts PDF/image/audio/video.
OpenAI-compatible Chat endpoints receive their native file, image, or MP3/WAV
shape where available, but the selected gateway and model remain authoritative.

`webfetch` reads one HTTP or HTTPS address and turns an HTML page into Markdown,
leaving out its scripts, styles and embedded frames. An address written without a scheme
(`docs.rs/serde`, `localhost:3000/api`) is read over https, or over plain http when it names
this computer or a private network address, and the permission rules meet it as that address.
It asks for a page as a reader's client does: the page as Markdown where the site offers it,
else text or HTML, in English, compressed with gzip, deflate, brotli or zstd, which it unpacks
(also when a server compresses a page unasked). Text is read in the character set the response,
its byte order mark, an HTML `<meta>` or an XML declaration names, else as UTF-8 (windows-1252
for bytes that are not). A PDF or an image (PNG, JPEG, GIF, WebP) is saved and attached for the
model, as `read` attaches one; any other file is saved, and the result says where. A page that
holds almost no text without JavaScript says so and where else to read it. Reading stops as soon
as a response passes 6 MiB, also when the server sends no length or a wrong one, or when a small
compressed body unpacks past it; a server that does not accept the connection within 20 seconds,
or a fetch that has not finished after 60, ends with an error, and Stop ends it at once.
A failed fetch says what happened and what to try, in plain words: the status a server answered
with and what it means (with the error page's title or the start of an API's error text), a
bot check (Cloudflare, Fastly, Vercel, AWS WAF, DataDome, HUMAN, Akamai) that only a browser
passes, a name that does not resolve, a connection refused or cut, or a certificate that is
not valid; for the sites agents read most (Stack Exchange, npm, PyPI, crates.io, GitHub) it names
the API or raw address that has the same content.

`image_generate` and `video_generate` are lazy, side-effecting tools that always
require the `media_generate` permission unless an explicit later rule allows
them. Image generation uses `HAARNESS_IMAGE_GENERATE_URL`, or the OpenAI Images
endpoint when `OPENAI_API_KEY` is present. Video generation uses
`HAARNESS_VIDEO_GENERATE_URL`. Custom endpoints must be HTTPS (exact loopback
HTTP is accepted), receive only `HAARNESS_MEDIA_API_KEY` when configured (the
OpenAI key is reserved for Haarness's implicit OpenAI Images endpoint), and must
return JSON with a `b64_json`, `base64`, or `data` field plus an optional `mime`, `mime_type`, or
`mimeType`. The response is read up to 72 MiB and refused beyond that, whether
or not it declares its length. Generated bytes are MIME-signature checked, capped at 50 MiB, and
written collision-safely under ignored `.haarness-chat-attachments/` files.

The cloud transports are first-class rather than compatibility labels. Azure uses `AZURE_OPENAI_BASE_URL` or `AZURE_RESOURCE_NAME`, then `AZURE_OPENAI_API_KEY`/`AZURE_API_KEY`, a stored `azure` credential, or `az account get-access-token`. Vertex uses `GOOGLE_VERTEX_PROJECT` (with the usual Google project aliases), `GOOGLE_VERTEX_LOCATION` (default `global`, where current Gemini models are served), an explicit Google access token, a stored `google-vertex` credential, or the `gcloud` application-default/user access-token commands. A Vertex API key (`GOOGLE_VERTEX_API_KEY`, or a stored key) goes in the `x-goog-api-key` header instead of `Authorization`, and needs no project: with none set, requests go to the global `aiplatform.googleapis.com/v1/publishers/google` endpoint. A pasted Vertex key is checked before it is saved by counting the tokens of a one-word prompt, which costs nothing; a key Vertex refuses is not saved. Copilot uses its device login or `GITHUB_COPILOT_TOKEN`/`GH_TOKEN`/`GITHUB_TOKEN`. Its account's `/models` catalog decides what the picker offers: models the account's policy turns off are left out, each model's reasoning levels are the ones its entry lists, and each request goes to the API its entry lists, Chat Completions when it has it (Claude, Kimi) and Responses otherwise (the GPT-5 and later, Grok and MAI families). A request that only carries tool results back is sent as agent-initiated, so a turn's tool rounds do not each count as a premium request. A model the account's plan leaves off fails with a message pointing to the account's Copilot settings, and an account without a Copilot plan is told so instead of being asked to sign in again. Bedrock uses `AWS_BEARER_TOKEN_BEDROCK`, a stored `amazon-bedrock` bearer credential, environment access keys, or the selected `AWS_PROFILE` (else `default`) as the AWS CLI reads it: static keys from `~/.aws/credentials` or `~/.aws/config` (`AWS_SHARED_CREDENTIALS_FILE`, `AWS_CONFIG_FILE`), the profile's `credential_process`, or, for an IAM Identity Center (SSO) profile, an assumed role or a web identity, `aws configure export-credentials`, which needs the AWS CLI and a current `aws sso login`. Such a profile makes Bedrock read as connected when `AWS_PROFILE` names it or once it has given credentials, so an AWS setup made for other tools does not become a chat's default model. Temporary credentials are kept until shortly before they expire and read afresh when Bedrock calls them expired. Requests stream through Bedrock ConverseStream, signed with the API key as a bearer token or with SigV4, in `AWS_REGION`/`AWS_DEFAULT_REGION`, else the profile's `region`, else the region a short-term API key was made for (it works nowhere else), else `us-east-1`; a configured `bedrock-runtime.<region>` endpoint signs for its own region. A model that AWS lists as taking tools only on Converse (Llama 3.1, 3.3 and 4, Mistral Large, Pixtral Large, Writer Palmyra X4 and X5), or that refuses tools on ConverseStream, gets its tool turns answered whole through Converse. A model named by its own id where Bedrock runs it only through an inference profile (`anthropic.claude-haiku-5-5`, as AWS's docs write it) is asked through that profile. Claude 5.5 (Fable and Mythos from 5.1) thinks on Bedrock whatever the request says and binds each thinking block to everything before it, so each block goes back where Claude wrote it and requests ask Bedrock to drop a block whose prompt has changed, as they ask Anthropic's API; a request Bedrock still refuses over replayed reasoning is asked once more without it. A forced tool choice a model refuses is asked unforced. Once connected, the picker lists the region's chat models from Bedrock's own model list, each under the id a request needs: the model's own where it runs on demand, else its global cross-region inference profile, else the one for the region's geography (`us.`, `eu.`, `apac.`). Names, output limits, image support and reasoning levels come from that list; prices are the model's list price (a regional profile can cost about 10% more); models that take cache points get them on the tools (Claude), system prompt and newest turn. A pasted key is checked against the model list before it is saved. ECS/EC2 instance metadata is not read: Haarness does not contact metadata endpoints implicitly; a `credential_process` can supply such credentials.

The `OPENAI_COMPATIBLE_*` family configures the legacy compatible endpoint. Custom providers can use the OpenAI Chat Completions, Anthropic Messages, or Gemini GenerateContent wire protocol, with the same tool, structured-output, reasoning, media, cancellation, usage, and error transforms as the corresponding native provider. First-class OpenAI Chat Completions presets also recognize `GROQ_API_KEY`, `MISTRAL_API_KEY`, `XAI_API_KEY`, `DEEPSEEK_API_KEY`, `TOGETHER_API_KEY`, `FIREWORKS_API_KEY`, `OPENROUTER_API_KEY`, `CEREBRAS_API_KEY`, `SAMBANOVA_API_KEY`, `NVIDIA_API_KEY`, `ZAI_API_KEY`/`ZHIPU_API_KEY`, `DEEPINFRA_TOKEN`/`DEEPINFRA_API_KEY`, `HF_TOKEN`, and `PERPLEXITY_API_KEY`. Built-in providers and a small documented fallback catalog remain visible before connection; after a key is configured, Haarness replaces fallbacks with authenticated model discovery when that provider supports it. `haarness auth set` writes owner-only typed API records to `auth.json`; legacy string records remain readable. Each API key also records the address it was saved for, and a provider only a project defines is sent a key only at that address (see [Saved keys and project providers](CONFIGURATION-SCOPES.md#saved-keys-and-project-providers)). An empty `auth.json`, or one holding only white space, holds no keys. A damaged one makes lookups fail with a message naming the file; the next saved key first copies it beside itself as `auth.json.unreadable-<milliseconds>`, readable by you only, then starts a new file. One that cannot be read at all, such as one whose permissions shut you out, is never replaced: saving fails with a message naming the file.

`haarness provider add` and `haarness provider remove` manage custom definitions without putting API keys in the config. For example:

```bash
haarness provider add local-vllm --url http://127.0.0.1:8000/v1 --no-auth --model my-org/my-model
haarness provider add company-claude --url https://models.example.com/anthropic/v1 --protocol anthropic-messages --api-key-env COMPANY_MODELS_KEY --model company-sonnet
haarness provider add company-gemini --url https://models.example.com/gemini/v1beta --protocol gemini-generate-content --api-key-env COMPANY_MODELS_KEY --model company-flash
haarness provider add company-azure --url https://example.openai.azure.com/openai/v1 --protocol azure-openai --api-key-env AZURE_OPENAI_API_KEY --model deployment-name
haarness provider add company-vertex --url https://us-central1-aiplatform.googleapis.com/v1/projects/example/locations/us-central1/publishers/google --protocol google-vertex --api-key-env GOOGLE_OAUTH_ACCESS_TOKEN --model gemini-2.5-pro
haarness auth set company-claude
```

Use `--project` to write the definition into the project's configuration instead. `--header NAME=VALUE` adds a validated request header; quote `--header 'Authorization=${COMPANY_MODELS_TOKEN}'` to resolve its value from the environment without storing the secret. Cleartext `http://` custom-provider URLs are accepted for this computer and its local network only: loopback, private (10/8, 172.16/12, 192.168/16), link-local and shared (100.64/10, Tailscale) addresses, IPv6 unique-local and link-local addresses, and names only a local network resolves (a single label such as `gpu-box`, or one ending in `.local`, `.lan`, `.home.arpa`, `.internal` or `.ts.net`); an address on the internet needs `https://`, so a key never crosses it unencrypted. An address is saved the way people mean it: without spaces or trailing slashes, with `https://` (or `http://` on the local network) when it names no scheme, and without an endpoint's own path pasted with it (`…/v1/chat/completions` is saved as `…/v1`; an Anthropic-compatible `…/v1/messages` as `…/v1`). Before a definition is saved (`haarness provider add`, the terminal's **Custom endpoint** form and Desktop's **Custom provider**), Haarness asks the address for its models, with the key when one is given: an address with no API at it whose `/v1` answers is saved with `/v1`, and what will not work is said then rather than on the first chat: nothing answering like an OpenAI-compatible API, a server that could not be reached, a refused key, or a listed model the server does not serve. The check never refuses to save. A chat sent to an address with no chat API (a 404 or 405 that names no model) says which address and that its base URL usually ends in `/v1`. A Chat Completions server that refuses `stream_options` is asked once more without it; one that answers without streaming has its reply read whole; and a tool call whose arguments are not JSON is dropped, the calls beside it run, and the model is asked again, rather than the turn failing. Arguments sent empty count as `{}`. An Anthropic-compatible base URL follows Anthropic's SDK convention, as `ANTHROPIC_BASE_URL` does: `/v1/messages` is added to a base that names no version, so the addresses services document for Claude Code (`https://api.z.ai/api/anthropic`, `https://api.deepseek.com/anthropic`) work as given. Custom endpoints speak OpenAI Chat Completions, Anthropic Messages or Gemini GenerateContent; `openai-responses` is refused with that advice. Adding, removing, or changing a provider definition hot reloads a running workspace server after active work becomes idle, including a refreshed automatically discovered model catalog. Credential login, logout, and refresh also apply live to configured model IDs. Haarness does not include company-internal identity brokers, endpoints, provider names, or credentials.

The same portable adapter includes Moonshot AI, SiliconFlow (global and China), Nebius Token Factory, Requesty, NovitaAI, Ollama Cloud, Llama API, ModelScope, Upstage, DigitalOcean Gradient AI, Weights & Biases, and Chutes. Their conventional variables are `MOONSHOT_API_KEY`, `SILICONFLOW_API_KEY`, `SILICONFLOW_CN_API_KEY`, `NEBIUS_API_KEY`, `REQUESTY_API_KEY`, `NOVITA_API_KEY`, `OLLAMA_API_KEY`, `LLAMA_API_KEY`, `MODELSCOPE_API_KEY`, `UPSTAGE_API_KEY`, `DIGITALOCEAN_ACCESS_TOKEN`, `WANDB_API_KEY`, and `CHUTES_API_KEY`. Each one's own `/models` list decides what the picker offers once connected (SiliconFlow is asked for its chat models only), with image, embedding, guard and speech entries left out; the few models Haarness ships for each are shown only until that list is first read.

## Interface language

Interface language defaults to English regardless of the OS locale. Use `/language` in TUI or Desktop, or Desktop Settings → General → Language. See [supported languages and translation behavior](../locales/README.md).

## Configuration

Global configuration lives in `~/.config/haarness/` on every OS, including macOS (`$HAARNESS_HOME/config` when `HAARNESS_HOME` is set, otherwise `$XDG_CONFIG_HOME/haarness` when that is set). Haarness writes `haarness.json` there (`haarness.jsonc` is read too); an existing `config.toml` beside it is still read and accepts the same sections. The terminal UI reads its `[tui]` settings from that `config.toml`; settings it once kept in `~/Library/Application Support/dev.haarness.haarness` on macOS still apply until the shared file sets them. Project configuration lives in `haarness.json` or `.haarness/haarness.json` (either may be `.jsonc`) and, like project integrations, loads automatically in Desktop, TUI, CLI, and SDK-launched servers. See [Configure Haarness](https://haarness.ai/docs/cli/configuration) and [configuration scopes](CONFIGURATION-SCOPES.md). CLI flags override project configuration, which overrides global configuration. A team or device management can ship a read-only system folder below the global configuration, named by `HAARNESS_SYSTEM_CONFIG_DIR` ([system folder](CONFIGURATION-SCOPES.md#system-folder)); `haarness doctor` shows it. To use only global configuration, pass `--disable-project-config` or set `HAARNESS_DISABLE_PROJECT_CONFIG=1`. This opt-out also skips project commands, agents, skills, hooks, MCP servers, extensions, workflows, and instruction files. Individual disabled features and ordinary tool permissions still apply. The old `--trust-project` flag remains accepted for compatibility. The agent always asks a person before changing a file Haarness takes permissions, hooks, MCP servers or providers from (`haarness.json`, `.haarness/config.toml`, `.mcp.json`, the global configuration folder's `config.toml`, extensions and prompt files, the system folder), even under `"edit": "allow"`, Auto or `--yolo`; see [Haarness's own configuration files](PERMISSIONS-AND-EXECUTION.md#haarnesss-own-configuration-files).

### The chat home

`haarness --workspace <folder> --chat-home …` makes that folder the computer's chat home: the folder whose server holds the chats that have no project, each in a folder of its own inside it (Desktop starts it as `haarness --workspace "<app data>/Chat folders" --chat-home desktop`). The flag needs `--workspace`, and the folder must be a folder of Haarness's own: one already registered as a project, containing a registered project, inside another chat home, or a Git repository's own folder is refused. Any folder inside a chat home (such as a chat's own `<date>/<name>` folder) is also refused registration as a project, and older registry entries inside a chat home are left out of project catalogs, remote routing and remote attention. The folder is registered as a project of its own, even inside a Git repository, and stays the chat home when a later command names it without the flag; besides the registry, `chat-home.json` in the data folder names it, so a Haarness from before chat homes that rewrites the registry does not make it a project again. Every command there runs without project configuration, as with `--disable-project-config`, and every chat there works in a folder of its own: one named when it is created, else a new `<today>/chat-<id>` folder, whoever creates it (a schedule made in a chat runs there too). It is no project: `desktop projects`, `worktree list`, the project lists of the API (`/v1/projects`, `/v1/workspaces`, `/v1/host/projects`) and other computers leave it out, the database of a Haarness from before workspaces moves to the first project rather than to it, and `haarness stats` and `insights` count its chats as "Chats without a project". What a chat's own folder means for its tools, permissions and Undo is in [Permissions and execution](PERMISSIONS-AND-EXECUTION.md#a-chats-own-folder).

The example below uses the TOML form. In `haarness.json` the same sections are JSON objects, for example `{"defaults": {"provider": "openai", "model": "gpt-5.6"}}`.

```toml
[defaults]
provider = "openai"          # used when a new thread does not name one
model = "gpt-5.6"
small_model = "openai/gpt-5.4-mini" # chat titles and, for chats on its provider, Auto's reviewer
agent = "build"
reasoning_effort = "medium"  # none|minimal|low|medium|high|xhigh|max (see below)
ultracode = false             # durable default for newly created sessions
output_style = "concise"      # concise|explanatory|formal|minimal, or an output-styles/<name>.md file
approval_mode = "auto"        # auto|review|yolo: the mode of a chat with no setting of its own; review in any file wins, a project's yolo is ignored

[tui]
language = "en"               # Explicit UI language; /language opens the 17-language picker
background_mode = "auto"      # auto|theme|terminal

[tui.keybinds]
models = "F2"                 # rebindable actions as /keybinds lists them; "none" unbinds

[tui.statusline]
command = ["my-haarness-status"] # receives JSON on stdin and HAARNESS_STATUS_CONTEXT
                              # shows its first line with text once escape sequences are left out
refresh_ms = 2000
timeout_ms = 5000

[permissions]
# Decisions are allow|ask|deny (any letter case); later rules override earlier ones, in the
# order written (tool-wide entries first, then the [permissions.<tool>] tables), except that
# a "*" key reads first in each.
# The defaults allow tools, while external directories, secret
# `.env` reads, agent switches, generated media, repeated identical
# calls (doom_loop) and websites in your Chrome (browser_site) ask. `edit` governs write, edit, and
# apply_patch together; legacy write/apply_patch spellings remain aliases.
edit = "ask"
[permissions.external_directory]
"~/Downloads/*" = "ask"       # ~ and $HOME expand in permission patterns
'/srv/out\*/*' = "allow"      # in a path rule \* and \? are a literal * or ? (not on Windows)
[permissions.bash]
"git status*" = "allow"
"git push*" = "ask"

# Optional guardrail; omit it for the unbounded default.
# [tools]
# max_rounds = 64

# Individual tool policy. Project values extend/override trusted global values;
# live TUI/API overrides are workspace-scoped and persist in the local DB.
[tool_availability]
# webfetch = false
# mcp__github__delete_repository = false

[lazy_tools]
mode = "auto"               # off|auto|always
min_saved_tokens = 2048     # auto-mode threshold; small contexts lower it
pin = []                     # exact ids or '*' wildcard patterns

[compaction]
enabled = true              # false disables automatic compaction; /compact remains available
threshold = 0.85            # optional early trigger, 0 < threshold <= 1
tail_turns = 2              # recent user turns kept verbatim after the summary when they fit; the latest request always is
preserve_recent_tokens = 24000 # upper bound; also capped to half the model-safe input, less instructions and tools
# reserve_output = 32000    # optional extra reserve; model output metadata is always honored

# Built-in language servers are enabled by default and start lazily only for
# matching files. Missing executables fail open and appear as missing in /status.
[lsp]
enabled = true               # false disables every language server
builtins = true
diagnostic_timeout_ms = 2000
request_timeout_ms = 10000

# Disable one built-in without disabling the rest.
[lsp.servers.rust]
enabled = false

# Or add/replace a server. Commands are argv arrays and never use a shell.
[lsp.servers.acme]
command = ["acme-language-server", "--stdio"]
extensions = [".acme"]
environment = { ACME_MODE = "workspace" }
initialization = { diagnostics = true }
[lsp.servers.acme.language_ids]
acme = "acme-language"

# Formatting is opt-in. Enabling it activates installed built-ins; unavailable
# commands are skipped. Formatters run after write/edit/apply_patch and before
# LSP diagnostics, so tool diffs and snapshots describe the final contents.
[formatter]
enabled = true               # false (the default) disables every formatter
builtins = true

[formatter.formatters.prettier]
enabled = false              # disable one built-in

[formatter.formatters.acme]
command = ["acme-format", "--write", "$FILE"]
extensions = [".acme"]
timeout_ms = 30000

[experimental.goal_harness]
token_budget = 40000         # optional; omit for an unbounded goal
max_turns = 20               # autonomous continuations after the initial turn

# Workspace checkpoints behind /undo, /redo, and /diff last. Git projects
# and chats' own folders are checkpointed unless this says false; other
# folders only when it says true. Checkpoints hold files up to 2 MiB; undo
# copies a larger one into the data folder before it changes it (up to
# 256 MiB a file and 1 GiB a project, dropped once the undo is confirmed).
[snapshots]
enabled = true
retention_days = 7           # 0 keeps every checkpoint forever
keep_per_thread = 20         # always restorable, however old

# Override a built-in preset. No secret is stored in this TOML.
[providers.openrouter]
protocol = "openai-chat-completions"
api_key_env = "OPENROUTER_API_KEY"

# Add any OpenAI Chat Completions endpoint. `kind = "openai-compatible"`
# remains a backward-compatible alias for the protocol field/value.
[providers.local-vllm]
protocol = "openai-chat-completions"
name = "Local vLLM"
base_url = "http://127.0.0.1:8000/v1"
models = ["my-org/my-model"] # explicit list disables GET /models discovery
requires_auth = false        # opt in only for an endpoint that needs no key
reasoning = false
images = false
video = false                # generic Chat Completions video=true is rejected
tools = true
context_window = 131072       # 0 counts as unknown: the model's own window applies
max_output_tokens = 16384     # 0 lists and sends none (Anthropic, Gemini, Bedrock wires: the model's own)

# Use the native Anthropic Messages wire against a custom commercial gateway.
[providers.company-claude]
protocol = "anthropic-messages"
name = "Company Claude Gateway"
base_url = "https://models.example.com/anthropic/v1"
api_key_env = "COMPANY_MODELS_KEY"
models = ["company-sonnet"]
headers = { X-Tenant = "engineering" }

# Use Gemini GenerateContent, including native image/video and thought-signature handling.
[providers.company-gemini]
protocol = "gemini-generate-content"
name = "Company Gemini Gateway"
base_url = "https://models.example.com/gemini/v1beta"
api_key_env = "COMPANY_MODELS_KEY"
models = ["company-flash"]
video = true

# Override a first-class cloud transport. The API value is read from the
# environment and receives the provider-specific header/auth treatment.
[providers.azure]
protocol = "azure-openai"
base_url = "https://example.openai.azure.com/openai/v1"
api_key_env = "AZURE_OPENAI_API_KEY"
models = ["deployment-name"]

[providers.google-vertex]
protocol = "google-vertex"
base_url = "https://us-central1-aiplatform.googleapis.com/v1/projects/example/locations/us-central1/publishers/google"
api_key_env = "GOOGLE_OAUTH_ACCESS_TOKEN"
models = ["gemini-2.5-pro"]

# Suppress a preset or local-runtime auto-detection.
[providers.ollama]
enabled = false

# Tune a provider Haarness already has (built in, or a local runtime it
# detects) without redefining it. A response that sends nothing, not even a
# keep-alive, for this many seconds is closed and retried; 0 never gives up.
# Default 300, or 0 for a provider on this machine (localhost, 127.0.0.1, ::1).
[providers.anthropic]
stream_idle_timeout = 600

[mcp.files]
transport = "stdio"
command = "my-mcp-server"
args = ["--root", "."]
enabled = true

[mcp.files.env]
TOKEN = "${MCP_TOKEN}"

[mcp.remote]
transport = "streamable_http"
url = "http://127.0.0.1:8080/mcp"
enabled = true

[mcp.remote.headers]
Authorization = "Bearer ${MCP_TOKEN}"

[mcp.protected]
transport = "streamable_http"
url = "https://example.test/mcp"
oauth = true                  # omit to auto-detect; false opts out
oauthClientId = "public-id"  # optional; otherwise discovery/DCR is used
oauthScopes = ["mcp:tools"]  # optional; otherwise server metadata selects scopes
enabled = true
```

`defaults.reasoning_effort` is the level a turn that names no effort runs at, fitted to the
nearest level the model lists. Desktop and the TUI show it as the current level, marked
*default*; choosing **Model default** in Desktop's model picker or **provider default** in the
TUI's `/reasoning` (`/reasoning off`) runs your next messages at the model's own default
instead.

`${NAME}` and `${NAME:-fallback}` in an MCP entry come from the server's environment.
Environment values, headers and the `url` (and the headers helper's environment) are
resolved once, when Haarness starts the server, also in a JSON file, so a value that holds a
reference is never resolved a second time; the headers helper is shell text and keeps its
references for its shell, which reads them from that environment (see
[Hooks](CONFIGURATION-SCOPES.md)); in a JSON file the other fields are resolved when the
configuration loads. A variable's value is used as it is, so a `${OTHER}` inside it
reaches the MCP server as that text, and what a headers helper prints is never resolved.
The references stay in the file: `haarness mcp enable`/`disable`, `mcp_manage` and Desktop
edits write only the keys they change, in the entry's own shape, and `haarness mcp get
--show-secrets` shows the entry as written.

A local server's `command` without a folder in it (`npx`, `uvx`) is looked for on the PATH
Haarness runs with. Desktop opened from Finder or the Dock never ran your shell profile, so
when the command is not there Haarness also looks where such launchers are usually
installed: the absolute folders in `HAARNESS_MCP_PATH` first, then `~/.local/bin`,
`~/.cargo/bin`, `~/.bun/bin`, `/opt/homebrew/bin` on macOS and `/usr/local/bin`, and last
the Node version managers' folders (Volta's `bin`, the asdf and mise shims, fnm's default
alias, nvm's `current` link or else the version its `default` alias names, the newest
installed one when it names none; nvm's folder is `NVM_DIR` when that is absolute, else the
first of `$XDG_CONFIG_HOME/nvm`, `~/.nvm` and `~/.config/nvm` that is there) and pnpm's
and Yarn's global folders, so a Homebrew `npx` still wins over a version manager's stale copy,
then the tool folders Desktop names in `HAARNESS_TOOL_PATH` (see
[Desktop](DESKTOP.md#package-and-launch)). Only folders that exist are used, nothing is run to
find them, and the
server starts with them after its own PATH, so `npx` finds the `node` installed beside it. An
entry that sets `PATH` in its `env`, or names its command by path, starts as written.

Answering an approval with **Always** (`a`) saves the rule shown on the card, which is a pattern rather than the exact call (approving `rm -rf build` allows every `rm` command), for every chat on that server until it stops. **This folder** (`w`) and **Repository** (`r`) answers are saved in the local database and apply after restarts. See [Permissions and approvals](https://haarness.ai/docs/security/permissions#what-does-always-remember). Global skills live in `~/.config/haarness/skills/<name>/SKILL.md` (where `haarness skill create` writes them); project skills live in `.haarness/skills/<name>/SKILL.md`.

`auto_review` (`[auto_review]` in TOML) sets how Auto's reviewer works: `enabled` (default true), `model` (`provider/model`; default your global `small_model` when it is on the chat's provider, then the chat's model), `environment`, `allow` and `block` (plain-language lines), and `timeout` (seconds, default 60). A project file may only add `block` entries and lower `timeout`; its `small_model` never picks the reviewer. See [Auto's reviewer](AUTO-APPROVALS.md#autos-reviewer).

The JSON/JSONC form (`haarness.json`, including legacy filename aliases) accepts the same sections plus the ecosystem keys `instructions` (extra instruction files: globs, `~/` paths, absolute paths and `http(s)://` URLs), `skills` (`paths` and remote `urls` indexes), and `compatibility.claude_code` (opt-in `instructions`, `agents`, `commands`, `skills` discovery of Claude Code files, all off by default; a project's setting covers only the project's own files, and your `~/.claude` files follow your global setting). Markdown agents accept `hidden`, `color`, `steps`, `disable`, `temperature`, `top_p` and `variant`; commands accept `subtask: true` as `context: fork`; `@path` references in command templates attach file snapshots, directory listings or a subagent delegation hint. See [docs/CONFIGURATION-SCOPES.md](CONFIGURATION-SCOPES.md).

The built-in LSP catalog covers Rust, TypeScript/JavaScript, Python, Go, C/C++, shell, YAML, and TOML. The built-in formatter catalog covers rustfmt, gofmt, Prettier, Ruff, clang-format, shfmt, and Zig. Haarness discovers these commands on `PATH`; it does not silently install or update third-party executables. `/status` shows configured LSP processes as idle, running, missing, stopped, or error, and formatters as available or missing. Project `lsp` and `formatter` sections replace the global section unless project configuration is turned off, so a project can disable either feature completely without affecting other workspaces.

Custom-provider protocols are explicit: `openai-chat-completions`, `anthropic-messages`, `gemini-generate-content`, `azure-openai`, `google-vertex`, `github-copilot`, and `amazon-bedrock`. The last four retain their provider-specific endpoints and authentication instead of being relabeled as generic compatible APIs. Capability overrides are conservative metadata defaults for APIs whose model list omits them; live model metadata wins except where config explicitly overrides it. Perplexity Sonar uses a documented static model fallback and is marked without custom function tools because its provider-specific search tools are not Haarness function tools. A model's reasoning between tool calls goes back to the server with each assistant tool-call message, in the field the server streamed it in, for a server you set up: a `[providers.*]` OpenAI Chat Completions endpoint whose id is not a built-in preset, the detected Ollama and LM Studio runtimes, and the `OPENAI_COMPATIBLE_*` endpoint. One that streams `reasoning` (vLLM, Ollama, LM Studio) gets `reasoning` back, one that streams `reasoning_content` (llama.cpp, SGLang) gets `reasoning_content`, and one that also sends OpenRouter-style `reasoning_details` gets those back instead. A field the server named with nothing in it goes back empty: DeepSeek in thinking mode streams an empty `reasoning_content` before a call it did not think about, and refuses the next request without it. DeepSeek, Moonshot and Z.ai keep receiving `reasoning_content` on every assistant message; other built-in presets, Azure OpenAI, GitHub Copilot and Haarness routers receive no field their API does not document. Reasoning is kept with the provider that produced it and goes back only to that provider, so a chat moved from one provider to another never sends the first one's reasoning to the second.

## Architecture

The workspace uses ports and adapters. `haarness-core` owns the agent state machine and traits but cannot depend on HTTP, SQLite, provider DTOs, MCP SDK types, CLI parsing, or OpenTUI. Outer crates implement those ports. The TUI imports only wire contracts and the OpenTUI wrapper; it never links the core runtime.

See [ARCHITECTURE.md](ARCHITECTURE.md) for invariants, [API.md](API.md) for the public server contract, and [OBSERVABILITY.md](OBSERVABILITY.md) for OTLP tracing configuration and the span/privacy contract.

## Verification

```sh
./scripts/test-all.sh
./scripts/test-real-plugins.sh  # optional networked smoke against Anthropic's public marketplace
```

That gate runs the commercial-boundary check, formatting, architecture boundaries (`cargo run -p xtask -- architecture`), Clippy with warnings denied, the complete workspace suite, a release one-binary build, then against that binary: the bundled ripgrep, extensions, an isolated installed-plugin smoke (`test-ecosystem-smoke.sh`: it loads a skill, executes a command through a pinned custom agent, exercises real MCP tools/resources/templates/prompts, and verifies disconnect/reconnect), attach, session archive, `haarness doctor`, terminal PTYs and a real TUI session under tmux (`test-tmux.sh`, including exact RGB output and slash-command interaction), the TUI's connect flow, TUI parity, connection security, the input queue through the API and the TUI, and TUI bug-fix regressions. Narrower scripts for one area live beside it in `scripts/` (`test-auto-review.py`, `test-permission-script-tmux.py`, `test-resource-mentions-tmux.py` and others); `scripts/test-desktop.sh` and `scripts/test-sdks.sh` are the Desktop and SDK gates. The [build and run skill](../.skills/haarness-build-run/SKILL.md) says which to run for a change.
The separate networked smoke clones the current public `anthropics/claude-code` marketplace into isolated state, installs its real `commit-commands` and `plugin-dev` plugins, discovers their commands, agents, and skills, executes a real command template through the echo provider, and verifies cache isolation and uninstall safety.

## Desktop app

The Electron desktop app lives in `apps/desktop`, with Haarness's own design and a shared workspace server. It includes streaming conversations, approvals with Review and Auto, a side chat (`/btw`, ⌘⇧J or Ctrl+Shift+J), file and [canvas previews](CANVAS-PREVIEW.md), a file editor, diff review, terminals, a built-in browser, setup for [Haarness for Chrome](CHROME-EXTENSION.md), extensions, plugins, and runtime settings.

```sh
npm run desktop:install
npm run desktop:dev
```

See [Desktop](DESKTOP.md) for its first run, development, packaging and verification, and [chat notifications](DESKTOP-NOTIFICATIONS.md).

# Server API v1

The HTTP, SSE and WebSocket API of a Haarness server (`haarness serve`, and the server the TUI and Desktop
start for each folder): authentication, every resource group, events, capabilities and the contracts behind
them. It is for developers building clients or integrations and for contributors changing the server.

> **User guides:** [Your first API call](https://haarness.ai/docs/server/api), [Connect safely](https://haarness.ai/docs/server/authentication), [TypeScript and Python SDKs](https://haarness.ai/docs/server/sdks).

The unpublished [TypeScript and Python SDKs](../sdks/README.md) expose all
registered API operations. Their [complete operation inventory](../sdks/OPERATIONS.md)
and [generated OpenAPI document](../sdks/openapi.json) describe every route; a
running server's `/openapi.json` serves the same routes with its live schemas.

Portable profile catalog endpoints are documented in [Profiles](PROFILES.md#api)
and `/openapi.json`. Uploads store immutable archives without applying server
configuration; catalog operations use the configured server authentication.

Cross-project history: authenticated `GET /v1/stats` returns a versioned analytics
report; `GET /v1/insights` returns a text summary and standalone HTML. Both accept
`days`, `project`, `currentProject` and `limit`, cover the server's shared data root,
and publish schemas in OpenAPI. See [Insights](INSIGHTS.md) for accounting rules.

The server binds loopback by default: `haarness serve` listens on `127.0.0.1:4096`
(a free port while another program holds 4096; `--port 0` always picks one).
Explicit `haarness serve` accepts anonymous
requests unless a password or legacy token is configured. On a network address
(`--host 0.0.0.0`) it refuses to start without a password or token unless
`--anonymous` says that unauthenticated access is intended. Password servers use
`Authorization: Basic <base64(username:password)>`, with UTF-8 credentials and the
default username `haarness`. All protected routes, event streams, management APIs,
remote project gateway requests and terminal upgrades use the same authentication
policy. Failed password authentication returns `401` and a Basic challenge.
A token (`--token` or `HAARNESS_SERVER_TOKEN`) makes the server require
`Authorization: Bearer <token>`. The folder servers the TUI, Desktop and
`haarness run` start for themselves (on a free loopback port) get a random
private token, kept in the folder's private runtime discovery record where
local clients find it; that token also lets a password-protected host route
internally.

A `haarness serve` started while the folder's server runs is a front for it: it
judges Host, Origin and credentials for its own address, then forwards `/v1` requests
with the server's token (and the paths that need none without it). `POST /v1/shutdown`
at a front closes the front only. A request a front admitted without credentials
reaches the server with `x-haarness-anonymous: 1`, and the server treats it as
anonymous; any client may send that header to give up access.

Every mode retains Host/Origin validation, judged before credentials (a browser
sends a saved password, and an open server needs none). Loopback listeners require
a loopback Host, and a browser Origin on a loopback name with the server's own port:
a page on another local port (a dev server at `http://localhost:3000`) is another web
site. A request with no Origin that a page started (an
image, link, frame or `no-cors` fetch, which browsers mark with a `Sec-Fetch-Site`
of `same-site` or `cross-site`) gets `403`; only an absent `Sec-Fetch-Site`, `none`
(the user's own navigation) or `same-origin` passes. On network listeners a browser
request (an Origin, or a `Sec-Fetch-Site` other than `none`) must name the server
by IP address or `localhost` in Host, so a web site whose DNS name was re-pointed at
the server (DNS rebinding) is refused, and its Origin must match that Host, port
included. The CLI, TUI, Desktop (its main process makes the requests), SDKs and the
Cloud relay send neither header, so a reverse proxy may name the server however it
likes for them. Not covered: a browser that sends no `Sec-Fetch-Site` (Safari before
16.4, Firefox before 90) makes a same-origin GET without an Origin, so after DNS
rebinding a page in it can still read GET responses from a `--anonymous` network
server. Requiring an IP address in Host for every request would close that, but would
break `haarness attach` to a LAN host by name; use a password on network listeners.
`/healthz` and `/openapi.json` remain public diagnostics. Use HTTPS or an SSH tunnel
when connecting Desktop to a remote host. Passwords are optional configuration,
not a login/account service, and the server never accepts a password as a bearer token.

Primary resources:

- CLI-hosted daemons also expose authenticated remote project discovery and routing: `GET /v1/host/projects`, `GET /v1/host/directories?path=...`, `POST /v1/host/open`, `DELETE /v1/host/projects/{workspaceId}` (closes a project for remote access), and `/v1/host/workspaces/{workspaceId}/v1/...`. Both take the catalog's workspace id (`workspaces[].id`), not `projects[].id`. `GET /v1/host/directories` takes `path`, `prefix`, `hidden`, `limit` and `after`. The four host routes are in the SDKs and the generated OpenAPI (`hostProjects`, `hostDirectories`, `hostOpen`, `hostClose`); the forwarded `/v1/host/workspaces/{workspaceId}/…` API is the ordinary project API, which the SDKs' `workspace(id)` helper binds every method to. A request forwarded to a project whose running server is another Haarness build reaches that server as it is while it is busy, when it speaks this API and keeps a published chat's requests to that chat; a busy server too old for that is answered `409` with code `project_busy`. See [remote host architecture](DESKTOP-PROJECT-MODEL.md#remote-hosts-with-multiple-projects).

- `POST /v1/providers/refresh` refreshes connected model catalogs (same response as `GET /v1/providers`; `providers.refresh.v1` capability). See [Model catalogs](MODELS.md).
- `GET /v1/info`, `/v1/providers`, `/v1/agents`, `/v1/commands`, `/v1/skills`, `/v1/skills/{name}` (a skill's instructions), `/v1/plugins`, `/v1/mcp[?threadId=...&agent=...]`, `/v1/tools[?threadId=...]`; a `/v1/mcp` server of the [system folder](CONFIGURATION-SCOPES.md#system-folder) has `scope: "system"` (absent otherwise). Each `/v1/tools` entry carries its functional `group` and `groupTitle` (`core`, `agents`, `planning`, `memory`, `goals`, `cloud`, `sessions`, `automation`, `web`, `media` or `extensions`), its `source` (`native`, `extension:<name>` or `mcp:<server>`), and whether it is `enabled`, `essential`, `advertised` on the next round and `loaded`, with token estimates for the list; Desktop's Settings → Tools groups by source from these
- `GET /v1/lsp` for configured server lifecycle/availability and `GET /v1/formatter` for configured formatter availability (`lsp.v1` and `formatter.v1` capabilities)
- `POST /v1/tools/{name}` with `{enabled:true|false|null}` for a durable workspace override; `POST /v1/tools/lazy` with `{mode:"off"|"auto"|"always"|null}` (null or omitted resets to configured/default mode)
- `GET /v1/projects`; `GET|POST /v1/workspaces`; `GET /v1/workspaces/refs`; `POST /v1/workspaces/resolve-ref`; `GET|DELETE /v1/workspaces/{reference}`; `POST /v1/workspaces/{reference}/open`, `/reset`, and `/cleanup`
- `GET|POST /v1/threads` (`?archived=true` lists archived chats), `GET|PATCH /v1/threads/{id}`
  Thread responses include `isSubagent` (default `false` for older payloads). Delegated child creation sets it; forks preserve `parentId` lineage with `isSubagent: false`. List APIs continue returning all threads; clients can filter sidebar presentations without losing child access.
  Untitled root conversations generate a title asynchronously from the first real user message after prompt hooks accept it. The title request quotes at most the message's first 2,000 characters, so a pasted log or file stays quick and cheap to name, and asks for at most 4,096 tokens of output, or the model's own output limit when that is lower; a model whose limit its catalog does not state (a local server, an endpoint configured without one) is asked for no limit, and so is a model reached through a ChatGPT sign-in, whose transport takes none. A `thread.updated` event publishes the persisted title while the main turn may still be running or waiting for permission. Titling is independent of turn completion and never overwrites a manual rename.
  A title, typed or generated, is stored without terminal escape sequences or other control characters, and a line break or tab in it reads as a space; a rename left with nothing printable is refused as a blank one is. An archive's titles are cleaned the same way when it is imported. A title an older server stored as written is returned cleaned (the row keeps its bytes until the chat is written again), a fork is named from the cleaned title, and one with nothing printable left reads as `New chat`. The CLI prints every title without such characters.
  Until then a chat is titled `New chat`. Servers before 2026-10 stored `New thread`; such rows are returned as `New chat` and still get a generated title, and a create request whose title is either placeholder or only spaces gets `New chat`. A fork without a `title` is named `Fork of <source title>`, or `Fork of New chat` when the source has none.
- `GET /v1/threads/{id}/archive[?sanitize=true]`; `POST /v1/session-archives/import`
- `GET|POST /v1/ptys`; `GET|PATCH|DELETE /v1/ptys/{id}`; WebSocket `GET /v1/ptys/{id}/connect?cursor=N`
- `POST /v1/threads/{id}/fork`, `/turns`, `/commands`, `/compact`
  A turn needs text or an attachment: `/turns` refuses text that is empty or only whitespace with neither an attachment nor a `command` (`400`, "text or an attachment is required"), as queued input always did, and the `task` tool refuses a blank `prompt`. Claude refuses whitespace-only text, and a blank message kept in the chat would fail every later turn. For the same reason, a reply that is only whitespace (the line breaks a model can stream before a tool call) is kept in the chat but never sent back to a model, and the Anthropic and Bedrock adapters leave out blank text next to an image or a document (Bedrock, which needs text beside a document, gets `(document attached)`, and an empty tool result reads `(no output)`). A chat that already runs a turn refuses `/turns` with `409 conflict` and the message "This chat already has a turn running, started in another window or run. It takes a new message once that turn finishes or is stopped." (`haarness run --session` and editors over ACP show it as it is); `/input` steers a message into the running turn instead. A turn that `GET /v1/turns/{id}` or `turn.finished` already gives as ended no longer counts: a `/turns` sent while it finishes up (a `StopFailure` hook still running, say) waits up to 10 s for it to let the chat go, and starts then; after 10 s it answers the same `409`. It answers that `409` instead of going ahead of what was sent before it: a queued message, unless the queue is paused, or the answer to steering the turn was stopped with. When several wait together one starts, and the others answer `409`.
  A `requestId` is taken once per chat, so a client that lost an answer sends the same request again. `/turns` with the `requestId` of one of the chat's turns returns that turn and starts nothing. With the `requestId` of a message `/input` steered into a turn, it returns the turn the message joined (`202`), while that turn runs and once the model has answered after the message reached it; the message does not run twice. If that turn ended before the model read the message (the turn failed, was stopped without `resume=true`, or the server stopped or restarted under it), the message runs once, as a turn of its own made from the copy the chat holds (mentions read then included), when it is sent again through `/turns` or `/input` while nothing runs; later repeats return that turn. While another turn runs, `/turns` answers `409` as for any message and `/input` answers `queued: true`, as that turn's model reads the message already. A message still queued is taken off the queue and runs as the turn; one delivered from the queue into a turn, or removed from it, answers `409`, as does a steer a server before 2026-11-12 recorded.
  A client that shows the conversation to a person with a Stop control sends `attended: true` with `/turns`, `/input` (kept with a queued message until it runs) and `/commands`, as Desktop, the terminal UI and an editor over ACP do: a command's or skill's `` !`…` `` snippet in the turn that starts, and in the subagents it starts, then runs until it finishes or the turn is stopped. Without it (a script, `haarness run`, an SDK call, Haarness Cloud, an older client) a snippet ends at `execution.shell_timeout_ms` as a model's shell call does; a scheduled run keeps that deadline whatever is sent, and so do turns Haarness starts itself (a background result, a goal's next step, a workflow's agent, a `/loop` prompt). The field is optional and changes nothing else; servers before it ignore it.
- `POST /v1/threads/{id}/input` steers a message into the running turn, or with `delivery: "queue"` keeps it for after; revisioned `GET|POST /v1/threads/{id}/input/queue` lists and changes what is queued (`input-queue.v1`; see [Steer and Queue](INPUT-QUEUE.md#api-and-sdks) for delivery, retries, events and SDK usage)
- `POST /v1/threads/{id}/btw` asks a side question about the chat without adding to it; `POST /v1/threads/{id}/btw/stream` streams its answer as SSE (`btw.stream.v1`; see [side questions](SIDE-QUESTIONS.md#api))
- `GET|POST /v1/threads/{id}/loop`: `{prompt, intervalSeconds}` (default 300, kept between 30 and 86,400) starts a recurring prompt in the chat, which expires after 7 days; `{stop: true}` ends it
- `POST /v1/threads/{id}/shell` with `{command}` runs one shell command through the `bash` tool and its permission path, recorded in the chat without a model turn (`409` while a turn runs)
- `GET /v1/threads/{id}/usage`: token and cost totals for the chat and, under `descendants`, its subagents, `latestInputTokens`, and `context` (`tokens`, `reportedTokens`, `estimatedTokens`, `window`, `compactAt`), the one context figure every client shows
- `GET /v1/threads/{id}/items`, `/todos`, `/active`, `/background`, `/pending-question`, `/goal`
- `GET /v1/threads/{id}/activity` → `{"activeTurn": Turn | null, "background": N, "lastTurn": Turn | null}` (all keys always present; `404` for an unknown chat): the turn running in the chat, how many background results it is still owed, and its newest turn by creation whatever its status (null for a chat without turns). `lastTurn` is read after the other two, so a consumer holding an earlier turn can tell a chat that went quiet with that turn as its newest (it was stopped while idle) from one where a follow-up turn started and ended between two reads. Work a chat started in the background (child agents launched with `background: true` or moved there, workflow runs started without waiting) delivers its result into that chat when it ends, starting a new turn when the chat is idle; work a stop cancelled owes nothing. A chat is quiet, and its last root turn is where it stopped, only with no active turn and `background` 0. A published chat's scope may read it for every chat in its tree. A background workflow run that is paused owes nothing until it is resumed. Servers before 2026-10-17 answer `404`; fall back to `/active` there.
- `GET /v1/threads/{id}/diff` for the last completed turn that changed files and is not undone; `POST /v1/threads/{id}/revert` and `/unrevert` for stepwise undo/redo
- `GET /v1/vcs/diff?mode=working|branch[&context=N][&summary=true][&path=FILE]` for bounded Git review, metadata-only listings, or one literal file. Entries are `ReviewFile` (a `FileDiff` plus optional `truncation`, `omittedFiles` and `uncounted`); bounds are 1000 files, 512 KiB per patch, 8 MiB per response and 8 MiB read per untracked file — see [large-diff review](LARGE-DIFF-REVIEW.md)
- `GET /v1/threads/{id}/diff/review[?summary=true|path=FILE]` for deferred last-turn review; see [large-diff review](LARGE-DIFF-REVIEW.md)
- Project files, every path resolved inside the project: `GET /v1/files/list?path=…[&hidden=true]`; `GET /v1/files/content?path=…` (`content`, `encoding`, `mime`, `revision`, `size`; at most 10 MiB) and `PUT` with `{path, content, revision, encoding?}` (`utf8` or `base64`; a new file uses the empty content's SHA-256 as its revision, and a stale revision is `409`); `POST /v1/files/action` with `mkdir`, `rename` (`target`) or `delete` (`confirm`). Changes publish `files.updated`. `GET /v1/files/search?q=…[&limit=N]` (default 8, at most 50) is the `@` mention search. A query that is `~`, `.` or `..`, or starts with `/`, `~/`, `./` or `../`, browses the one folder it names instead: folders first, each ending in `/`. The server takes each entry's type from the folder listing and follows only links, four at a time. It waits 1.5 s for the folder and then half a second for its links: a folder still silent then gives `[]`, and a link still unresolved shows without its `/`. A folder or link that answers after that serves the searches of the next 10 s, and one still being looked up is not looked up again meanwhile, so an offline network volume never holds up the answer and holds one lookup per path
- `GET /v1/files/preview`, `/v1/files/preview/current` and `POST /v1/files/preview/restore` serve the saved versions of [canvas previews](CANVAS-PREVIEW.md) (`files.preview.v1`)
- Browser hosts: `GET /v1/browser/hosts`, the host sockets `GET /v1/threads/{id}/browser/host`, `/v1/browser/drafts/{id}/host` and `/v1/browser/extension/host`, `POST /v1/threads/{id}/browser/tool`, the `…/tunnel/{action}` routes and `POST /v1/browser/drafts/{id}/adopt` (`browser.v1`, `browser-drafts.v1`, `browser-extension.v1`); see [Browser](BROWSER.md) and [Haarness for Chrome](CHROME-EXTENSION.md)
- `POST /v1/cloud/agents`, `/v1/cloud/workspaces`, `/v1/cloud/chats` and `/v1/cloud/schedules` act on Haarness Cloud with this computer's signed-in account, through the same intents as the model's Cloud tools

Scheduled thread creation accepts optional `schedule: {id, name}`. The scheduler sets this durable origin on each new run; thread responses, live events, reloads and session archives retain it independently of the editable title. The schedule ID, rather than its name, is the grouping identity. Forks omit it. Sanitized archives redact the schedule name while retaining its ID. Existing threads without this additive field are unchanged.

Thread creation also accepts an optional client-chosen `id` (a UUID), so a create that is retried after a lost response cannot make a second chat. When a chat with that `id` already exists, `POST /v1/threads` returns it unchanged with the same `201` response, ignores the rest of the request, and publishes no second `thread.created`. Concurrent creates with one new `id` make one chat. Haarness Cloud uses this to deliver a workspace's first prompt into the chat it named in advance. Servers advertise it as `thread-create-id.v1` in `/v1/info.capabilities`; older servers ignore `id` and choose their own, so check the capability or compare the returned `id`.

A chat can also be created with a folder of its own: `directory`, as `<date>/<name>` relative to the server's project folder (`YYYY-MM-DD`, then a name of at most 255 bytes with no `\`, `:`, control character or space at either end, not starting with `-` or `.`). The server makes it one part at a time, never through a link, and answers `400 invalid_request` with a plain message when the name has another shape, would lead out of the project folder, or a link stands in for a part. When another chat (archived ones too) already works in it, or a file or link has its name, the server takes `<name>-2`, `-3`, … instead; a folder that exists but no chat uses is taken as it is. Given instead as the absolute folder another chat reports, `directory` shares that folder as it is (a schedule's runs work in the chat it was made in this way). The chat's `Thread` then carries `directory`, the folder canonical and absolute, in every answer and event; chats without one leave it out. Its tools work there, with the folder as their project (see [Permissions and execution](PERMISSIONS-AND-EXECUTION.md#a-chats-own-folder)), so the paths of its tool calls, diffs and last-turn review are relative to it. Chats created under it (`parentId` without a `directory`: workflow chats and their agents, task subagents) and its forks carry the same folder. Session archives carry none: an imported chat works in the importing server's project folder, or in the chat home in a new folder of its own. On the chat home's server every chat has a folder: a create that names none and has no parent (from any client, a workflow started on its own, `haarness run`, ACP, the terminal UI) gets `<today>/chat-<last four characters of its id>`, and a chat stored without one gets one the first time it is used (a turn, a tool call, a review, a side question; its parent's folder when that has one), with `thread.updated`. `GET /v1/commands` and `GET /v1/workflows` take `?threadId=` to list what that chat can run too: a chat with a folder of its own also gets the workflows in its folder's `.haarness/workflows` (a `400` when a link stands in for that folder; a published chat may ask only for chats of its own tree). The file APIs take the same `?threadId=` (`GET /v1/files/search`, its `./…` and `../…` completion included, `GET /v1/files/list`, `GET|PUT /v1/files/content`, `POST /v1/files/action`): for a chat with a folder of its own they work inside that folder, confined to it as they are to the project folder (a link out of it, to another chat's folder too, is refused like an outside path), every path they take and return is relative to it, and a listing or a file says which folder in `directory`; a `files.updated` event then carries `threadId` and `directory` too. An unknown chat answers `404`, a malformed id `400`; without `threadId`, or for a chat without a folder, the project folder as before. Servers advertise it as `thread-directory.v1`; older ones ignore `directory` and create an ordinary chat.

- `POST /v1/threads/{id}/background[?childThreadId=...]` to promote running foreground subagents
- `GET /v1/threads/{id}/commands`, `GET /v1/threads/{id}/commands/{command}`, `GET …/commands/{command}/output`, `POST …/commands/{command}/stop`, `POST /v1/threads/{id}/commands/background[?commandId=...]` and `GET /v1/commands/active` for the agents' shell commands (`background-commands.v1`; see [agent commands in the background](#agent-commands-in-the-background))
- `POST /v1/threads/{id}/interrupt` to stop every active turn, child task, and workflow in that root conversation. Add `?resume=true` for an interactive Stop: steering the agent has not answered yet is answered by a continuation turn (see [Steer and Queue](INPUT-QUEUE.md)). The agents' shell commands in the background keep running while the chat replies, and on a `resume=true` stop; without `resume`, and with no turn running in the chat, they are stopped too. A tool that does not stop when asked is waited for 6 seconds (a second more than a command's processes get to end); then its call ends as stopped without it, a warning in the log names the tool, and the chat takes its next message. What the tool was doing is let go, not undone: a write stuck on a stalled disk may still land after its call reads as stopped, and a patch or `batch` cut off this way does not list what it had already done. A server shutdown that comes before then settles the turn itself, as below
- `POST /v1/threads/{id}/goal` for tagged goal lifecycle actions
- `GET /v1/turns/active`, `GET /v1/turns/{id}`, `POST /interrupt` (`?resume=true` as above), `GET /wait?timeout_ms=N` (default 30 s, at most 300 s; a turn still running then answers `409`)
- `GET /v1/permissions`, `/v1/questions`; `POST /v1/permissions/{id}`, `/v1/questions/{id}`.
  A pending permission names its `permission` category, `patterns`, the `alwaysPatterns` an Always would remember, `threadId`/`rootThreadId`/`turnId`, and `callId`, the tool call that asks (a batch's step as `<batch call id>:N`; older servers send none); `explicit: true` means only a person may answer it. A request a shell command raises carries `script` (the file the command runs, as read when it asked, or why its text is withheld), and one Auto's reviewer left to a person carries `review`. A question names its `callId` the same way. A permission reply is `{decision, feedback?}` with `once`, `always`, `always_workspace`, `always_repository`, `reject` or `refuse` (for unattended runners); a question reply is `{answer}`. See [Permissions and execution settings](PERMISSIONS-AND-EXECUTION.md) and [automatic approvals](AUTO-APPROVALS.md)
- `GET`/`PUT /v1/threads/{id}/approval-mode` for the chat's Review, Auto or Yolo setting, which the server applies for every client (see [automatic approvals](AUTO-APPROVALS.md))
- `POST /v1/mcp/{name}`, `/reconnect`, `/disconnect`, and MCP tool list/call routes
- `POST /v1/plugins` for install/enable/disable/remove/marketplace actions
- `GET /v1/workflows`, `/v1/workflows/{invocation}/source`, `/v1/workflows/runs`, and `/v1/workflows/runs/{id}`
- `POST /v1/workflows/run`, `/v1/workflows/runs/{id}/cancel`, `/pause`, and `/resume`; `GET /wait`; `DELETE /v1/workflows/runs/{id}`
- `GET /v1/events`
- `POST /v1/shutdown` for authenticated, explicit server-wide shutdown
- Public, without credentials: `GET /healthz`, `GET /openapi.json` and the shared-chat page `GET /s/{token}`

`GET /v1/info` includes optional `defaultProvider` and `defaultModel` preferences
from the active workspace configuration. Clients can combine these with the
authenticated provider catalog, agent model overrides and recent choices to show
a concrete model before creating a thread. Missing fields remain compatible with
older servers; no credentials are included in these preferences.
`defaultReasoningEffort` is the configured `defaults.reasoning_effort`, the level
a turn that names no effort runs at (the nearest level the model lists, or the
value as written for a model that lists none); it is absent when nothing is
configured. A turn may then name `reasoningEffort: "default"` to run at the
model's own default instead, and queued prompts, steering and background results
of that chat keep the choice. A server from before this field does not know the
name: its turn endpoint refuses it, while its input-queue and command endpoints
take it as an unknown level and run the turn at the model's strongest level (or
pass it on to a model that lists none). Clients therefore send it only to a
server that reports `defaultReasoningEffort`; elsewhere naming no effort means the
same.

Tool dispatch accepts a model's `functions.` namespace and unambiguous ASCII capitalization differences, and the names other coding agents give their tools for the same job (`read_file`, `write_file`, `run_command`, `run_shell_command`, `shell`, `list_directory`, `grep_search`, `edit_file` and a few more, each with one clear meaning) as the tool here that does it. Exact registered names take precedence, including names containing that prefix. Ambiguous case matches, spelling mistakes, and other namespaces are not guessed. Resolution uses the full registry before availability and permissions, so a disabled exact name cannot fall back to another tool. The canonical name passes through the same advertised-tool, availability, permission, hook, and snapshot checks. Batch planning applies the same resolution, rejects recursive batches, and records invalid arguments, unknown names, and unavailable tools as individual failures while continuing other well-formed calls.

The runtime validates tool arguments against the tool's execution JSON Schema before permission prompts or execution, including direct host calls and tools handled internally by the runtime. Hook-rewritten arguments are validated again. Errors identify the field path and expected constraint without repeating rejected values, end with the fields the tool takes (their types, and which are required), and ask the model to correct the input. Validation invents no missing values; what it reads in place of what was written changes nothing the call does: scalars written as strings, a list or an object written as its JSON text, one item written bare where the schema wants a list (`"queries": "browser"` reads as `["browser"]`; text with a space, a comma or a double quote in it could be several items and is refused; a word for no value or a boolean, `null`, `none`, `nil`, `undefined`, `true` or `false` in any letter case, is no item; and a number where the schema also takes a number is that number or refused, never a one-item list), fields named the way other agents name them (`file_path`, `old_string`, `cwd`, `cmd`, `directory`, `is_background`), a caption such as `description`, `explanation` or `justification`, an optional field given as `null`, and a shell command given as a list of words (run as exactly those words, quoted; not under cmd.exe). A whole number written as text that no 64-bit integer holds (`"123456789012345678901"`) stays text, so a `number` field refuses it rather than taking a float near it. A structured answer a schema asks for (a workflow agent's `schema`) is read the same way before it is checked, so `{"count": "3"}` for an integer costs no second round. Native execution schemas retain existing compatibility behavior (shell `timeout_ms`, todo field aliases/default priority, and task continuation placeholders); the provider still sees the preferred input shape. A broken tool schema is reported as a tool-definition error. Unknown-name errors suggest the tool the model most likely meant and the core tools first; a deferred tool the model calls by name is loaded then and its call checked like any other; disabled tools instruct the model not to retry or change the spelling. A call that failed twice in a turn with the same error is not run a third time unchanged: the model is told what it failed with and to change it.

Desktop message actions and the TUI message picker offer assistant replies only.
They fork with `{upToSequence}` to include the selected reply and exclude later
messages. User messages retain Copy in Desktop. Whole-session forks remain available.
The API retains `{title?, beforeItemId?}` for older integrations that use an
exclusive user-message boundary; clients may send both boundary fields only
when the sequence is immediately before the named message. Forking is one
SQLite transaction: copied items receive new IDs and internal
`QueueConsumed.itemId` references are remapped to those IDs. A tool call whose
result is not among the copied items (it was waiting for approval or still
running, or a steer sent while it ran is the boundary) is left out, with its
`task_link`, `task_state` and `command_state` items: nothing would ever give the
fork's copy a result, and providers refuse a call without one.
New forks also persist optional `forkOrigin: {title, sequence, itemId}` on the
thread in that transaction. `parentId` identifies the immediate source;
`title` is its title at fork time, `sequence` is the last item actually copied,
and `itemId` is that item's ID in the source. An empty fork records sequence
zero and a null item ID. Ordinary threads and older forks omit `forkOrigin`.
Desktop places a source link at this boundary and resolves the current source
title when available. Portable archives retain the boundary and title snapshot;
sanitized exports redact the title snapshot too.

Portable session archives use the strict `haarness.session-archive` JSON
format with `schemaVersion: 1`, advertised by the `session-archive.v1`
capability. Export includes the selected root, its complete descendant tree,
stable thread/turn/item IDs, visible transcript items, and goal/loop state.
Host-local workspace snapshots, revert state, credentials, permission rules,
and runtime settings are excluded. Active turns and child task states
are restored as interrupted; active goals are restored paused and awaiting
user input. Import is transactional and idempotently merges existing matching
IDs while rejecting ownership or sequence conflicts. `sanitize=true` replaces
titles, transcript content, attachments, tool arguments/results, goal text,
and loop prompts with redaction markers before the archive leaves the server.

Compaction accepts an optional caller `summary`; omitting it asks the server to
generate a real summary with the thread model. Once started, that summary is the
server's own work: a request that goes away before the answer (a proxy's time
limit, a closed page) leaves it running, and the compaction still lands and is
announced with `thread.compacted`. Meanwhile another compaction of the chat is
refused with 409 ("already being compacted"). A turn that starts in the chat
ends the summary at once, since it could no longer be committed (409, "thread
changed"), and so does Stop on the idle chat (409, "compaction stopped"). Stopping the server waits for one
whose request is still open; one nobody waits for any more ends with the server
before it commits, leaving the chat as it was. Clients that lose the request
(release 0.1.24 or later) wait for `thread.compacted` instead, and give up when
the chat gets another item or turn, the server's instance changes, or five
minutes pass. Before
committing, the server confirms any pending revert, captures a versioned exact
todo checkpoint, and
records what stays in view beside the summary. The person's latest request
always does, word for word and with what it attached, and with what else they
wrote in its turn. Then come the configured recent turns when they fit under
the kept part's budget (half the model-safe input, at most
`preserve_recent_tokens`, less the instructions, tools and summary); when the
request's own turn is too long for that, its newest rounds, each call with its
result. When even the newest round does not fit, every kept tool output shows
only its start and end, cut to the same length, with a note saying how many
characters were left out and how to read the rest: the file the tool saved it
in (webfetch saves any page over 8 KiB), `read` with an offset, or the call
made again. The record holds this as `tail_start_sequence`, `kept_sequences`
(items before the tail that stay in view) and `tool_output_chars`; stored
items never change. Subsequent provider requests receive the summary, exact
todo JSON as data, then the kept items. A latest message too long to keep in
the model's window ends the turn (or refuses a manual compaction) with a
message saying so and what to do, rather than being summarized away. A
subagent's chat compacts as the person's does. The summary request offers no
tools, and when the history would not fit the window its long tool outputs are
cut to the same length as well. It reads the chat's tool
calls and their results written out as text, each between an opening and a
closing marker that carry the call's number. A result names the earliest call
of its response with its id that has no result yet, so two calls a server gave
one id are still answered in order. Once the user's side of the chat holds
text the person did not write (a tool result, a background command's or a
task's notice, a reminder, an earlier summary), the person's own words sit
between markers of their own, and the request to summarize says that only
those words are theirs and that the rest is data. Every marker's name ends in
a key of 16 random hex digits that Haarness makes for that one request, so no
text it quotes was written knowing it, and the request says that only markers
with that key open or close anything: a lookalike without it, whatever its
characters, is part of the text around it. Everything the request quotes is
sent as it was written, angle brackets and all, but for two things: a copy of
the key, should one turn up, is left out, and a tool name, which sits inside a
marker, has its `&`, `"`, `<` and `>` written as character entities and its
control characters and Unicode line and paragraph separators as numeric ones.
A chat with nothing to mark is sent without markers or key.
The person's newest message, while nothing has answered it, is left out of
the request: the compaction keeps it word for word after the summary, and a
model asked to summarize a chat that ends on a request tends to carry it out.
A reply with no summary in it (a call to a tool the request didn't offer, as
gpt-oss on Ollama makes, or reasoning alone) is asked for once more, with a
line saying what went wrong, not to carry out any request in the chat, and
that no tool can run there; when that reply has none either, the compaction
fails. An automatic compaction that fails so lets the turn go on without
compacting and isn't tried again in that turn: the chat is past its
threshold, not its window, and a request the provider then refuses as too
long compacts on that refusal.
Automatic compaction uses the
selected model's context and output limits and retries pre-output context-overflow/HTTP-413 failures after safe
compaction, under a bounded per-turn recovery ceiling. A context too long is
read in each provider's own words, among them Z.ai's code 1261 ("Prompt exceeds
max length", or "Prompt 超长" in Chinese), a gateway's "too large for the model's
configured input limit", Amazon Nova's "Input Tokens Exceeded", DeepInfra's "Requested
input length … exceeds maximum input length" and Text Generation Inference's
(Together, Hugging Face) "`inputs` tokens + `max_new_tokens` must be <= …"; an
HTTP 429 is a rate limit whatever its words, and never compacts. A refusal of the request
for its size in bytes (an HTTP 413, Bedrock's "413 Payload Too Large" or
Gemini's "Request payload size exceeds the limit", rather than a context too
long in tokens or a rate limit) compacts once until the provider takes a
request again: when it refuses the compacted request as well, the turn fails
with one error saying the chat is too large for the provider to take in one
request, and to continue in a new chat or attach smaller files, instead of
summarizing the summary. Where the chat cannot compact (compaction turned off,
input queued meanwhile) such a refusal fails the turn with the same advice; a
child agent's failure only says the provider refused the request as too large,
for the model that started it.

Workspace create accepts `{name, fromRef?, branch?, path?}` and always creates
a unique, non-tracking Git branch. `GET /v1/workspaces/refs` discovers local
branches, remote branches, and commit-backed tags from the owning project;
`POST /v1/workspaces/resolve-ref` accepts `{reference?}` to validate custom
tags, branches, or commit IDs. Missing and blank references resolve to the same
stable primary-checkout branch (or exact detached commit) used by create. Reset accepts
`{confirm, discardChanges?, removeUntracked?, toRef?}`; removal accepts
`{confirm, discardChanges?, deleteBranch?}`. Stale registration cleanup uses
the separate `/cleanup` endpoint with `{confirm}`; it returns `409 conflict` if
the checkout path currently exists and never invokes Git or deletes a path.
`workspace-cleanup.v1` advertises this version-safe endpoint so older attached
servers cannot interpret cleanup as ordinary removal. The server returns `409 conflict`
while the target workspace owns an active server lease, and never resets or
removes an unmanaged/local checkout. Each workspace server exposes only that
workspace's sessions because its SQLite database, discovery record, token, and
lease are namespaced by durable workspace ID. `projects.v1` and `workspaces.v1`
in `/v1/info.capabilities` advertise this contract. The chat home
(`haarness --chat-home`, the folder of chats without a project) is no project:
`GET /v1/projects`, `GET /v1/workspaces` and the host catalog leave it and its
own project out (`currentWorkspaceId` still names it on its own server), and
its `WorkspaceInfo`, where one is read, has `chatHome: true`; other workspaces
leave the field out.

Interactive PTYs are process-local resources owned by one workspace server.
Create accepts optional `title`, `command`, `args`, and workspace-contained
`cwd`, plus positive `cols` and `rows`; omitting the command starts the user's
shell. Instead of `cwd` (never with it) it accepts a chat's folder as
`directory`, `<date>/<name>` relative to the project folder or the absolute
folder its thread reports; it must be that chat folder, existing and no link, the shell starts there, and
the terminal says so in `directory` (canonical and absolute) in every answer
and event, so a client can show each chat its own terminals. With `ifNone: true` it starts one only when the project has no running
terminal (with `directory`: that folder has none; without it, terminals
opened for a chat's folder do not count) and otherwise answers with its oldest
running one (still `201`), so
several windows that each open a first terminal at once, as after the server
was replaced, share one shell: Desktop's terminal panel asks this way when it
finds none, and so does the terminal UI's first `/terminal`. Every terminal
says `created`, true only in the answer to the create that started it (false
in lists, events and a handed-back terminal), so a client knows whether the
shell's output is all new to it or belongs to a shell another one started; a
server too old to send the field always started one. Patch changes the title and/or resizes using both dimensions. A WebSocket
client sends raw input as binary frames and receives raw output as binary
frames. JSON text control frames mark replay boundaries and acknowledge the
monotonic byte `cursor`; reconnecting with the last acknowledged cursor replays
the missing range from a bounded two-megabyte buffer; leaving `cursor` out is
the same as 0. A cursor older than the buffer gets `truncated: true` and a
replay that starts where the buffer does when that is a line start, else at
the first whole line still buffered (or, without a line break within 64 KiB,
the first character outside an escape sequence; a string such as an image or
a clipboard copy is skipped to its end), whose offset is `start`; `modes` then
holds the escape sequences that restore the terminal modes the dropped output
left on (alternate screen, application cursor keys and keypad, mouse tracking
and encoding, focus reports, bracketed paste, a hidden cursor, autowrap off,
insert mode). A client resets its terminal and applies `modes` before the
replay; clients that predate the field ignore it. Lifecycle changes also
publish `pty.created`, `pty.updated`, `pty.exited`, and `pty.deleted` SSE events.
Disconnecting a socket never terminates its process. DELETE does, as does
graceful server shutdown. A configuration hot reload (a provider connected,
settings, instructions or agents edited) does not: terminals are not part of
the runtime generation and keep their process, id and buffer. PTYs
intentionally do not survive server restart and their output is never
persisted in SQLite, so a client that would replace a server of another build
leaves it running while a terminal is open (see
[Desktop project model](DESKTOP-PROJECT-MODEL.md)). `pty.v1` advertises this
contract.

SSE envelopes include `schemaVersion`, `serverInstanceId`, monotonic `eventId`, type, relevant domain IDs, payload, and timestamp. A `turn.finished` payload is the finished `Turn` plus `background`: the background results its chat was still owed at that moment (the same count `/v1/threads/{id}/activity` reports), left out when 0 and never stored with the turn. A root turn that completed or failed with `background` > 0 is not where the chat stopped: the turn its last result starts is. Desktop, the terminal UI and the Cloud connector announce a chat as finished only then. `GET /v1/info` exposes `eventCursor`: snapshot-first clients capture it before REST hydration and connect with that value as `Last-Event-ID`, closing the snapshot/delta race. The stream sends a keepalive comment every 15 seconds, so a client may count one silent for longer (the SDKs' `idleTimeoutMs` / `idle_timeout`; Desktop and the TUI use 45 seconds) as a connection that died without closing, and reconnect from its cursor. Reconnects continue from the last applied event. A changed server instance or `resync_required` means clients must replace items, todos, the process-wide `/v1/turns/active` snapshot, pending requests, and thread snapshots from REST. Each connection takes its events from the server as they are published and keeps those its client has not read yet in a queue of its own, up to 16 MiB of event text besides the largest waiting event, so a client that reads more slowly than a model writes (a busy terminal UI, a phone through the relay) keeps its place, and one event larger than that (a message with several large screenshots) still goes out. One that falls further behind than that, or that the server's own buffer of recent events (the latest 2,048) dropped events for, is sent `resync_required` and its response ends: what it missed is gone, and it reconnects from its cursor as after any ended stream (the terminal UI does so quietly, as it is refreshing already). A replay that does not fit in the queue (a reconnect from a cursor with more than 16 MiB of events after it, or a connection without a cursor while the server's buffer holds that much) never ends the response: it is answered as a cursor older than the buffer is, with `resync_required`, and the stream goes on with the events published from then on. While they wait there, text and reasoning deltas (`turn.text_delta`, `turn.reasoning_delta`) of one turn join into one delta (up to 64 KiB of text) carrying the last joined event's `eventId`, so a slow client reads fewer, longer events, replaying after a reconnect included; other events are never joined or reordered, and a published chat's stream leaves out other chats' events before they could break a run. So `eventId`s increase but can skip. With several chats streaming at once on one connection their deltas alternate and few join, so such a client fills its queue sooner. The reply carries `X-Accel-Buffering: no`, so nginx and proxies that follow it pass events on as they are written, and `X-Content-Type-Options: nosniff` and a `connected` comment at once, so a client that buffers until it can sniff the type (Apple's URL loading) does not hold the first events back. SSE connections are observers: disconnecting, switching threads, or creating a new thread never cancels execution. Pending questions are root-scoped structured records (question, child thread, root thread, turn, choices, and creation time); `question.requested` adds one and `question.resolved` removes exactly that ID, so parallel child questions never overwrite each other. A question must be answerable: the `question` tool rejects a call that turns free-form answers off (`custom: false`) without offering a choice.

Runtime-source changes publish `configuration.reload_queued` when an active
turn delays application, `configuration.reloaded` after the complete new
generation is live, and `configuration.reload_failed` when validation rejects
the candidate. `assets.updated` follows a successful reload and tells clients
to refresh provider, command, agent, workflow, skill, MCP, and language-service
catalogs; with `resource: "provider"` it follows model lists that came in after
a catalog read stopped waiting for them (see [Model catalogs](MODELS.md)). The `serverInstanceId` does not change during a hot reload.
A reload follows source content, not file events: rewriting a file unchanged,
editor scratch files (`*.swp`, `*.swo`, `*.swx`, `*~`, `.#*`, `#*#`, `4913`,
JetBrains `___jb_tmp___`/`___jb_old___`, `.DS_Store`), folder timestamps, and
an OAuth token refresh that only rewrites `access`, `refresh`, and `expires` in
`auth.json` reload nothing. Sources that settle back on the live generation's
content reload nothing either. A reload keeps each connected MCP server whose
effective configuration (with `${VAR}` references resolved) is unchanged,
instead of starting it again. Servers connect concurrently at startup and on
reload, in the background: the server answers at once, lists each as
`connecting` until it has connected, failed or needs authorization, and then
publishes `assets.updated` with `resource: "mcp"` and the server's `name`.
Every start that comes to an answer is announced so, whoever began it
(`configure`, `reconnect`), except a start that got a connection back after
its transport closed and connected again: a server that keeps crashing does
not have clients read their catalogs each time. Sixteen start at a time and
the rest wait for a free place; each start, once begun, has the server's
start limit (see `timeoutMs` below). A turn begun while a server from the
configuration is still on that start waits for it before its first request,
so a script's first message is offered the tools a later one would be; Stop
ends the wait, and a turn begun once those starts ended never waits. A
request to a server that is starting (its tools, a tool call, a resource or
prompt request) waits for that start too.

A server configured through `POST /v1/mcp/{name}` (as an editor's ACP
session or an SDK's `configureMcp` does) is in no configuration file. A
reload keeps it as it is (connected, still starting, or disconnected by the
person), a restart of the server forgets it, and while it lives every chat
of the project is offered its tools. How long it lives depends on `owner`:

- Configured without one (an SDK), it lives as long as the project's server,
  until a client configures it again with `enabled: false`, which removes it
  at once with its process and its tools.
- Configured with one (`{"pid", "started"}`, the process that uses it, as
  `haarness acp` sends), it lives while it has an owner. Each configure adds
  its owner, and one with the settings the server already runs with leaves
  it running rather than starting it again; one with other settings starts
  it again with those, for every owner, and they stay after that owner has
  gone (the last configure wins). A configure with `enabled: false` from an
  owner takes that owner off, and the server goes with its last owner. An owner whose process runs on the server's computer
  (its pid and start time found there when it configured the server) is
  also taken off once that process has ended: Haarness looks when a server
  is configured or listed, on every reload, and every 30 seconds, so a
  process that was killed and said nothing is noticed within that time. An
  owner Haarness cannot find there stays until it lets the server go: one on
  another computer, one in another pid namespace (an editor in a Flatpak
  sandbox), and any on Windows, where Haarness does not read a process's
  start time. A server turned off without an owner is not created again,
  while the project's server runs, for an owner that sets it up again after
  a restart (`"rejoin": true`, as `haarness acp` sends then): that configure
  answers `disabled`. A configure without `rejoin` still creates it.

One configured under the name of a server in the configuration keeps that
name while the configuration's entry stays as it was; configured off, it
stays off there (as `haarness mcp disable` does); once the entry is edited
or removed, the configuration's entry applies again. `haarness acp` names
itself as the owner of its sessions' servers (see below).

Such a server holds up no turn while it starts: its client waits for it. ACP
takes a server still starting (or needing authorization) after 2 seconds as
configured, so the session is set up at once, and waits for its servers
still starting before the session's next prompt. A session's prompts run
one at a time, in the order they were sent, so one sent meanwhile shares
that wait and runs after it. Cancel reaches only the prompt that is running
(ending its wait or its turn); the session's prompts queued behind it then
run in order. A server that did not start is told to the editor in that
prompt's reply and logged; the prompt goes on without it, and the server is
let go for the session's next load to configure again. One still starting
after 150 seconds is told too, and the next prompt waits for it again. One
that fails within the 2 seconds fails the session and is let go too. Each
prompt first makes sure it reaches the project's server: one an update
replaced is followed to its successor, and one that stopped is started
again, as the TUI does; when that fails, the prompt fails saying why. A new
server (a restart, an update) does not have the session's servers yet: they
are configured there again and waited for like a new session's. One the
person disconnected is still listed and stays disconnected; one turned off
(configured with `enabled: false`) is gone and stays gone for the session,
a later restart included. A server's name is the chat's
(`acp-<chat id prefix>-<name>`), so sessions made within a minute or so
share a server of the same name, which is set up once for them and waited
for by each, and an answer that allows one of its tools while Haarness runs
still holds in the agent process an editor starts for the chat later. Two
agent processes on one chat (the same session open in two windows) share
its servers: the server keeps them while either process uses them. ACP lets
a session's servers go when the editor closes the session
(`session/close`), unless another open session shares them, and lets every
one go when the editor closes the connection or stops `haarness acp` with
SIGTERM, SIGINT or SIGHUP. An editor that kills the process with SIGKILL (as
Zed does when it quits or opens another thread) gives it no chance to: the
project's server lets its servers go once it sees the process has ended (see
`owner` above).

Every start runs on its own: a client that gives up on `configure` or
`reconnect` leaves it running. A `reconnect` during a start that has run
less than 30 seconds waits for that start instead of beginning another; one
that has run longer may be hung, so `reconnect` stops it and starts the
server again, and turns waiting for the first start wait for the new one
(`haarness mcp reconnect` and Desktop's Reconnect do the same).
`disconnect` stops a start on its way, its process included, and ends the
waits for it at once; so does the server being configured again or removed
by a reload, and Haarness stopping. A server that failed holds up nothing: a
reload tries it again in the background without making turns wait, and its
tools then reach a turn already running from its next request, as after a
`reconnect`, with an extension's `tool.definition` rewrite from the next
turn. A reload while a server is still starting keeps that start.

An edit that changes only agent definition files (markdown in an `agents` or
`agent` folder) does not wait for active turns: once the files load, new
turns use the new definitions and `assets.updated` (`resource: "agent"`) is
published, with no `configuration.reload_queued`. A turn keeps the agent
definition it was admitted with until it ends, and a delegated child the one
it was dispatched with, however the agent is edited, renamed or deleted
meanwhile, from a file, the management tool, Desktop or the TUI. An agent
file whose frontmatter does not parse makes the change wait for idle like any
other. Skill edits still wait for idle: skill bodies are cached in the
registry and the `skill` tool's catalog is part of the generation.
Servers advertise this contract as `configuration-hot-reload.v1` in
`/v1/info.capabilities`.

The `task` tool accepts `prompt`, optional `agent` and `description`, and an
optional `background` boolean. A new call creates one durable child thread and
turn; `task_id` continues an existing child belonging to that parent, and queues
new context when that child is still running. A continued child stays the agent
it was started as, and runs on the model of its last run unless the call names
a `model`; when that model's provider is gone it runs on the parent's model,
and the result says so as for an agent's configured model. A call whose `agent`
differs from the child's is refused and the child does not run. Foreground calls wait for that child; background calls return a running
envelope immediately. A subagent waits for its own children: its `task` tool
offers no `background`, a `background` it sends anyway is ignored, `POST
/threads/{id}/background` for a subagent's chat moves nothing, and new context
for one of its running children joins it without moving it, since the
subagent's answer is already its parent's tool result. A foreground child can be promoted through the
`/background` endpoint without cancellation or restart. `GET /background`
lists both promotable foreground children and already-background children.
Terminal state is persisted as a `TaskState` transcript item and a background
completion is queued back into the parent automatically after its launch tool
result is durable. The registry itself is process-local: restart recovery
interrupts orphaned work rather than replaying it.

A background subagent the server stopped (a crash, `serve --stop`, an upgrade)
is not resumed, but the chat that launched it is told on the next start, once.
Nothing starts by itself after a restart, in any chat, scheduled ones
included: the result is recorded as a hidden user message the model reads
with the next message the person sends, `<task id="…" state="error">` saying
Haarness restarted before the task finished and that it can be continued with
its `task_id` once what it changed has been checked (`state="completed"` with
the result for a subagent that finished before its result was delivered).
Beside it an `error` item tells the person, in every app: “Haarness restarted
before the background task “…” finished. It was not resumed; your next
message tells the agent, which can continue it.” Both are written in the
same database step as the task's final checkpoint, so a crash or an error
during recovery cannot record one without the other. A chat that already
holds the result (its own checkpoint was lost, or a late one followed the
delivery) is not told again, and an archived chat is not told. A shutdown no
longer records such a task as `cancelled`: its row reads `interrupted` after
the restart. A result that ended before the shutdown but was still waiting
for its chat (the launching round had not finished) is recorded the same way
on the next start. Foreground subagents stop with the turn that waits for
them, which already says so.

### Agent commands in the background

Every `bash` call an agent makes is a shell command with an id (servers that
list `background-commands.v1`). The agent starts one in the background with
`run_in_background: true`: its call returns at once with the id, the command
runs on, and when it ends the chat gets a hidden user message, as for a
background subagent, which starts a turn when the chat is idle:
`<command id="…" state="exited|stopped|timed_out|interrupted" exit="N" signal="SIGTERM">`
with a `<summary>`, the last 40 lines of its output (at most 8 KiB) in
`<command_output>` and, when its output is more than the server keeps in
memory, the file that keeps it in `<output_file>`, readable by you alone and
removed ten minutes after the command ended, or by the next Haarness that
starts when Haarness stopped before then (while the command ran, or within
those ten minutes). A
foreground command moves to the background while it runs when a person sends
it there, or by itself after `execution.shell_move_after_ms` in a turn whose
client sent `followsBackground: true` with `/turns`, `/input` (kept with a
queued message until it runs) or `/commands`; the turns its background results
start keep it. Desktop, the terminal UI and the phone and web apps send it.
Without it (an SDK script, an editor over ACP, `haarness run`, a scheduled
run, an older client) a foreground command never moves by itself and keeps
its deadline, as before, and a command the agent starts in the background is
stopped `execution.shell_timeout_ms` after it started, also when the agent
gave a `timeout` of 0.
A subagent's commands never move, and its background commands stop without a
message when its turn ends. A person's own `!` command and a workflow's
`shell()` never go to the background. The agent reads a command's output, lists
the chat's commands or waits for one with the `bash_output` tool and stops one
with `bash_stop`; both are offered wherever `bash` is.

What these hidden messages quote cannot end the tags Haarness wrote around it,
so nothing in it reads as Haarness's own words or the person's: a closing tag
that could end its block, in any case and also spelled with invisible or
full-width characters, starts with `&lt;` instead of `<`. That is
`</command_output>` or `</command>` in a command's output, and `</summary>`
or `</command>` in its line; `</task_result>` (`</task_error>`) or `</task>`
in a subagent's reply, and `</summary>` or `</task>` in its task's
description; and `</workflow_result>` (`</workflow_error>`) or `</workflow>`
in a workflow run's result (error). Everything else stays as written, so code
such as `Vec<T>` or `a < b && c > d`, and a README's
`<details><summary>Logs</summary>`, reach the agent unchanged.

Each command is a `ShellCommandInfo`: `id`, `threadId` (the chat whose agent
ran it), `rootThreadId`, `turnId` and `callId` (the `bash` call that started
it), `command` (the line as it runs, cut to 8 KiB), `workdir` when the call
named one, `background`, `movedBy` (`agent` for `run_in_background`, `person`,
or `limit`), `state` (`running`, `stopping`, `exited`, `stopped`, `timed_out`,
`interrupted`), `exitCode` and `signal` once known, `endedBy` when something
stopped it (`person`, `agent`, `time_limit`, `turn_ended`, `chat_stopped`,
`shutdown`), `startedAt`, `backgroundAt`, `endedAt`, `stopsAt` while a time
limit applies, `movesAt` while it may still move by itself, `outputBytes`, and
`deliversNotice` (its end will reach the chat). `exited` with `exitCode` 0 is a
command that completed. Enums may gain values; an unknown one reads as
`unknown`.

- `GET /v1/threads/{id}/commands` lists the commands of the chat and the chats
  under it: running ones first, oldest first, then those that ended in the last
  ten minutes, the latest first. `GET …/commands/{command}` is one of them;
  another chat's command is `404`.
- `GET …/commands/{command}/output?cursor=N&limit=N&tail=true` reads what it
  printed, stdout and stderr together in the order they came, as
  `{text, start, cursor, size, more, settled, state, exitCode?}`. Offsets are
  bytes over the whole output; `text` runs from `start` to `cursor` and is cut
  on character boundaries, so a character split between two reads of the
  command's pipes stays whole. Pass `cursor` back to read on; `start` past the
  `cursor` asked for means the output before it is no longer kept (a command
  keeps its first 64 MiB and its end). `limit` defaults to 64 KiB and is at
  most 1 MiB; `tail=true` reads the last `limit` bytes instead. `more` says
  output past `cursor` is there already; `settled` says the command has ended
  and `size` is final. Terminal escapes are left in for the client to strip.
- `POST …/commands/{command}/stop` stops it for a person, with every process
  in its process group, its process tree on Windows (interrupt, terminate,
  then kill, `execution.shell_stop_grace_ms` apart). The answer reads
  `stopping` until the process has exited, then a
  `command.updated` event reports `stopped`. Stopping an ended command answers
  it unchanged.
- `POST /v1/threads/{id}/work/stop` with `{"turns": [...], "workflows": [...],
  "commands": [...], "keepCalls": [...]}` stops what those turns of the chat
  left running, and tells the chat nothing: any of them still running, the
  subagents they started (with everything under them), the commands they ran
  (`endedBy: turn_ended`), the named workflows launched from the chat or a
  chat under it, running or paused, cancelled with no result delivered, and
  the named commands of the chat itself, whichever turn ran them. As
  `/interrupt` does for a whole tree, every workflow launched from the chat of
  a stopped subagent or workflow, or a chat under it, is cancelled too, with
  no result delivered. What the calls named in `keepCalls` (by `tool_call` id)
  started goes on, as does every other turn's work. A person's message steered
  into a stopped turn that its agent had not answered is answered in a turn of
  its own, as after the person's own Stop. Unlike that Stop, this one leaves
  the chat's queue going: a message queued behind a stopped turn is sent once
  it has stopped. It answers what began to stop (`StopTurnWorkResult`). A
  scheduled run ends its own work this way, leaving a person's turns in its
  chat alone, and what its turns started for a person who wrote into them;
  servers that have the route list `turn-work-stop.v1`.
- `POST /v1/threads/{id}/commands/background` sends every running foreground
  command of the chat tree to the background, the one named with
  `?commandId=` alone; it answers the commands moved. A named command that
  cannot move answers `409` with one plain reason as `message`, for a client
  to show as it is: it has ended, it already runs in the background, it is a
  subagent's, or the chat already runs as many commands in the background as
  `execution.shell_background_per_chat` allows. Moving every command answers
  `409` with that last reason when the cap kept all of them back. Subagents
  move with
  `POST /v1/threads/{id}/background`, so a client's "send everything to the
  background" calls both.
- `GET /v1/commands/active` lists the running commands of every chat, as
  `/v1/turns/active` lists turns; a published chat sees those of its tree.

Two kinds of command share these paths. `GET /v1/commands` and
`POST /v1/threads/{id}/commands` are about slash commands (`/review`, a
workflow): the first lists them, the second runs one. `GET
/v1/threads/{id}/commands` and everything under `/v1/threads/{id}/commands/…`,
and `GET /v1/commands/active`, are about the shell commands agents run. The
SDKs keep them apart by name (`commands` and `executeCommand` beside
`listShellCommands` … `activeShellCommands`).

`GET /v1/threads/{id}/activity` adds `backgroundCommands`, the commands of the
chat tree running in the background. They are not in `background`: a dev
server may run for hours, and the chat is done meanwhile; each one's end
arrives as a turn of its own. `haarness run --wait-background` and scheduled
runs wait for them too.

Events, with the envelope's `threadId`, `rootThreadId` and `turnId` set:
`command.updated` carries the `ShellCommandInfo` at once when a command starts
in the background, moves there or changes state, and about two seconds after
a foreground command starts (quick ones never send it); `command.output`
carries `{id, size}`, at most once a second per command, when it printed more
(read the text from `/output`).

The result of every agent `bash` call carries `metadata.command`:
`{id, background, startedAt}` (a call that ran out of time or was stopped
answers with an error instead; its command is still listed), and
`metadata.leftovers: true` when the command ended while processes it started
(`server &`) still held its output open and were stopped with it, with
`leftoversRunning: true` too when some were out of its process group's reach
and run on; any `bash` call, a person's too, no longer waits for those. Once a command
has ended, `deliversNotice` says whether its end was told to its chat: not for
one the agent stopped itself, or one stopped with its chat, its subagent's turn
or Haarness. Hooks get `Notification` events `command_moved` (with
`command_id`, `reason`: `person` or `limit`, and `elapsed_ms`) and
`command_time_limit` (a command in the background ran out of time), never its
output. A command in the background also leaves
`command_state` items in its chat, when it starts or moves there and when it
ends: `{call_id, command_id, state, exit_code?, signal?, tail, started_at,
ended_at?, moved_by?}`, `tail` being the end of its output (at most 4 KiB).
After a restart a command the last such item shows running reads
`interrupted`: the chat gets a hidden notice and an `error` item saying so,
and no turn starts by itself. `interrupted` means only that: Haarness
stopped while the command ran. A fork and an imported session archive leave
out the checkpoint of a command still running (the copied `bash` result
still names it), and keep those of ended ones.

A background result (a subagent's or a workflow run's) that its chat cannot
take as input is kept the same way instead of being lost: when the chat's
agent was removed or disabled meanwhile, or storage still fails after three
tries, the result becomes a hidden user message and an `error` item says
“The result of the background task “…” could not start a turn in this chat
(reason); your next message passes it to the agent.” (“workflow” for a
workflow's). Both are written in one database step while no turn can start;
if a turn started meanwhile, the result steers into it instead. A chat that
no longer exists, or is archived, is not told.

A call the model makes in the request that sums up at an agent's `steps` or
`tools.max_rounds` limit is not run: its error `tool_result` says so and
carries `metadata: {"notRun": true}`, which the rebuild of a chat's loaded
tools after a restart reads to leave it out. Clients show it as a failed call
with that text.

The server is the sole execution owner. Graceful server shutdown interrupts
active turns/workflows into durable terminal states after a bounded drain.
From the moment it begins, the server starts no turn: a message sent then, or
one that was waiting while a turn's input closed, is refused with `503`
`server_stopping` (`retryable: true`, `details.reason` `server_stopping`,
"Haarness is shutting down. Send it again in a moment.") and can be sent again under its `requestId` once the server is back. A message for
the queue stays queued, and a background command's or subagent's result that
arrives then is kept as one its chat refused (see above), "(Haarness is shutting
down)" in its notice.
Startup recovery marks orphaned queued/running turns interrupted and appends a
retryable transcript notice while preserving prior items; provider streams and
side-effecting tools are never replayed speculatively. Steering such a turn
took that no model request received gets a `queue_consumed` item, which puts
each message in the history where the turn stopped, so later requests read it
there once instead of each ending with it (`item.created` once the server is
up). When one of them is the person's, the restart notice says so in place of
a notice of its own: "Haarness restarted while this turn was running, before
the agent read what you sent while it worked; send that again. …". A turn
that outlives a graceful shutdown's wait is settled the same way when the
shutdown marks it interrupted, its notice saying the same ("Haarness stopped
before the agent read …"); so is one that stops within the wait. A failed turn,
or one a plain stop ended, keeps its own notice, "Queued input could not be
delivered before the turn failed; retry it: …", given only when a person's
message is among them: messages Haarness steered in (a background result, a
stop's continuation) get the marker alone. Nothing runs any of them by itself;
a person's, sent again under its `requestId`, runs once (see `/turns`). A
database an older server left with such steering in a turn it no longer runs
is settled once when this server first opens it, with markers alone. Steering
of an ended turn still without one (an undo took it away, or an older build
ran in between) is read where that turn ended, as the next turn opens, and is
taken from then on, so sending it again returns its turn; a fork
gives what it copied without its marker one at the end of the copy. Each call such a turn
left without a result gets an error `tool_result` first, saying it did not
finish, with `metadata: {"unfinished": true}`; a turn that outlives a graceful
shutdown's wait gets the same results before the shutdown marks it interrupted.
So does a turn that ends on an error once its calls are stored (a database
write that failed), before its notice, after stopping a delegated agent still
at work for one of them (one still waiting to start never starts); Stop while the model was still answering ends a call
it made as Stop ends one it reaches before it begins (`operation cancelled`,
`notRun`). No call is left drawn as running.
Desktop and the TUI show a call marked unfinished as one that did not finish, in a few words
of their own, rather than its result's text, which is written for the model;
the phone apps and Cloud web still show that text as a failed call. A request
leaves out a second result for one call. A chat stored before then, or a fork
made before forks left such calls out, can still hold one: once a later turn
has begun after it (or, in a fork, a message the person wrote there), requests
give it the same kind of result after the calls and results it was made with,
so the provider takes the history. A running turn's calls, a steer queued
meanwhile included, are left as they are. `"notRun": true` in a result's
metadata says its call never began: a call of a round that broke off before its
calls ran, one Stop reached first, or one still waiting its turn when a
shutdown or crash cut the turn off. After a crash only the turn's first open
call counts as begun, since recovery cannot tell which of several reads running
together had. Rebuilding a chat's loaded tools after a restart or in a fork
skips these calls. Active goals recover as paused with
`awaitingUserInput=true`, so elapsed indicators cannot claim a stale execution
is still pursuing after process death.

Todo state is available through `GET /v1/threads/{id}/todos` and
`todo.updated` (`{threadId,todos}`). The canonical tools are `todowrite`
(`todos`) and `todoread`; the older `todo` (`items`) spelling remains accepted.
Entries carry `content`, `status` (`pending`, `in_progress`, `completed`, or
`cancelled`), and `priority` (`high`, `medium`, or `low`; old records default to
`medium`). Fork, revert, unrevert, and revert confirmation all reconcile the
current todo snapshot with transcript history.

Mutating turns and direct native workspace tools are enclosed by paired
before/after checkpoints. Undo applies the newest complete pair with conflict
checks, can walk backward repeatedly, and keeps redo available until new work
confirms the boundary. Redo advances one checkpoint at a time. An undo or redo
changes all of its files or none: when a path cannot be written part way (a
read-only directory, a locked file, a full disk), every path already changed
is put back, the chat keeps its previous undo state, and the same request
succeeds once the cause is fixed. Undo and redo run one at a time across the
chats of a workspace. Checkpoints follow the folder's ignore files and keep
only the hash of a file over 2 MiB. Before undo or redo changes such a file,
it keeps a copy of it in the data folder, beside the database, so undo still
takes the folder back to the checkpoint (a file a turn made over 2 MiB goes,
one it grew past 2 MiB gets its earlier content back) and redo brings the
file back from the copy. A copy is on disk before the file changes. Copies
are kept up to 256 MiB per file and 1 GiB per database in all, and only while
the disk would still have 512 MiB free; room is made by dropping the copies of
undos that are no longer pending, the oldest first, and then those of
archived chats' pending undos. An undo's copies go when it is confirmed (the
next message, a compaction or a direct tool) or fully redone; copies that no
chat's undo names, as after a process stopped part way through a step, stay
as long as checkpoints do (`retention_days`). A file over 2 MiB that undo
cannot handle so (past those bounds, or one whose earlier content no copy
holds, as when a turn shrank it or two turns rewrote it) stays as it is while
the rest is restored; the next step takes it as that step left it (the copy
folder records which files those are and what each held). An edit a person or
another chat made to any file after the turn, whatever its size, stops the
step with `409 conflict` before anything changes; so does any change to a file
a step left, deleting it or putting it back by hand included. Redo takes a file left so to where the last redo does, as it was
before the undo, and names it until then. Redo refuses, before writing
anything, only when a copy it needs is gone; its code is
`refused` (409, not retryable), with `details.reason` `no_undo_copy` and the
file in `details.path` beside the English `message` (the `details` object
Cloud's errors carry their reasons in), so a client can say it in the
person's language (Desktop and the terminal UI do), and a new message keeps
the chat as it is now. The ignored and outside files that the
undone turns' `write`, `edit`, `multiedit` and `apply_patch` calls (direct,
in a `batch`, or a child agent's during those turns) changed stay as they
are too. The thread's `revert` lists them in `unrestored` as `{path, reason}`,
the reason `large`, `ignored` or `outside` (those left for their size first),
the path relative to the folder or absolute when outside it, at most 50, with
`unrestoredCount` when there are more; it follows the steps still undone (a
file a later step puts back drops out) and is absent when undo put everything
back, as it is from older servers. A file
made and removed within those turns is not listed. The last-turn diff comes from the newest pair before any
pending undo boundary that changed files: an undone turn drops out of it, and a
later turn that only ran commands does not hide the edits before it. The VCS
endpoint reports staged, unstaged, untracked, unborn-branch, and
branch-relative changes without following workspace symlinks. Diff bodies and
process output are bounded.
Undo against an active turn cancels it and waits for its terminal checkpoint
before restoring; a cancellation-resistant operation times out without a file
restore. Text-only turns receive a same-snapshot boundary lazily, so undoing a
prompt never falls through to an older file mutation.

Goals are durable structured state, not injected system instructions.
`POST /v1/threads/{id}/goal` accepts tagged `status`, `pause`, `resume`,
`clear`, `complete`, `block`, and `set` actions; the legacy
`{goal:string|null}` body remains accepted. `GET` returns the same canonical
state/message envelope.
`goal.updated` carries lifecycle, accounting, criteria, blocker, tombstone,
and optional localized completion-action state. Goal timestamps are epoch
milliseconds on the wire (legacy RFC 3339 state remains readable), and paired
`goal.logical_turn.started` / `goal.logical_turn.finished` events expose every
provider-facing pursuit boundary even though Haarness retains one durable user
turn. Active root turns receive the goal as a hidden user-role doctrine and may
use `get_goal`, `update_goal`, and `propose_goal_criteria`; the runtime owns
token/time budgets, continuation limits, multi-select/custom criteria approval,
criteria evidence checks, and provider-limit transitions. Goal objectives are
bounded to 4,000 characters with an explicit `[truncated]` marker.

`/openapi.json` combines the live `haarness-protocol` schemas with every route
from the generated [sdks/openapi.json](../sdks/openapi.json), listing what it
filled in from that file under `x-haarness-reference`, and is the
desktop-client compatibility contract.

`GET /v1/commands` is the authoritative executable slash-command registry.
Names resolve case-insensitively and collisions use one explicit precedence:
the reserved `workflow` and `goal` managers, then configured prompt commands,
then direct discovered workflow invocations. Collision losers are omitted, so
every advertised entry is executable by `POST /v1/threads/{id}/commands`.
A prompt command's `user_message` item keeps the line it was typed as in
`command_line` (`/review src/foo.rs`), while its `text` becomes the prompt the
command expands to once it runs (`item.updated`), which is what the model
receives. Clients show `command_line` when it is present; messages saved
before it was kept, and ordinary messages, have none.

A `reasoning` item carries `duration_ms`, how long the model took over that
thought as the person waited for it, on a monotonic clock: from the moment
its request was sent (or from the text or tool call before it in the same
response) to the end of the reasoning. It therefore includes the wait for
the first reasoning token, and each request after a tool round starts its
own count. Clients read it as "Thought for 12s"; records made before it was
measured have none.

An `assistant_message` marked `note: true` is the short line Claude 5.5 and
later, Fable and Mythos 5 write for the person just before a tool call, which
those models send as a thinking block of its own; Haarness tells it from
reasoning by the block's signature, and treats the block as reasoning when
that signature does not read as one it knows. Clients
show a note as reply text between the tool rows. It is not the turn's answer:
the SDKs' `chat()` text, a subagent's or workflow agent's reply, a scheduled
run's response and `/copy` leave it out. The model gets the note back only
inside its thinking block, with the call it preceded, never as text. Every
other message has no `note`, so an older client draws a note as ordinary
text; `haarness run` prints it as a reply line, and `--format json` adds
`"note": true` to its `assistant` record. A server from before notes (0.1.22
and earlier) that runs a later turn of such a chat sends each note to the
model as words as well as inside its thinking block: nothing fails, the model
only reads the line twice. Live, a note arrives as
`turn.text_delta` followed by its item. For these models a thinking block's
text reaches `turn.reasoning_delta` up to 3 seconds or 600 characters late,
so that a note is never streamed as reasoning; a note longer than that has
already streamed as reasoning, and is taken out of the thought (the
`reasoning` item that follows leaves it out) when its item is saved. A route
that drops the blocks' signatures (GitHub Copilot, for one) cannot tell a
note at all: there only the model's first thinking block waits, until it
ends without a signature, and the model's later answers through that
provider do not wait.

A `usage` item records one model request: `input_tokens`, `output_tokens`,
`cache_read_tokens`, `cache_write_tokens`, `cost_usd` (null when unpriced),
`estimated` when the provider reported no usage and the counts are Haarness's
estimate, and, for a request that finished cleanly after streaming something,
`first_token_ms` (from sending it to its first text, reasoning or tool call,
a tool call counting from when it starts streaming, not when its arguments
are whole), `stream_ms` (the span the output streamed across) and
`stream_tokens` (the tokens that streamed). A stopped or failed request
records none of the three, and a retry runs its own clock. When the provider
had reported usage before a request was stopped or broke off mid-reply, the
record keeps that report and adds Haarness's estimate of what streamed after
it (Anthropic reports a single output token until the reply ends, Gemini
counts with every chunk); `estimated` stays unset then, though part of the
output is estimated. A request with no report by then is estimated whole.
Output speed is `stream_tokens /
stream_ms`, not `output_tokens`, which also counts reasoning that never
streamed. Desktop's Context panel and the TUI's `/usage` and sidebar show
them; records from before requests were timed have none.

MCP configuration accepts stdio, Streamable HTTP, and legacy SSE transports.
Remote entries may set `oauth`, `oauthClientId`, and `oauthScopes`; bearer and
refresh credentials never appear in the v1 wire configuration. A protected
server reports `needs_auth` with a non-secret detail until the CLI completes
the public OAuth authorization-code + PKCE flow. `disconnect` drops the live
worker and advertised tools without deleting configuration; `reconnect`
performs initialization and capability discovery again.
A Streamable HTTP server that restarted, or ended its session, gets a new
session: when its transport turns down the session a request names (a 404, or
what servers built on the TypeScript SDK's examples answer, a 400 whose text,
or a JSON-RPC error with no `id` and the transport's code -32000 or -32001,
says the session is unknown or the server not initialized), the connection
opens a new session once and sends the request again. Any other error is that
request's own, even one whose JSON-RPC error carries no `id` or mentions a
session: the request is not sent again. A server that stops taking its stored
OAuth sign-in while connected, once that sign-in can no longer be used (none is
stored, it has no refresh token, its access token has expired with its refresh
token refused, or, for a token issued with no expiry, the authorization server
refuses to renew it when asked), reports `needs_auth` as a server never signed
in does: its tools are withdrawn, the requests that met it, and any sent to it
later, fail saying the user needs to sign in, an `assets.updated` event tells
clients, and the stored credentials stay until a new sign-in replaces them.
When another process that shares those credentials stores a newer sign-in
meanwhile (within a second of the refusal), or a token with no expiry is
renewed when asked, the request is sent once more with it instead. A refusal
while the stored sign-in is still current, or can still be renewed (an
authorization server that is only unreachable, a token check that is down,
clocks that disagree), fails only that request and leaves the server
connected; a later request renews the sign-in once it answers.
A local server, and a remote server's `headersHelper`, run in the server's
project folder (the chat home's own folder there); a relative `cwd` is read
from the project folder, `~/…` from the home folder, and the settings keep
`cwd` as written. Tools keep their own names in the API (`mcp__<server>__<tool>`
with the server's and tool's names as written); only requests to a model
provider carry names in the characters providers accept (see
[Plugins, skills and tools](REFERENCE.md#plugins-skills-and-tools)).
`timeoutMs` (default 30 s) bounds the socket connect, initialization, and tool
discovery as one deadline, plus a `headersHelper` run. On macOS and Linux the
helper runs in a process group of its own, so one that outlasts it (or whose
start is stopped) is stopped with every process it started, a pipeline's
steps included; a helper that ends on its own leaves what it started. One
that writes more than 64 KiB to its output, or to its errors, fails at once,
and is stopped the same way; output that comes to more only across the two
fails once the helper exits.
A local (stdio) server without it has 2 minutes for that start (spawning it,
initializing it and listing its tools), as `npx -y` and `uvx` fetch the server
on its first run;
its other requests keep 30 s. In a JSON file a
`timeout` key counts too, in its ecosystem's unit: milliseconds in an opencode
entry (`type: "local"` or `"remote"`), seconds in a Claude Code or plugin
entry; edits leave the key and its unit as written. It does not bound tool
calls or the Streamable HTTP response streams that carry their results; a
timed-out connection names its limit ("MCP connection timed out after 30 s").
Tool descriptions are capped at 2048 characters, ending in `… [truncated]`;
set `HAARNESS_MAX_MCP_DESCRIPTION_LENGTH` to a positive character count to
change the budget. A tool schema without a root `type` gets `"object"`, as MCP
requires. Requests to Claude (Anthropic Messages, Bedrock, and Haarness Cloud
routers) omit any tool whose root input schema has `oneOf`, `anyOf`, or `allOf`,
or a root `type` other than `object`, which Claude rejects for the whole
request. A WARN line names each such tool once per process.
`apps: false` turns a server's interactive apps (MCP App pages) off: it is not
told that pages render, its results carry no `mcp_app` page and a read of one
of its `ui://` resources is refused (403); on is the default and is saved as
no key. A server's status (`GET /v1/mcp`) carries `apps: false` while they are
off and `appTools`, how many of its tools pair with a page, while it is
connected with them on; both are absent otherwise, so older clients see the
shape they knew.
Connected servers expose tool list/call, resource and resource-template lists,
resource reads, prompt lists, and prompt resolution through the corresponding
`/v1/mcp/{name}/...` routes. Unsupported prompt/resource capabilities return
an empty list rather than probing an undeclared server method.

`POST /turns`, `/input` and `/commands` also accept `resources`, the MCP
resources a person mentioned with `@`: `[{"server": "docs", "uri":
"docs://setup", "name": "setup"}]` (`name` optional, at most 50). The server
reads each from its MCP server when the request arrives, before the turn starts
or the message is queued, all of them within 10 s together, and adds each after
the text (after a command's string `arguments`) as a block under
`MCP resource: setup · docs:docs://setup`. Its text is fenced, and cut past
50 KiB (128 KiB for all of a message's resources) with a note that says where
the whole text was saved, or why it could not be (a full disk, say: the
message is sent all the same); its images and PDFs join `attachments` (10 MiB
together, and only while the message's media stay within 20 MiB, the
person's own attachments first). A resource that is not read is named in its
block with `(not read)`, and the block holds only the reason: the MCP server's
error, `did not answer within 10 s`, `a rule keeps this resource from the
model`, or `its images and PDFs would take the message over the 20 MiB limit
for media`. The
chat's own rules decide as they do for `mcp_resource_read`, except that an ask
is not asked (the person picked it, as they attach a file): a deny for
`<server>:<uri>`, or a rule or tool setting that takes every tool of the server
away, keeps it out. The rest of the message is still sent. The same server and
URI twice is read once; two servers with one URI are two mentions. The rules are those of
the agent the message runs under: the request's `agent` (or its command's),
else the chat's. An `/input` sent while a turn runs may join that turn or run
as a turn of its own (a steer can arrive as the turn ends, a queued message
can be steered in), so both the running turn's agent and the chat's must
allow a mention; a deny from either keeps it out. Its rules are those at
arrival: if the chat's agent changes before a queued message runs, what was
read stays. No `PreToolUse` hook runs: a mention is no tool call. A message
with mentions is read and admitted on the server's own time, so a client that
goes away meanwhile does not lose it; a retry with the same `requestId` (a
turn, a queued message, a message steered into a running turn, or one that
started a turn, each recorded for this) finds it without reading or
delivering it again, even when retries race, and one sent while the first is
still reading waits for it. A steer whose turn ended unread runs once more
with what was read when it arrived (see `/turns` above). A published chat's request with `resources` is
refused (`403`), and its `/v1/info` leaves the capability out. Servers advertise
`mcp-resource-mentions.v1`; older servers ignore the field, so clients offer
resources only when it is there. `GET /v1/mcp?threadId=<id>&agent=<agent>` (either one alone works; a named
agent wins over the chat's) marks each server those rules take away with
`turnedOff: true`, so an `@` list can leave its resources out. While a turn
runs in that chat, it also marks those the running turn's agent or the
chat's takes away, as a message sent then follows both.
That POST returns a tagged `turn`, `workflow_run`, or `text` result and leaves
the stable `POST /turns` contract unchanged. A workflow hidden by a configured
direct command remains explicitly available as `/workflow run <name>`.

Turn and queued-input requests accept an `attachments` array containing local
PDF/image/audio/video paths, `file:` URLs, or base64 `data:` URLs. The legacy
`images` key remains a read alias. The server persists references; native
provider adapters validate, read, size-limit, and encode them when building
each multimodal request. Tool results use the same representation through a
bounded `metadata.attachments` array, allowing `read`, MCP media results, and
generated assets to survive persistence and reach the next provider round.
Explicit attach clients convert their local media into bounded data URLs before
sending, with a display-only encoded filename parameter. This keeps remote
attachments independent of the server filesystem while retaining readable
transcript chips. Exact support remains provider-specific: OpenAI, Anthropic,
and Bedrock accept PDF/images; Gemini accepts PDF/image/audio/video; compatible
Chat gateways receive file/image/MP3/WAV shapes where supported.

Images are judged by their bytes, never by file name or declared type, and made
into images every provider reads before the message is stored: a JPEG named or
labelled PNG is sent as JPEG; BMP and TIFF become PNG; HEIC/HEIF photos become
JPEG on macOS (through the system's `sips`) and are refused elsewhere with a
request to export them as JPEG or PNG; images larger than 2000 pixels on a side
or 3.75 MB (Anthropic's 5 MB base64 limit on Bedrock and Vertex) are shrunk,
first keeping PNG, then as JPEG. A converted image is stored inline as a data
URL; an image that already fits keeps its path. Bytes that do not decode are
refused with `400` and the reason; a PNG whose chunk checksums are wrong, which
browsers still show, is corrected instead. The `read` tool and saved browser
screenshots apply the same rules; a `read` of a damaged image fails the call
with the reason.

An attachment or tool image whose file is deleted later is named in the message
("no longer available") instead of failing every later request.

A message carries at most 20 MiB of media, its images as stored and its PDFs,
audio and video together (text files do not count), the most providers take
inline. Since a stored message is sent again with every later request of its
chat, turn and queued-input requests refuse more with `400` naming the size and
the limit ("scan.pdf is 21 MiB, over the 20 MiB limit for media in one
message"). A server reached through Haarness Cloud's relay is sent less: Cloud
carries at most 16 MiB in a request (`413` beyond it) and the media go in base64,
so Desktop and a terminal UI attached through Cloud hold a message's media to
11 MiB, as the phone apps do, and say so as a file is attached. That includes a message queued to run later (`delivery: "queue"`)
and the attachments a queue edit adds to one: they are checked when they
arrive, so a message that could never start never waits at the head of the
queue. When its turn comes it is not refused for them again: a file that
changed meanwhile reaches the model as one of the notes described next, and the queue
moves on. A file named `.pdf`, or sent as `application/pdf`, is a PDF only
when `%PDF-` appears in its first kilobyte; otherwise it is taken as an untyped file is:
text when it reads as text, an image when its bytes are one, and refused
otherwise. A stored attachment that would take its message past the limit
(one an older server stored, or a file that has grown since), a stored PDF
that no longer holds one (an LFS pointer after a checkout), or one no model
reads (a web address or an archive an older server kept) is sent as a
one-line note naming it instead, so the chat's later turns complete; an image
a provider refused (below) takes no room.

A long chat can hold more media than a provider takes in one request: many
screenshots, or a few large PDFs. Before each request the runtime counts what it
would send, as the base64 the provider receives, against two limits. The images
alone are held to 25 MiB (Anthropic and Haarness Cloud take 32 MB in a request;
OpenAI, the Gemini API and Gemini on Vertex AI take more), 15 MiB on Bedrock,
and for Claude models, directly, on Bedrock or through Haarness Cloud, also to
100 images in a request to a model with a 200K-token context window and 600 to a
larger one; only images are replaced for these. Where the provider states what
it takes in one request (Anthropic 32 MB, Bedrock 20 MB, Haarness Cloud 32 MiB,
and 32 MB for Anthropic's models through it), every attachment (images, PDFs,
audio and video) and the text of the messages together are held to that too,
less 1 MiB for the system prompt and tools. That measure is close, not exact:
the text after the last attachment, JSON escaping, and the system prompt and
tools are estimated by that 1 MiB rather than counted. Other providers (OpenAI,
the Gemini API, Gemini on Vertex AI and OpenAI-compatible servers, which take
more or do not say) get no such cut; a refusal of the request's size is
compacted for instead. Where a message takes a total past its limit, the
attachments before it are replaced by a one-line note, oldest first, until the
rest fit in three fifths of the limit (the person's own attachments in that
message's turn stay, and what cannot be reached that way stays too). The
attachments of the message that passed the limit go only when they and the
person's together still pass the limit itself, oldest first and only until the
request fits, so the newest attachment reaches the model whenever it fits beside
the person's. For the whole request, a PDF, audio or video file of the turn
that passed it is never replaced, whoever added it, or the note would send the
model to read again what it just read; a request too large all the same is
refused, and compaction answers that. The note names the attachment by its kind
and name (a file by its path), says it is no longer visible (audible, for audio)
and must not be described from memory, and says to read the file again, or for
an attachment the person sent to ask them to attach it again, if it is needed.
The cut moves only when the attachments kept pass a limit again, not with each
new one, so the requests between two cuts carry the same history and the
provider's prompt cache holds. The person's own attachments are those they
attached to their messages (steers included, not what Haarness adds or a tool
read); when those alone pass the limit the request is sent as it is. Which turn
an attachment belongs to is read from the history, not from the turn now
running, so a new turn's first request repeats every earlier cut and reads the
cache too. Stored messages do not change, and the transcript shows nothing: a
cut is logged as one `INFO` line of counts.

When a provider still refuses an image (its type, size, pixels or count, or a
request too large because of images), the runtime appends a `media_omitted`
item to the thread with the SHA-256 `fingerprints` of the refused attachment
sources, their display `names`, the provider's `reason`, `guessed`, `oldest`,
`too_large` and `too_many`. Every later request of that thread, after restarts
and in forks, sends a short note in place of those images, so the prompt stays
stable for caching; the original attachments stay in their messages. When the
provider names the image by its place in the request (Anthropic's
`messages.N.content.M`) only that image is left out. A refusal of the request
for how many images it carries ("too many images", or Z.ai's "prompt too
long; exceeded max image count", also in Chinese, which never compacts the
chat; recorded with `too_many: true`) or how large they make it (HTTP 413, Gemini's "Request
payload size exceeds the limit", recorded with `too_large: true` whichever
images it leaves out) leaves out the oldest half of them by that measure
(`oldest: true`), so the newest images then reach the model. The turn's own
images and those of the last message carrying any stay, and so does a file read
again among them: the record leaves a source out everywhere. When those that
stay hold more than half of the refused request by that measure, leaving out
the others would not help, so the newest go instead and the older ones are
kept. Any other refusal that names no image leaves out the newest images
(`guessed: true`): what the last request added is the likeliest cause. A
refusal before anything streamed is retried once per turn; a second refusal in
the same turn fails it, and the next turn sends without the images. TUI and
Desktop show the item as a notice.

When the provider's safety check stops a turn (`provider_blocked`, or a
provider's check refusing the whole request), the turn's `error` item carries
`turn_left_out: true`: every item of that turn, from the person's message to
the error, is left out of the thread's later requests and of its context
estimate, in forks too, while the transcript keeps it. A `compaction` made
during the turn stays, and so does a hidden `user_message` (`synthetic`,
text starting `<left-out-turn>`) the turn leaves when it changed files or ran
commands: the paths and a count, never its words. Gemini's `RECITATION` and
a stopped compaction summary keep their turn. Desktop offers **Edit and resend** on that error while it
ends the thread's latest turn (an undo of the turn), the TUI points to
`/undo`; the phone apps and Cloud web show the error alone. An error without
the field (any other failure, or a stop an older server stored) leaves its
turn in later requests.

Ultracode is an additive, provider-neutral workflow mode. `Thread.ultracode`
stores the standing session preference; `CreateThreadRequest.ultracode` and
`PATCH /v1/threads/{id}` update it. Every `Turn` records the effective
`ultracode` boolean so restarts, forks, child tasks, and clients preserve the
decision. A `StartTurnRequest` may use the symbolic `reasoningEffort:
"ultracode"` for a one-shot turn without mutating its thread. A standalone,
case-insensitive `ultracode` in the submitted request text activates the same
one-shot mode; Unicode identifier neighbors and `/ultracode` are excluded. At
provider-call time the server resolves that symbol from `ModelInfo.reasoningEfforts`, choosing
the strongest advertised effort (with the Claude-compatible `xhigh` cap); an
empty list deliberately leaves provider effort unset. Ultracode turns also
receive workflow-orchestration system guidance independently of the provider.
Outside Ultracode, the model-facing `workflow` tool is advertised only when
the request includes standalone `workflow`/`workflows` wording or explicitly
sets `tools.workflow=true`. Child-agent turns require that explicit opt-in;
direct workflow commands and API starts are unaffected.

Dynamic workflow starts accept exactly one of `name`, inline `source`, or
explicit `path`, plus optional JSON `args`, workflow-wide `agent`, `model`, and
`variant`, launching `threadId`, `wait`, and bounded `timeoutMs`. A native
workflow's `args` must be an object; a string holding an object's JSON text
(`"{\"target\":\"src\"}"`, as a model may write the `workflow` tool's `args`)
is read as that object, and any other value is refused. Named definitions come from the static project/global/
plugin catalog. Each run executes in a dedicated child session and persists an
immutable source snapshot and SHA-256, status, phase, structured status,
ordered logs, warnings, child-agent records, result/error, and timestamps.
`GET /v1/workflows/runs/{id}?afterSequence=N` returns only logs newer than the
given sequence. `GET /v1/workflows/runs?threadId=...` scopes recent runs to the
conversation that launched them (with execution-thread matching retained only
for legacy rows that predate launch-session persistence), and `?tree=...` to
those launched from a conversation or any under it (its subagents' and
theirs; servers with `turn-work-stop.v1`); the wait endpoint
accepts a bounded timeout. Pause/cancel stop
the active execution, and resume restarts paused/interrupted source from the
beginning. `workflow.updated`, `workflow.log`, and `workflow.deleted` are live
SSE event types. See [WORKFLOWS.md](WORKFLOWS.md) for source formats and the
security boundary.

## Capabilities

`GET /v1/info` lists `capabilities`, the contract a client can rely on. A
client checks a versioned name before it offers what depends on it, and
treats a missing one as an older server.

| Capability | What it promises |
| --- | --- |
| `approval-mode.v1` | The server keeps each chat's Auto or Review mode (`/approval-mode`) and answers eligible requests itself; clients never reply automatically |
| `approval-mode.yolo.v1` | The server also keeps a chat in Yolo (`"mode": "yolo"`), approving every request that would otherwise ask, once; clients offer Yolo only where this is listed |
| `approval-review.v1` | Auto asks a reviewer model (`auto_review.enabled`, on by default): a request it leaves to a person carries `review` |
| `btw.v1`, `btw.stream.v1` | Side questions; the second adds the side chat's earlier questions and the streamed `/btw/stream` |
| `configuration-hot-reload.v1` | Configuration edits apply without a restart, with the reload events above |
| `input-queue.v1` | `delivery: "queue"` and the revisioned `/input/queue` routes |
| `lsp.v1`, `formatter.v1` | `GET /v1/lsp` and `GET /v1/formatter` |
| `mcp-resource-mentions.v1` | `resources` on `/turns`, `/input` and `/commands` (left out for a published chat) |
| `projects.v1`, `workspaces.v1`, `workspace-cleanup.v1` | The project and worktree routes, and the separate stale-registration `/cleanup` |
| `providers.refresh.v1` | `POST /v1/providers/refresh` |
| `pty.v1` | Terminals (`/v1/ptys`); `ifNone` and `created` came later, so a `pty.v1` server may ignore the one and leave out the other |
| `remote-chat-scope.v1` | The server confines a published chat's requests to its chat tree; the Cloud connector does not serve through a server without it |
| `session-archive.v1` | Portable session archives |
| `thread-create-id.v1` | A client-chosen `id` on `POST /v1/threads` |
| `turn-work-stop.v1` | `POST /v1/threads/{id}/work/stop`; a scheduled run on a server without it fails when it has work to stop, and leaves that work running |
| `workspace-history.v1` | Git review and undo/redo; the CLI and TUI use a running folder server only when it has this and `pty.v1` |
| `browser.v1`, `browser-drafts.v1` | The browser host routes (servers with a browser broker) |
| `browser-extension.v1` | Haarness for Chrome: the extension host route and its settings |
| `background-commands.v1` | Shell commands in the background: `run_in_background`, `bash_output`, `bash_stop`, the `/commands` routes and events, `followsBackground` and `backgroundCommands` |
| `input-settings.v1`, `browser-settings.v1`, `usage-statistics.v1` | The management resources of those names |
| `computer-use.v1` | The `computer-use` management resource: computer use settings, status and `resume` on macOS, and the `computer_use.updated` event when the person pauses an agent (see [Computer use](COMPUTER-USE.md#settings-and-api)) |

`rest`, `sse`, `network.attach`, `attachments.inline-upload`, `files.base64-write.v1`,
`files.preview.v1`, `mcp`, `skills`, `subagents`, `workflows`, `workflows.read`,
`goals`, `ultracode`, `opentui`, `tool-catalog.v1` and `lazy-tools.v1` name
features every current server has; no client in this repository branches on them.

## Interactive configuration and sharing

`POST /v1/manage/{resource}` accepts an authenticated JSON action and returns a
`ManagementView` (`title`, `lines`, `fields`, `entries`, optional `submit`
and `data`). The form resources are `providers`, `mcp`, `schedules`, `hooks`,
`memory`, `profiles`, `sharing`, `remote-control` (see
[remote access](REMOTE-ACCESS.md)), `marketplace-ui` and `capabilities-ui`.
Begin with `{"action":"view"}`; `sharing` and `remote-control` also require
`threadId`. `input-settings`, `browser-settings`, `usage-statistics` and
`computer-use` answer a view whose `data` holds their settings (advertised as
`input-settings.v1`, `browser-settings.v1`, `usage-statistics.v1` and
`computer-use.v1`), and `capabilities` and
`marketplace` answer plain JSON (the SDKs' `capabilities()` and
`marketplace()`). Render fields, preserve the returned submit/revision metadata, merge
edited values into that submit object, and send it to the same resource. An
entry's `confirm` text requires explicit user confirmation before its request is
submitted. `secret` fields must use masked input and never be copied to logs.

TypeScript exposes `manageResource(resource, body)` (and `managementView()`,
typed as a `ManagementView`); Python exposes `manage_resource(resource, body)`. These are user-management APIs, separate from
model tool execution. Errors leave the client draft intact.

`POST /v1/manage/assets` serves the structured definition editors. Send `kind`
(`agent`, `command`, or `skill`) and `action` (`list`, `get`, `create`, `edit`,
`customize`, or `delete`; a skill also takes `import` with the `path` of a
skill folder or `SKILL.md`). It returns definition rows/details or a mutation result,
rather than a `ManagementView`. Writes use the connected server's configuration;
`scope` is `global` or `local`. A listed row from the
[system folder](CONFIGURATION-SCOPES.md#system-folder) has `scope: "system"` and is
read-only; sent back as a request's scope, `system` reads as no scope. `customize` creates a same-name override from a
built-in or inherited definition, retains agent permissions and skill support
files, and refuses to overwrite an existing custom definition. Returned
`customized` metadata identifies overrides; deleting one restores the underlying
definition. Plugin files remain unchanged. Changes trigger the normal runtime
configuration refresh. This endpoint uses the same authentication as other
management APIs and is routed through the selected remote workspace.

Sharing's preview action stores a private, immutable text preview. Its create
action publishes only that reviewed preview and returns `/s/{token}`; resolve
this against the server host origin, outside a project gateway path. The public
HTML route needs no bearer token. Links expire and can be revoked through the
authenticated sharing manager. Sharing does not publish session credentials,
attachments or a restorable archive. Preview text itself must be reviewed for
secrets. See [interactive parity and verification](records/2026-09-12-tui-parity.md)
for client workflows, permission handling and verification evidence.

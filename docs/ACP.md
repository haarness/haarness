# Agent Client Protocol

> **User guide:** [Use Haarness from your editor](https://haarness.ai/docs/server/acp), with editor
> set-up. This page is the engineering view.

`haarness acp` lets an editor that speaks the [Agent Client Protocol](https://agentclientprotocol.com)
use Haarness as its agent. The editor starts the command and talks newline-delimited JSON-RPC over
its stdin and stdout. The adapter is a client of the folder's ordinary Haarness server, not a second
runtime: it starts or reuses that server, and every editor session is a durable Haarness chat that
the TUI, Desktop and the API also see. Closing the editor ends the bridge, never the server's work.

```sh
haarness acp                                   # the current folder
haarness acp --workspace ~/src/app -m openai/gpt-5.6 --agent build
haarness acp --yolo                            # approve requests for this bridge (not Chrome sites)
```

`--provider`, `--model` and `--agent` apply to sessions the editor creates; a loaded session keeps
its own.

## Protocol surface

Implemented in `crates/haarness-cli/src/acp.rs` on the `agent-client-protocol` crate, protocol
version 1.

| Direction | Messages |
| --- | --- |
| Editor → Haarness | `initialize`, `session/new`, `session/load`, `session/prompt`, `session/cancel`, `session/set_config_option`, `session/close` |
| Haarness → editor | `session/update` (text, reasoning, tool calls and results, plans, usage), `session/request_permission`, `$/cancel_request` |

`initialize` advertises `loadSession`, image, audio and embedded-context prompts, and MCP over HTTP and SSE
(stdio is always supported).

- **Notes.** The line Claude 5.5 and later, Fable and Mythos 5 write for the person before a tool call, which those models
  send as thinking, reaches the editor as message text (`agent_message_chunk`), live and on
  `session/load`. A rare long one has already gone out as thought chunks before it ends.
- **Sessions.** A session id is the Haarness chat id. `cwd` must be absolute and resolve to the
  workspace the bridge was started for; `additionalDirectories` is refused, so an editor cannot point
  a running server at another checkout. `session/load` replays the chat's stored items as updates.
- **What a session asks for.** `_meta` of `session/new` and `session/load` may carry:
  - `systemPrompt`, as `{"append": "…"}` or a string: added to the system prompt of every turn the
    session's prompts start, after the project's `AGENTS.md` and the person's instructions. Haarness
    keeps its own prompt either way. The chat keeps the text for the turns it starts itself (queued
    messages, background results); a session that sends none clears it.
  - `haarness.tools`, a map of Haarness tool names to `true` or `false` (`{"bash": false,
    "mcp__github__delete_repository": false}`): `false` takes the tool away from the session's turns,
    from the model's list and as a hard refusal of a call. `question` and `preview` are always off,
    since an editor shows neither.

  A `_meta` of another shape is refused with `-32602`.
- **Options.** `session/new`, `session/load` and `session/set_config_option` answer with
  `configOptions`: `model` (every model of the connected providers as `provider/model`, grouped by
  provider), `effort` when the model reasons (`default` and each level it takes) and `mode` (`review`,
  `auto` or `yolo`, how the chat's requests for approval are answered). Setting `model` changes the
  chat's model and drops a chosen level the new model does not take; `effort` goes with each prompt of
  the session; `mode` sets the chat's approval mode, which the server may refuse (`yolo` where it is not
  allowed).
- **Prompts.** Text blocks become the message; image and audio blocks, and embedded PDF, image, audio
  or video resources, become attachments; an embedded text resource and a resource link are added to
  the text with their URI. An image block that carries no data but a `uri` is added to the text as a
  resource link to that address (Haarness never downloads it), or attached when the address is a
  `data:` URL; one with neither is refused. Other blocks are refused. A turn that completes ends with `end_turn`, a
  stopped one with `cancelled`, and a failed one as an error. A prompt the server refuses (the chat
  already has a turn running, started in another window or run; a hook blocks the prompt) is an
  invalid request (`-32600`) whose message is the server's own sentence (`prompt blocked by a hook:
  <reason>` for a hook's block); a turn running elsewhere runs on.
- **MCP servers** the editor passes are added to the server as `acp-<chat id prefix>-<name>`; a stdio
  server's command must be an absolute path. A session's servers live while it is open, through
  configuration reloads, and every chat of the project is offered their tools meanwhile. Two agent
  processes on one chat (the same session open in two windows, an editor that reconnects before its old
  process has exited) share them, and an *Allow while Haarness is running* answer for one of their tools
  holds in either. When the project's server is replaced (an update) or stopped, the next prompt reaches
  the one serving the project now, starting it if needed, and sets the session's servers up there again.
  They are let go when the editor closes the session (`session/close`) or the connection, or stops
  `haarness acp` with SIGTERM, SIGINT or SIGHUP; killed with SIGKILL (Zed stops its agents so), the
  process cannot say so, and on macOS and Linux the project's server lets them go once it sees the process
  has ended, within 30 seconds or at the next listing of its servers. On Windows, and for an editor whose
  agent runs in another pid namespace (a Flatpak sandbox), it cannot see that, and a killed agent's
  servers stay until the project's server stops. One turned off through the API stays off while that
  project server runs, also for an agent process that sets the chat's servers up again after a restart;
  a session the editor opens or loads afterwards asks for it again (see [MCP servers in the API](API.md)).
- **Approvals** offer *Allow once*, *Allow while Haarness is running* (only when the request allows
  more than once; *Allow in this chat* for a site in the user's Chrome) and *Reject*. The editor is
  asked one request at a time. A request settled first somewhere else (another app, a sibling's
  answer) is withdrawn with `$/cancel_request`. One still shown when the turn ends stays up: the
  prompt ends once it is answered or settled.
- **Subagents.** Tool calls and approvals of the subagents and workflow agents a prompt starts arrive
  on the editor's session while that prompt runs, titled `<subagent> · <call>`, with
  `_meta.haarness.childSessionId` and `childTitle`.
- **Tool kinds** map from Haarness tools: `read`/`list` → read, `write`/`edit`/`multiedit`/
  `apply_patch` → edit, `glob`/`grep` → search, `bash` and `bash_stop` → execute, `bash_output` →
  read, `webfetch` → fetch, `todowrite`/`task`/`goal` → think, anything else → other. A todo list is
  sent as a plan. An `apply_patch` call is titled after the first file its patch names (`Edit
  src/lib.rs and 2 more`).
- **Locations.** A call and its result carry `locations`, as absolute paths the editor can open and
  follow: the `path` of `read`, `write`, `edit` and `multiedit`, and the `filePath` of `lsp`; every
  file an `apply_patch` patch names, both ends of a move included; the folder `glob`, `grep` and
  `list` look in (the chat's folder when the call gives no `path`); and for a `batch`, those of its
  steps. As the tools do, the bridge reads a relative path from the chat's folder and a leading `~`
  as the home folder. A path in the workspace is spelled from the `cwd` the editor opened the session
  with, even when that reaches the folder through a link or a mapped drive, so the editor finds it
  in its own project. Other tools name no location.
- **Diffs.** The result of a call that changed files carries, after its text, one `diff` per file
  from the before and after texts the server recorded (`metadata.diffs`, and each step's for a
  `batch`), spelled as its locations are: `oldText` is absent for a new file and `newText` is empty
  for a deleted one. A binary file, or one over 32 KiB (whose change the server keeps as a diff of
  the changed lines rather than its texts), gets no diff, and a
  prompt's diffs carry at most 1 MB of text in all; the text result still names every file. A load
  replays the diffs as well, with the same limit; when the chat holds more, the latest are the ones
  sent.
- **Usage.** After each prompt, and after `session/load`, a `usage_update` says how many tokens the
  chat's context holds (`used`, the number the Haarness apps show) out of the model's window (`size`),
  and what the chat and its subagents have cost so far in USD when the turns are priced, with the
  chat's model as `_meta.haarness.model` (`provider/model`). It is sent only when the model states its
  window; the prompt's response carries no usage.
- **Names in `_meta`.** A tool call carries `_meta.haarness.toolName`, Haarness's name for the tool,
  and for an MCP tool `mcpServer` and `mcpTool`, the server as the editor named it. A request for
  approval carries `_meta.haarness.permission`, the permission it asks for (`bash`, `edit`,
  `external_directory`, `mcp__server__tool`).
- **Failed turns.** A prompt whose turn failed answers with error `-32603`, the failure's words as its
  message, and in `data` the words again (`error`) and why as `kind`, one of the kinds usage statistics
  count (`rate_limited`, `quota`, `auth`, `model_unavailable`, `context_overflow`, `overloaded`,
  `provider_error`, `network`, `timeout`, …).
- **The project's server.** The bridge talks to the project's Haarness server, which it starts when
  none runs, detached, and which outlives it. That server keeps the environment it started with (keys,
  base URLs): a client that changes them stops it first (`haarness --workspace DIR serve --stop`).
- **Commands in the background.** The bridge does not follow background work up, so an agent's
  foreground command never moves to the background by itself; one the agent starts there with
  `run_in_background` stops after `execution.shell_timeout_ms` (or the agent's own `timeout`, when it is not 0), and
  its end reaches the chat as a turn of its own on the server.

The rest of the behaviour (Auto review notes in titles, requests raised between prompts, reconnects)
is described under [Servers and clients](REFERENCE.md#servers-and-clients), and the design rule under
[Architecture](ARCHITECTURE.md#extension-surfaces).

## Tests

```sh
cargo test -p haarness-cli acp                    # unit tests in acp.rs
cargo test -p haarness-cli --test acp_e2e         # a real bridge and server with the echo provider
```

`acp_e2e` drives `haarness acp` over stdio: session creation, tools, permissions and durable reload;
subagent requests named after the subagent; requests withdrawn when settled elsewhere; requests raised
between prompts; Auto review blocks, live and on reload; locations and diffs of edits, live and on
reload; and the usage update after a prompt and a load, against a local endpoint whose model states
its window.

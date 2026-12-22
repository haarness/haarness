# Usage statistics

What the daily usage summary contains, when and how it is sent, and every way to turn it off. For developers changing the report, and for operators who need to keep CI or a fleet out of it.

> **User guide:** [Data and storage](https://haarness.ai/docs/security/data-and-storage).

Haarness shares a small daily summary of how it is used with Haarness Cloud, so the team can see which models, tools and features people rely on, and find and fix what fails. It is on by default, and you can turn it off at any time.

## What is sent

One snapshot per UTC day for the last seven days, computed from the history already on your computer (the same history `haarness stats` reads):

- **Per day:** chats, turns (completed, failed, stopped), turns run by subagents and by schedules, input/output/cache tokens, known cost in USD, tool calls and tool errors, files changed and lines added/removed. A subagent is part of the chat and the turn that started it: its thread is not another chat, and the outcomes count only the turns you started, so a subagent that failed while its turn went on to finish is no failed turn (it shows as an error of the `task` tool). Its turns, tokens and tool calls count with the rest.
- **Per model:** provider and model id, turns, tokens and cost. Providers are named only when Haarness ships them (with their presets), and model ids only when Haarness's own model catalog lists them: a fine-tune or any other model is reported as `other`. Azure, Google Vertex and Amazon Bedrock model ids name your own deployments and inference profiles, so those models are reported as `custom`. A provider you configured yourself is reported as `custom` without its model; local runtimes (Ollama, LM Studio) report their models as `local`.
- **Per tool:** calls and errors for each of Haarness's built-in tools, `multiedit`, `batch`, `lsp` and the Cloud, memory and session tools among them; the browser's tools count as `browser` and computer use's as `computer`. Every MCP tool counts as `mcp`; every plugin or extension tool, and a tool name a model made up, as `other`.
- **Per failed turn:** each turn of the day that failed (the ones counted as failed above; the latest 50 of a day), with:
  - its id (a random id the history gave it) and when it started;
  - why it failed, as a kind from the fixed list below, read on your computer from the error the turn stored;
  - the provider and model, named as in the per-model counts;
  - the Haarness version that ran it (`unknown` for turns recorded before versions were);
  - the error message the transcript shows, scrubbed and cut to 500 characters (see below); a hook's refusal is sent without its words, which are your own script's;
  - how long it ran, how many tool calls and tool errors it had, its input and output tokens, and the last tool it called (named as in the per-tool counts).

  | Kind | The turn failed because |
  | --- | --- |
  | `rate_limited` | a limit on requests or tokens per minute was hit |
  | `quota` | a day's allowance was used up, or the account is out of credit or over its budget |
  | `auth` | the provider isn't connected, or refused or expired the key or sign-in |
  | `model_unavailable` | the model is retired, outside the plan or region, or not downloaded |
  | `unsupported_input` | an attachment the model can't take |
  | `context_overflow` | the chat or the message is too long for the model |
  | `overloaded` | the provider was overloaded or unavailable, even after retries |
  | `provider_error` | the provider answered with a server error |
  | `invalid_request` | the provider refused the request as invalid |
  | `endpoint` | the configured address doesn't speak the provider's API |
  | `network` | the provider couldn't be reached, or the connection broke |
  | `timeout` | the provider answered nothing in time |
  | `incomplete` | answers kept ending before they were done |
  | `empty_reply` | the model sent back an empty reply |
  | `blocked` | the provider's safety check stopped the response |
  | `tool_call_unreadable` | the model's tool calls couldn't be read or didn't match their tools |
  | `compaction` | compacting the chat failed |
  | `hook` | a hook refused the prompt |
  | `internal` | Haarness itself failed |
  | `other` | anything else |

  The kinds are `haarness_core::FailureKind`; Haarness Cloud counts a kind it doesn't know yet as `other`.
- **Tool error messages:** what a call that failed answered, scrubbed and cut to 300 characters, with the tool, provider, model and version, and how many calls answered the same. They are sent for Haarness's own file, search, web, task, skill, todo and workflow tools, `apply_patch`, `preview`, `bash_output` and `bash_stop`, and the browser's tools, and only Haarness's own words of them:
  - Whatever a refusal of any of these tools quotes, in double quotes, backticks or single quotes (a value the model gave, a pattern, a path, a permission rule), is sent as `<text>`, or as `<path>` when it reads as a path. Haarness's fixed wording stays as it is: the names of its tools, its tools' fields and the values their own schemas allow (`replaceAll`, `path`, the values after "expected one of"; not those of `StructuredOutput`, whose schema is the caller's), the patch markers, and quotes holding punctuation alone (`' '`, `'-'`). Apostrophes quote nothing. Where the words cannot say where quoted text ends, more is masked: a quote nothing closes on its line (one cut off where Haarness keeps at most 2,000 characters of an error) is masked to the end of the line, and quoted text that holds its own quote character (a code fence, a template string, a command with quotes in it) is masked to the last close on its line. Paths that are not quoted go as described below.
  - `apply_patch`: the lines of the file or the patch a refusal quotes are sent as `<code>`, and so is all of a patch's first line when it does not begin with the patch marker.
  - `bash_output` and `bash_stop`: the first line only, without the list of the chat's commands (their command lines among them); a command id is sent as `<id>`, and the signal a model asked for as `<text>`.
  - `preview`: its refusals name no path; a file it cannot find is sent as `<path>`.
  - The browser's tools count as one, `browser`, with the tool's name leading the words. Only Haarness's own sentence is sent, not what follows it after `Details:` (what the page, its scripts or the browser said); of an error a script of Haarness's own threw in the page, the first line, not its stack; a page script's error is not sent. A key the model asked to press is sent as `<key>`.
  - A hook's refusal of a call, of any tool, is sent as `refused by a hook`, and what hooks add to a call's answer is cut off: a hook's words are your own script's.

  A command's output (`bash`), a page, a screen, a memory and the words of an MCP server or an extension are never sent: their errors only count, per tool.
- **Per version:** the day's turns by the Haarness version that ran them (completed, failed, stopped), so a version's failures are counted against its own turns.
- **About the app:** the Haarness version, operating system, CPU architecture, release or development build, and a random installation id stored in `<data>/telemetry/state.json`.

Error messages are scrubbed on your computer before anything is sent. Out go credentials (as Haarness's logs lose them: keys, tokens, passwords, signed addresses), email addresses, paths and file names, web addresses and host names other than the public services Haarness talks to (their address stays, without its query), IP addresses other than this computer's, numbers of nine digits or more (account and project numbers), and the names of providers and models you configured yourself. What is left is Haarness's wording and the provider's, which is what tells one failure from another. `haarness telemetry preview` shows the messages exactly as they would be sent.

A Haarness Cloud older than failure details refuses them; the report then goes again without them, so no day's counts are lost.

**Never sent:** prompts, model answers, tool arguments, a command's or MCP tool's output, code, file names, paths, project or chat titles, custom provider, model or tool names, environment variables or credentials.

When you are signed in to Haarness Cloud, the report carries your sign-in token, so your statistics are linked to your account (and appear together across your computers). Otherwise the report is anonymous: only the installation id ties reports together.

See the exact report, at any moment:

```sh
haarness telemetry preview
```

Desktop shows the same report under **Settings → General → Share usage statistics → See what's shared**; the TUI under `/usage-statistics` → **Show what is shared**.

## When it is sent

A running Haarness server checks a minute after it starts and then every five minutes. It sends the first report once there is activity to report, then when the last report is more than six hours old, and once more right after you sign in to Haarness Cloud (again after signing in as someone else), so this computer is linked to your account at once. Signing in sends that one itself, beside the sign-in and without delaying it: `haarness login` (also Desktop's sign-in) and a Cloud sign-in from the model list. A sign-in opened and then abandoned changes nothing. When servers on this computer are signed in differently (an API key in one terminal, say), each keeps its own six-hour schedule: two sign-ins send up to two reports every six hours. After a check that found nothing to send, the next ones only look at when the history files last changed, and read the history again once something was written (or six hours on). An attempt that failed holds the next scheduled one back half an hour, so an offline computer tries twice an hour at most; the report after a sign-in still goes at once. Each day's snapshot replaces the one Cloud already has for that day, so several servers, retries and restarts never count anything twice. `haarness telemetry send` sends now.

Reports come from the background server that the TUI, Desktop and `haarness run` start, so automation reports too. To keep CI and scripts out of the statistics, set `HAARNESS_TELEMETRY=0` there. Haarness's own test harnesses do. A script or spec that leaves out the person's `HAARNESS_*` settings starts Haarness through `scripts/e2e_env.clean_env` or `apps/desktop/e2e/fixtures/isolated-env.ts`, and one that builds its environment from scratch adds `e2e_env.ISOLATED`; both mean `HAARNESS_TELEMETRY=0` and Cloud on a closed loopback port. The SDK fixture server, tmux panes built with `scripts/e2e_tmux.pane_command`, `scripts/test-all.sh` and the Playwright config default to `HAARNESS_TELEMETRY=0` too (`usage-statistics.spec.ts` turns it on with Cloud on a closed port). `scripts/tests/test_e2e_isolation.py` scans every script and spec and fails when one leaves the values out.

## Turn it off

Any of these:

- Desktop: **Settings → General → Share usage statistics**.
- TUI: `/usage-statistics` (or `/telemetry`) → **Stop sharing usage statistics**.
- CLI: `haarness telemetry off` (`haarness telemetry on` turns it back on; `haarness telemetry status` shows the current state).
- Environment: `HAARNESS_TELEMETRY=0` (also `false`, `off`, `no` or `disabled`), or `DO_NOT_TRACK=1` (or `true`). The environment wins over the setting; `HAARNESS_TELEMETRY=1` (or `true`, `on`, `yes`, `enabled`) turns sharing on whatever the setting or `DO_NOT_TRACK` says. While the environment decides, Desktop and the TUI show the choice without letting you change it.

The setting is stored as `"telemetry": {"usage": false}` in the global `haarness.json`. Project configuration cannot change it: a repository you clone can neither turn sharing on nor off for you.

Cloud keeps usage statistics for 400 days; see the [privacy notice](https://haarness.ai/privacy). Development builds send to the local Cloud stack (`http://127.0.0.1:18080`), like every other Cloud call.

## Not to be confused with tracing

[OpenTelemetry tracing](OBSERVABILITY.md) is a separate, off-by-default export of detailed spans to a collector you choose. Turning usage statistics off does not affect it, and tracing never sends anything to Haarness.

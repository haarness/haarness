# Sign in to Haarness

How the CLI, TUI and Desktop sign in to a Haarness account and use it: Cloud models and routers, billing, Cloud agents and workspaces and the model tools that drive them, where account credentials live, and how development builds sign in to a local Cloud stack. For developers working on the account client and anyone scripting Cloud from the CLI.

> **User guides:** [Sign in and secure your account](https://haarness.ai/docs/cloud/sign-in), [Credits and plans](https://haarness.ai/docs/cloud/credits-and-plans), [Cloud workspaces](https://haarness.ai/docs/cloud/workspaces), [Reuse a setup with Cloud agents](https://haarness.ai/docs/cloud/agents).

Run `haarness login`, finish sign-in in your browser, then choose a model under **Haarness Cloud**. For an SSH or headless terminal, use `haarness login --device` and approve the displayed code from another device; `--no-browser` prints the sign-in link instead of opening a browser, and `--json` prints the link and the result as JSON lines for a program driving the sign-in. `haarness cloud login` and `haarness auth login haarness` are aliases for the same account flow (`--method headless` on the latter means `--device`). In the TUI, `/connect haarness` (or **Haarness Cloud** in the first-run picker) runs the same sign-in without leaving the terminal and lands in the Cloud model picker; **Manage providers → Haarness Cloud → Sign out of Haarness** signs out again.

`/billing` (alias `/credits`) in the TUI shows the plan and balances with the next step as a row to choose: **Add credits**, **Choose a plan** (or **Change plan**) and **Usage** open the matching Cloud page in your browser; `/billing open`, `/billing topup` and `/billing usage` open those pages directly. An account that can still start the free trial gets **Start free trial** as the first row. Without a plan or trial, purchased credits pay for Cloud models as they are, and running out is answered with the trial (while it can still be started), more credits or a plan, never with overage. On a plan, purchased credits are only spent once overage is on; when they are waiting on it, `/billing` says so and offers **Turn on overage**. A refused request explains the same instead of reporting a raw `402`, naming the Billing page's address so Desktop and `haarness run` readers can open it too. From a shell, `haarness account --billing` prints the selected account's plan, credit balances and billing links (`--json` for the structured summary).

A person's own new account starts with free starter credits, so its first Cloud prompt answers with no card, trial or plan. `haarness login` says Cloud is ready and how many there are; `/billing`, `haarness account --billing` and Desktop's account dialog call that balance **Starter credits** until something is bought. Once they are spent, `haarness login`, `/billing` and Desktop say so, the TUI's home screen shows its no-credits line (below), and the next refused request reads "Your Haarness Cloud credits have run out." followed by the trial, credits or a plan.

An account Cloud gave no credits (a team's) holds none: no plan, no trial and nothing purchased, so Cloud models refuse every request until one of those comes in. `haarness login` says so instead of "Haarness Cloud is ready", with the Billing link; the TUI's home screen says `no Haarness Cloud credits · /billing to start the free trial or choose a plan` while the chat's model is a Cloud one; and the first refused request reads "This account has no Haarness Cloud credits yet. Start the free trial or choose a plan under Billing at …" rather than speaking of included credits and overage.

While the account has no credit that can pay (nothing included left, and purchased credits none, waiting on overage on a plan, or on hold; under a cent counts as none), a new chat's automatic model comes from another connected provider that can answer, such as your own key or a model Ollama or LM Studio runs on this computer: in the TUI, in Desktop (for this computer's projects), in `haarness run` and for a chat the server creates without a model. Haarness Cloud stays listed and can be chosen, a model you pick, name with `-m` or configure is kept, and with nothing else connected Cloud stays the default. Once the account can pay (the trial started, a plan, or credits that pay: any without a plan, or with overage on), Cloud takes its usual place again: the TUI's untouched new chat and Desktop's new-chat model follow the account's billing at once, and the server reads it again within 15 seconds of its next model-list read.

Desktop has **Sign in to Haarness** in its sidebar and **Use Haarness Cloud** in Connect provider. The account dialog shows available credits and Cloud workspaces, with links to billing and usage. Existing provider keys and self-hosted router connections continue to work independently.

Signing in to OpenAI with ChatGPT connects the **OpenAI** provider. Choosing
**Haarness Cloud** uses the signed-in Haarness account and Cloud's upstream API
credentials. TUI and Desktop share both credential stores when they use the same
profile; a ChatGPT subscription's model access and quota do not transfer to
Cloud's API account.

Cloud model capabilities come from the routed provider's catalog. The model
picker shows its supported reasoning levels, and `/reasoning` exposes the same
choices in TUI. A non-reasoning model has no reasoning slider. Tools, images,
context limits and opaque reasoning history follow the provider contract; a
public Cloud model ID can differ from its upstream ID.

For an ordinary turn, the client lets Cloud choose an output allowance instead
of requesting the model's full output capacity. Cloud caps that allowance at
32,768 tokens, the model ceiling, and its available pending-request monetary
allowance. An
explicit agent/extension output limit is still honored subject to admission.
Cloud reserves and forwards the same bound, then settles actual provider usage.
An exhausted pending-request allowance is reported separately from upstream
provider quota. Provider outages, retired models and API-account restrictions
can still prevent a listed model from serving a request.

Cloud runs a sign-in's requests eight at a time and 300 a minute, and each
router has a limit of its own. A request over one of them is not an error the
turn ends on: it is sent again after 2, 4, 8 and 16 seconds (each a random part
of a second later, so agents refused together spread out), or as long as Cloud
says (`Retry-After`) for a full minute or router. A fan-out of more
than eight agents waits this way for a free slot. If Cloud is still busy after
that, the reply says so and suggests trying again once another chat or agent
finishes.

Each sign-in is named after the app and the computer in Cloud's **Settings → Devices**: `Haarness CLI on Studio`, or `Haarness Desktop on Studio` when Desktop signs in (it runs `haarness login` with `HAARNESS_LOGIN_APP=desktop`). The computer name is the one Remote control shows: macOS's computer name, else the host name.

`haarness account` shows the signed-in user and selected account (`--json` for the full status); `haarness account --select <account-id>` switches it. `haarness logout` removes local credentials and revokes the login. Sign-out does not stop running Cloud workspaces; stop them separately to stop compute usage. If Cloud is unreachable during sign-out, credentials are removed locally and the command explains how to revoke the session online.

## Cloud routers

Haarness Cloud model requests go through one of the account's Cloud routers: the account's default, unless you choose another. `/router` (alias `/routers`) in the TUI lists them with the one in use marked and opens sign-in first when you are signed out; `haarness account --routers` prints them as JSON, and `haarness account --router <router-id>` chooses one. Desktop's account dialog shows a **Model router** choice when the account has more than one, grouped into routers that spend **Cloud credits** and routers that use **your provider keys** (no Cloud credits). The choice is saved on this computer, in `routers.json` in the account folder, separately for each Cloud service, account and API key, so switching accounts never carries it over. A self-hosted router you run is a provider connection instead; see [Connect Haarness Router](ROUTER.md).

## Cloud agents and workspaces

A cloud agent is a reusable template containing instructions, model/reasoning defaults,
repository, SSH deploy key, pinned hosts, environment, startup command and runtime size.
Each workspace is an independent Fly runtime with its own persistent files and chats.
Editing a template affects future workspaces; existing workspaces retain their captured version.
Templates have no compute charge. Running workspaces use your plan's concurrency and compute allowance;
stopped workspaces retain billable storage.

Create a template in the Cloud website's **Cloud agents** page, or pass its JSON definition
to `haarness cloud agent create --file agent.json`. Environment values are write-only;
the returned public deploy key can be added to your repository.

```sh
haarness cloud agent list
haarness cloud agent show AGENT_ID
haarness cloud workspace create --agent AGENT_ID --title "Investigate issue" --json
haarness cloud workspace create "My repo" --repo https://github.com/owner/repo.git
haarness cloud workspace list
haarness cloud workspace attach WORKSPACE_ID
haarness cloud workspace stop WORKSPACE_ID
haarness cloud workspace start WORKSPACE_ID
haarness cloud workspace rename WORKSPACE_ID "New title"
haarness cloud workspace delete WORKSPACE_ID
```

Create/start/stop return once accepted. Wait for `running` before attaching. Attach resumes the
most recent conversation. Desktop offers **Haarness account → Cloud workspaces → New workspace**
with a template picker; **Manage agent templates** opens the browser editor. New conversations
honor the runtime's default agent and model in both TUI and Desktop.

Workspaces created before templates existed, and those made as Cloud sessions before the
rename, keep their files, chats and old URLs; Cloud accepts either id. `haarness cloud session …`
still works as a hidden alias of `haarness cloud workspace …`.

### Ask your assistant to use Cloud

After `haarness login`, the same tools are available to models in CLI, TUI and Desktop:

- `cloud_agent_manage`: find, inspect, create, update and delete templates, discover Cloud models,
  and retrieve a template's public SSH deploy key.
- `cloud_workspace`: launch independent workspaces, chat and read results, wait for a turn,
  interrupt, rename, stop, resume or delete a workspace.
- `cloud_chat`: list, create, rename and archive the separate chats inside one running workspace
  (they share its files and compute), and ask, read, wait on or interrupt one of them.
- `cloud_schedule`: run a prompt in a workspace's chat on Cloud's own timetable, independent of
  this computer (unlike the local `schedule` tool); it can wake a stopped workspace.

For example, ask: "Find my Repository helper cloud agent. Launch a workspace from it, ask it
to inspect the repository, and bring back the result." Follow up with "Ask that cloud workspace
to run the tests" or "Stop that cloud workspace and keep its files." The assistant returns a
workspace link you can open in Cloud to continue the same conversation and inspect files.

Permission rules written for the tool's old name, `cloud_agent_session`, still apply to
`cloud_workspace`.

You can also use a normal CLI run (with any connected tool-capable model):

```sh
haarness login
haarness run --provider haarness --model openai/gpt-5-mini \
  "List my cloud agents and workspaces. Do not start anything."
```

`--model haarness-cloud/openai/gpt-5-mini` is the equivalent fully qualified form.
With `--provider haarness`, upstream names such as `openai/...` remain Cloud model IDs.

Signing into a model provider alone does not sign into Haarness Cloud. These tools require
your existing Haarness login and selected account. They never start a login flow or accept
tokens, issuer URLs, or credential paths from the model. Use the Cloud editor/API to configure
write-only environment secrets.

Actions that start billable compute, submit remote work, or replace or delete Cloud resources ask
for approval each time: `cloud_workspace` create/start/ask/update/save_agent/delete,
`cloud_chat` ask, `cloud_agent_manage` create/update/delete and `cloud_schedule`
create/update/resume/run/delete. The permissive default profile, an allow rule, `--yolo`, Auto
approvals and a `PermissionRequest`/`PreToolUse` hook cannot skip that prompt, and it offers no
**Always** choice. A deny rule such as `cloud_workspace:delete:*` still refuses the action
without prompting.

Reads (`list`, `get`, `messages`, `wait`, `history`, `models`, `ssh_public_key`) and actions that
spend nothing or reduce spending (stopping a workspace, interrupting a turn, pausing a schedule,
renaming, archiving, creating an empty chat) follow ordinary permission rules. The plan agent can
inspect templates, workspaces and history but cannot launch or mutate them, even with an allow
override.

The tools are discoverable under **Cloud agents** in the tool catalog and can be loaded with
`load_tool` when lazy loading is enabled. Reads never start a stopped runtime. `ask` without
`workspaceId` creates an independent workspace. Omit `cloudAgentId` for freestyle work with inline
`configuration`, or list templates with `cloud_agent_manage` and pass a returned ID to inherit
its defaults. Inline configuration overrides those defaults. Follow-ups use the returned workspace/thread IDs.
`wait=false` submits the message after startup and returns without waiting for the reply.
Waits default to 120 seconds (maximum 600). A startup timeout reports `messageSubmitted:false`;
retry `ask` with that workspace ID once it is running. A running turn at timeout continues remotely:
use `wait` with its IDs instead of submitting another message. While an ask or a wait waits, each
read of the workspace (and Cloud's reads of a workspace that is starting) gives up at the timeout, or
five seconds after it began when that is later, so a workspace that stops answering holds the call
at most five seconds past it while a slow one still answers the reads that close it. A read left
unanswered ends the call with what is known and a `message` that says so: `status:"unanswered"`
before the turn could be read (an ask then reports `messageSubmitted:false`), the turn as last read
during the wait, `status:"starting"` with the last snapshot when Cloud stopped answering during
startup, and no `messages` when the history could not be read. Looking the workspace up and
attaching to it keep their own 30-second limit. Submitting a message, creating a chat or workspace
and starting one are never cut short, so the answer always says whether they happened. History supports `after`/`nextAfter`
cursors and `limit` (1–100); without `after`, it returns the latest page.

Waits use the account WebSocket for startup and the runtime SSE stream for turn/approval
changes. They subscribe before reading state, resync after reconnect, renew credentials/tickets,
and coalesce events while a snapshot is in flight. Healthy connections reconcile at most once
a minute; unsupported/disconnected streams retain the one-second HTTP fallback. Events never
replay a submitted message. Cancelling or dropping a wait closes its event subscription.

Remote permission prompts remain user approvals in the workspace's Cloud chat. The tool returns
`needs_attention` and its URL instead of approving them. A message the model sends to a Cloud
chat starts with `Message from another Haarness agent:`, so the remote chat (and Auto's reviewer
there, when it is in Auto) never reads it as the person's words. Cancelling a synchronous ask attempts
to interrupt only the turn it submitted; the workspace and files remain. Cancelling an observation
does not interrupt someone else's work. Stop releases compute while retaining storage, and delete
removes the workspace and its disk.

Create/start/stop return once the operation is accepted. Use `list` to check its state. Desktop provides the same actions in the account dialog. Saved Cloud projects contain account/workspace identifiers; attach tickets are acquired again when opened and renewed while connected. Workspace access through a revoked native login is rejected within the gateway's existing ticket-cache window (10 seconds by default). Existing open connections follow the gateway's stream policy.

## Session storage and development

CLI and Desktop use the same account client: PKCE with a loopback callback, or device authorization, rotating refresh tokens, a single retry after a rejected access token, and an OS file lock across processes. Cloud spends a refresh token when it answers and ends the whole sign-in when a spent one comes back, so a renewal runs on its own task: a Stop or timeout returns at once, and the renewal still saves the new pair for the next request. A token renewed ahead of its expiry (Desktop asks for five minutes of headroom) stays in use when the renewal fails in a way that may pass, such as Cloud or the network out of reach or a 408, 429 or 5xx answer: callers keep getting it until it expires, while a revoked sign-in still signs out and a token Cloud refused is never handed back. A renewal gives up after 30 seconds without an answer, freeing the next request, and a Haarness process that exits (a stopped server, a finished command) first waits up to 5 seconds for a renewal still running. A process killed outright cannot wait, and MCP servers' own OAuth renewals (made inside the MCP client while it connects) are not covered by this. Credentials are written atomically with owner-only permissions. Account refresh tokens are never passed to a workspace, renderer, project configuration or model provider upstream.

Release builds sign in to `https://haarness.ai`. **Development builds** (`cargo build`, the `target/debug/haarness` that Desktop's `npm run dev` and the TUI use) sign in to the local Cloud stack at `http://127.0.0.1:18080`, the address `haarness-cloud/scripts/dev-up.sh` starts, so trying a change never touches production accounts or billing. Desktop needs nothing extra: its account dialog, billing and Cloud workspaces all go through that binary.

| To | Do |
| --- | --- |
| Use another local stack for every dev build | Build with `HAARNESS_CLOUD_DEV_API_URL=http://127.0.0.1:29080` and, when the web app runs on its own dev server, `HAARNESS_CLOUD_DEV_WEB_ORIGIN=http://127.0.0.1:29173` (`cargo` rebuilds the account crate when they change; `~/.cargo/config.toml` `[env]` keeps them) |
| Point one run anywhere | `HAARNESS_CLOUD_API_URL` (and `HAARNESS_CLOUD_WEB_ORIGIN`) at run time, for any build; `HAARNESS_CLOUD_API_URL=https://haarness.ai` sends a dev build to production |

Production credentials live in `~/.config/haarness-cloud` (or `$XDG_CONFIG_HOME/haarness-cloud`), shared with the `haarness-cloud` CLI. Any other Cloud service keeps its own sign-in in `~/.config/haarness-cloud/services/<host>-<port>` (for example `services/127.0.0.1-18080`), so signing in to a local stack never signs a production install out. An absolute `HAARNESS_HOME` moves that folder to `$HAARNESS_HOME/config/account`, sharing nothing with the user's own sign-in. An explicit `HAARNESS_CLOUD_CONFIG_DIR` overrides all of these; when `HAARNESS_DATA_DIR` is set, native Haarness defaults to its `config/account` directory for isolated development. Set the explicit Cloud config directory when mixing both CLIs against a local stack. `--data-dir` changes runtime data, not the global account. The folder holds `credentials.json`, the selected account (`account.json`) and the Cloud router choice (`routers.json`). A `HAARNESS_API_KEY` (`hck_…` or `hcr_…`) is used instead of a stored browser sign-in without replacing it; see [API keys across clients](UNIFIED-API-KEYS.md).

Only HTTPS and loopback HTTP are accepted for account/router traffic; token-bearing requests do not follow redirects.

The API exchanges an authenticated native sign-in for a five-minute router credential. The router checks the login family, current membership, billing status and model restrictions. When the router refuses a cached credential before it expires (401), the client fetches a new one and sends the request once more. Automatic refresh does not create a user-visible developer API key. Explicit developer keys retain their own lifecycle. When a model's provider refuses because the account behind the key has no credit left (`provider_out_of_credit`), the chat says so at once, without retrying: on Cloud's own keys it says Haarness Cloud's account with that provider ran out and to choose a model from another provider; with your own provider key it says to add credit with that provider. A self-hosted Haarness Router's words are shown the same way.

Deploy the Cloud migration and API/router changes before distributing the native client. No production configuration or deployment is performed by the local test suite.

## Independently configured Cloud workspaces

Templates are optional. `haarness cloud workspace create --title "My work"` starts a blank workspace;
`--file workspace.json` accepts a creation body with `configuration` (instructions, model/reasoning,
MCP, agents, skills, permissions, repository/setup/resources) and optional write-only `environment`.
Add `--agent ID` to inherit a template and override supplied fields, or `--stopped` to prepare SSH access.

Stop and wait for a workspace to be stopped, then use `cloud workspace update ID --file settings.json`
with its current `version` and changed `configuration`. `cloud workspace save-agent ID --version N
--name "Template"` saves its last saved settings as an inert template with a fresh SSH key; environment
is copied only with `--include-environment`. Restart applies the saved settings while retaining files/chat.

The `cloud_workspace` model tool supports inline `configuration` without `cloudAgentId`, plus
`update`, `save_agent` and `ssh_public_key`. It never reads or sets environment secret values.
Desktop offers blank/template creation, instructions and advanced JSON settings; its **Workspace settings**
button opens the shared Cloud editor. CLI/TUI/Desktop continue to share the account login.
`haarness cloud workspace list --agent ID` lists only the workspaces started from one template, and
`haarness cloud workspace show ID` prints one workspace as JSON, including the `version` that
`update` and `save-agent` need.

## Verification

```sh
cargo test -p haarness-account
# Opt-in and live: they use an existing login and spend credits or Cloud compute.
HAARNESS_BILLING_LIVE=1 HAARNESS_CLOUD_API_URL=… HAARNESS_CLOUD_CONFIG_DIR=… python3 scripts/test-billing-tmux.py
HAARNESS_CLOUD_TOOLS_LIVE=1 HAARNESS_CLOUD_API_URL=… HAARNESS_CLOUD_CONFIG_DIR=… python3 scripts/test-cloud-tools-live.py
```

`test-billing-tmux.py` makes one small paid model call through the Cloud router and checks the
debit in the TUI's billing view; `test-cloud-tools-live.py` drives the Cloud model tools through a
disposable server and tmux TUI, creating and deleting only its own workspaces and template.

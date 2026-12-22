mod account;
mod acp;
mod auto_update;
mod browser;
mod browser_settings;
mod capability_state;
mod computer_cli;
mod config_specs;
mod desktop;
mod desktop_hooks;
mod extensions;
mod input_settings;
mod insights;
mod jsonconfig;
mod key_addresses;
mod layout;
mod logs;
mod management;
mod marketplace;
mod memory_settings;
mod otel;
mod plugins;
mod profile;
mod prompt_files;
mod reconnect;
mod remote;
mod remote_attention;
mod remote_cloud;
mod rendezvous;
mod router_connection;
mod upgrade;
mod usage_stats;

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand, ValueEnum};

use fs2::FileExt as _;
use haarness_core::{
    AgentRuntime, EventBus, McpRegistry, ProviderRegistry, SkillRegistry, ToolRegistry,
};
use haarness_mcp::{NativeMcpRegistry, StartEnd};
use haarness_protocol::{
    CreateThreadRequest, GoalActionRequest, GoalState, GoalStatus, ItemData, McpConfigureRequest,
    PTY_CAPABILITY, PermissionReply, PermissionReplyDecision, QuestionReply, RequestId,
    SCHEMA_VERSION, SESSION_ARCHIVE_CAPABILITY, ServerInfo, SessionArchive, StartTurnRequest,
    Thread, ThreadId, TurnId, TurnStatus, UpdateThreadRequest, WORKSPACE_HISTORY_CAPABILITY,
    WorkflowId, WorkflowRun, WorkflowStartRequest, WorkspaceCreateRequest, WorkspaceRemoveRequest,
    WorkspaceResetRequest,
};
use haarness_providers::{
    CopilotOAuthClient, Credential, CredentialStore, NativeProviderRegistry, OpenAiOAuthClient,
    XaiOAuthClient,
};
use haarness_scheduler::{
    CreateSchedule, RunSource as ScheduleRunSource, RunStatus as ScheduleRunStatus, ScheduleRun,
    Scheduler, Trigger as ScheduleTrigger, UpdateSchedule,
};
use haarness_server::{
    FilesystemSkillRegistry, NativeToolRegistry, ServerState, WorkflowRuntimeAdapter,
};
use haarness_store::SqliteStore;
use haarness_workflow_catalog::WorkflowCatalog;
use haarness_workflows::{ExecutorConfig, WorkflowCoordinator, WorkflowExecutor};
use haarness_workspaces::WorkspaceManager;
use opentelemetry::trace::TracerProvider as _;
use opentelemetry_sdk::trace::SdkTracerProvider;
use rendezvous::{
    RecordedProcess, RuntimeDiscovery, Standing, comparable_workspace, set_private,
    write_private_json,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest as _, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    ffi::{OsStr, OsString},
    fs,
    io::{self, IsTerminal as _, Read as _, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    process::{Command as ProcessCommand, Stdio},
    sync::Arc,
    time::{Duration, Instant, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::TcpListener,
};
use tracing::Instrument as _;
use tracing_subscriber::EnvFilter;
use uuid::Uuid;

#[derive(Parser)]
#[command(
    name = "haarness",
    version,
    about = "A coding agent for your terminal, editor and desktop",
    long_about = "Haarness is a coding agent that works in your project folder. Run it with no command to open the terminal UI here, or `haarness run \"...\"` to ask once without it."
)]
#[allow(clippy::struct_excessive_bools)] // independent global CLI switches, not state flags
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    /// Project folder to work in (default: the current folder).
    #[arg(long, global = true, default_value = ".", hide_default_value = true)]
    workspace: PathBuf,
    /// Override Haarness's data/config/cache root. Primarily used by isolated
    /// installations and native schedule runners.
    #[arg(long, global = true, env = "HAARNESS_DATA_DIR", hide = true)]
    data_dir: Option<PathBuf>,
    /// Compatibility flag. Project configuration is enabled by default.
    #[arg(long, global = true, hide = true)]
    trust_project: bool,
    /// Ignore project configuration and integrations; keep global configuration.
    #[arg(long, global = true, env = "HAARNESS_DISABLE_PROJECT_CONFIG",
        value_parser = clap::builder::BoolishValueParser::new())]
    disable_project_config: bool,
    /// Make --workspace this computer's chat home: the folder that holds the
    /// folders of chats without a project. It stays one, runs without project
    /// configuration and is left out of project lists.
    #[arg(long, global = true)]
    chat_home: bool,
    /// Log verbosity for the haarness crates: trace|debug|info|warn|error.
    /// Overrides HAARNESS_LOG / RUST_LOG. Logs always also land in
    /// <data>/logs/ regardless of this flag.
    #[arg(long, global = true)]
    log_level: Option<String>,
    /// Also stream logs to stderr (serve does this by default; under the TUI
    /// it garbles the display, so redirect stderr when using it there).
    #[arg(long, global = true)]
    print_logs: bool,
    /// Approve every permission request without asking, for this command
    /// only: a run, the terminal UI it opens, ACP. With `serve`, every chat
    /// on that server, until it stops.
    #[arg(long, global = true, visible_alias = "dangerously-skip-permissions")]
    yolo: bool,
    /// Put the chat this command opens, starts or continues in Auto: its
    /// server's reviewer model then answers eligible requests (approving
    /// routine ones once, leaving the rest to a person), whichever app shows
    /// the chat, until someone switches it back to Review. Permission
    /// denials and requests that always ask still hold. A `run` with no
    /// terminal refuses each request that still needs a person and goes on
    /// (five in a row stop it); it exits with status 3 when it refused any.
    /// The same as `--approvals auto`.
    #[arg(long, global = true, conflicts_with_all = ["yolo", "approvals"])]
    auto: bool,
    /// Put the chat this command opens, starts or continues in this approval
    /// mode on its server, whichever app shows it, until someone changes it:
    /// review asks before risky steps, auto answers safe requests without
    /// asking (see --auto), yolo approves every request without asking.
    /// Permission denials and requests that always ask still hold in every
    /// mode. Unlike --yolo, which lasts for this command only, the chat keeps
    /// the mode.
    #[arg(long, global = true, value_name = "MODE", conflicts_with = "yolo")]
    approvals: Option<ApprovalsArg>,
    /// Open a specific chat by id. `--session` is an alias.
    #[arg(short = 's', long, global = true, visible_alias = "session")]
    thread: Option<Uuid>,
    /// Continue the last chat. A plain launch starts a new chat.
    #[arg(
        short = 'c',
        long = "continue",
        global = true,
        conflicts_with = "thread"
    )]
    continue_last: bool,
    /// Install the newest Haarness release in place, as `haarness upgrade`
    /// does (the terminal UI's home screen says when one is out).
    #[arg(long)]
    update: bool,
}
/// The modes `--approvals` takes, in the order every app lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum ApprovalsArg {
    /// Ask before risky steps.
    Review,
    /// Answer safe requests without asking.
    Auto,
    /// Approve every request without asking.
    Yolo,
}

impl From<ApprovalsArg> for haarness_protocol::ApprovalMode {
    fn from(value: ApprovalsArg) -> Self {
        match value {
            ApprovalsArg::Review => Self::Review,
            ApprovalsArg::Auto => Self::Auto,
            ApprovalsArg::Yolo => Self::Yolo,
        }
    }
}

/// Why `flag` is refused in a program that runs for an agent.
fn approvals_refused(flag: &str) -> String {
    format!(
        "Only you can let agents do more without asking, and this command runs for an agent (in its command, a hook or another program Haarness started), so {flag} was refused. Run it yourself, or switch approvals in the chat."
    )
}

/// Why registering an unregistered folder as a project is refused in a program
/// that runs for an agent against the user's live registry.
pub(crate) fn project_registration_refused(workspace: &Path) -> String {
    format!(
        "Only you can add a new project to Haarness, and this command runs for an agent (in its command, a hook or another program Haarness started), so '{}' was not registered. Open the folder yourself in Haarness, or pass an isolated --data-dir for a disposable run.",
        workspace.display()
    )
}

/// Whether this CLI invocation is a detached background child launched by
/// another Haarness command (`serve --daemon`, `remote enable`, or Desktop's
/// host-access launcher), whose origin is judged by its launcher.
fn is_background_child(command: Option<&Command>) -> bool {
    match command {
        Some(Command::Serve(ServeArgs {
            background_child: true,
            ..
        })) => true,
        Some(Command::Remote(args)) => args.is_background_child(),
        _ => false,
    }
}

/// Whether this CLI invocation runs for an agent (a server or connector
/// launched as a detached background child is judged by its launcher).
fn running_for_agent(command: Option<&Command>) -> bool {
    if is_background_child(command) {
        haarness_core::process_tree::parent_for_agent()
    } else {
        haarness_core::process_tree::this_process_for_agent()
    }
}

/// Whether `base_paths` targets the user's live workspace registry (either the
/// default user data folder or the data folder of an ancestor Haarness server).
pub(crate) fn targets_live_registry(base_paths: &Paths, from_parent: bool) -> bool {
    if is_default_data_dir(&base_paths.data) {
        return true;
    }
    #[cfg(unix)]
    if haarness_core::process_tree::below_server_in_cache(&base_paths.cache, from_parent) {
        return true;
    }
    #[cfg(not(unix))]
    {
        let _ = from_parent;
        if base_paths.root.is_none() {
            return true;
        }
    }
    false
}

/// Whether `data` resolves to the default user data folder (or its legacy
/// platform folder before XDG adoption).
fn is_default_data_dir(data: &Path) -> bool {
    let canonical = dunce::canonicalize(data).unwrap_or_else(|_| data.to_path_buf());
    let mut homes = Vec::new();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        homes.push(home);
    }
    if let Some(dirs) = directories::BaseDirs::new() {
        let home = dirs.home_dir().to_path_buf();
        if !homes.contains(&home) {
            homes.push(home);
        }
    }
    for home in homes {
        if let Ok(layout) =
            layout::Layout::resolve(&home, None, |key| std::env::var_os(key).map(PathBuf::from))
        {
            let default_data = dunce::canonicalize(&layout.data).unwrap_or(layout.data);
            if default_data == canonical {
                return true;
            }
        }
        if let Ok(layout) = layout::Layout::resolve(&home, None, |_| None) {
            let default_data = dunce::canonicalize(&layout.data).unwrap_or(layout.data);
            if default_data == canonical {
                return true;
            }
        }
    }
    if let Some(legacy) = directories::ProjectDirs::from("dev", "haarness", "haarness") {
        let legacy_data = dunce::canonicalize(legacy.data_local_dir())
            .unwrap_or_else(|_| legacy.data_local_dir().to_path_buf());
        if legacy_data == canonical {
            return true;
        }
    }
    false
}

/// Register (or reuse an existing registration of) `workspace`, refusing any
/// new registration into the live registry when running for an agent, and
/// refusing any folder inside a chat home.
pub(crate) fn register_workspace(
    base_paths: &Paths,
    workspace: &Path,
    chat_home_flag: bool,
    for_agent: bool,
    from_parent: bool,
) -> Result<haarness_protocol::WorkspaceInfo> {
    let workspace_manager = base_paths.workspace_manager()?;
    let existing = workspace_manager.find_by_path(workspace)?;
    if existing.is_none() && for_agent && targets_live_registry(base_paths, from_parent) {
        if workspace_manager.is_inside_chat_home(workspace)? {
            // Let register_local produce the specific chat-home message.
            return workspace_manager
                .register_local(workspace)
                .map_err(anyhow::Error::new);
        }
        anyhow::bail!("{}", project_registration_refused(workspace));
    }
    if let Some(existing) = existing
        && for_agent
        && (!chat_home_flag || existing.chat_home)
    {
        return Ok(existing);
    }
    if chat_home_flag {
        workspace_manager.register_chat_home(workspace)
    } else {
        workspace_manager.register_local(workspace)
    }
    .map_err(anyhow::Error::new)
}

/// How a CLI command uses the workspace registry for `--workspace` (default: cwd).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorkspaceNeed {
    /// Never registers `--workspace` and runs with unscoped `base_paths`.
    None,
    /// Uses an existing registration if `--workspace` is already registered,
    /// without registering an unknown directory.
    ExistingOnly,
    /// Registers (or reuses) `--workspace` and scopes `paths` to it.
    Register,
}

fn workspace_need(command: Option<&Command>) -> WorkspaceNeed {
    match command {
        Some(Command::Tui(args)) => {
            if args.connect.is_some() {
                WorkspaceNeed::None
            } else {
                WorkspaceNeed::Register
            }
        }
        Some(Command::Run(args)) => {
            if args.attach.is_some() {
                WorkspaceNeed::None
            } else {
                WorkspaceNeed::Register
            }
        }
        Some(Command::Serve(args)) => {
            if args.stop {
                WorkspaceNeed::ExistingOnly
            } else {
                WorkspaceNeed::Register
            }
        }
        Some(Command::Remote(args)) => {
            if args.needs_workspace() {
                WorkspaceNeed::Register
            } else {
                WorkspaceNeed::None
            }
        }
        Some(
            Command::Mcp {
                command: McpCommand::Secret { .. } | McpCommand::Get { .. },
            }
            | Command::Workflow {
                command: WorkflowCommand::List | WorkflowCommand::Source { .. },
            }
            | Command::Attach(_)
            | Command::Auth { .. }
            | Command::Providers { .. }
            | Command::Provider { .. }
            | Command::Agents { .. }
            | Command::AgentManage { .. }
            | Command::Prompt { .. }
            | Command::PromptFiles { .. }
            | Command::SkillManage { .. }
            | Command::Extension(_)
            | Command::Marketplace(_)
            | Command::Capability { .. }
            | Command::Plugin { .. }
            | Command::Schedule { .. }
            | Command::Models { .. }
            | Command::Doctor
            | Command::Upgrade(_)
            | Command::Desktop
            | Command::Login(_)
            | Command::Logout
            | Command::Account(_)
            | Command::Cloud(_)
            | Command::Profile(_)
            | Command::Stats(_)
            | Command::Insights(_)
            | Command::Telemetry(_)
            | Command::Logs { .. }
            | Command::Browser(_)
            | Command::Mac(_),
        ) => WorkspaceNeed::None,
        None
        | Some(
            Command::Acp(_)
            | Command::Mcp { .. }
            | Command::Sessions {
                command: SessionCommand::Import { .. },
            }
            | Command::Workspace {
                command: WorkspaceCommand::Create { .. },
            }
            | Command::Workflow {
                command: WorkflowCommand::Run { .. },
            },
        ) => WorkspaceNeed::Register,
        Some(
            Command::Sessions { .. }
            | Command::Btw { .. }
            | Command::Workspace { .. }
            | Command::Workflow {
                command:
                    WorkflowCommand::Runs { .. }
                    | WorkflowCommand::Inspect { .. }
                    | WorkflowCommand::Cancel { .. }
                    | WorkflowCommand::Pause { .. }
                    | WorkflowCommand::Resume { .. }
                    | WorkflowCommand::Delete { .. },
            },
        ) => WorkspaceNeed::ExistingOnly,
    }
}

fn build_workflow_catalog(paths: &Paths, workspace: &Path, trust: bool) -> WorkflowCatalog {
    let plugin_roots =
        plugins::all_enabled_roots(&paths.data, paths.config_dir(), workspace, trust);
    let mut workflow_catalog =
        WorkflowCatalog::for_workspace_with_config_dir(workspace, Some(paths.config_dir()))
            .with_project_config(trust);
    for root in &plugin_roots {
        let fallback = root
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("plugin");
        workflow_catalog = workflow_catalog.with_plugin_mount(root, fallback);
    }
    workflow_catalog
}

impl Cli {
    /// The flag that lets this command's agents do more without asking:
    /// `--yolo`, `--auto`, or `--approvals` auto or yolo.
    fn raised_approvals(&self) -> Option<&'static str> {
        if self.yolo {
            return Some("--yolo");
        }
        if self.auto {
            return Some("--auto");
        }
        match self.approvals {
            Some(ApprovalsArg::Auto) => Some("--approvals auto"),
            Some(ApprovalsArg::Yolo) => Some("--approvals yolo"),
            Some(ApprovalsArg::Review) | None => None,
        }
    }

    /// How this command's chat answers approvals, from `--yolo`, `--auto`
    /// and `--approvals`.
    fn approval_launch(&self) -> haarness_tui::ApprovalLaunch {
        haarness_tui::ApprovalLaunch {
            yolo: self.yolo,
            mode: self
                .approvals
                .map(Into::into)
                .or(self.auto.then_some(haarness_protocol::ApprovalMode::Auto)),
        }
    }
}

#[derive(Subcommand)]
enum Command {
    /// Sign in to your Haarness account to use Cloud models and workspaces.
    Login(account::LoginArgs),
    /// Sign out of your Haarness account.
    Logout,
    /// Show or switch your Haarness account.
    Account(account::AccountArgs),
    /// Use Haarness Cloud services.
    Cloud(account::CloudArgs),
    /// Access this machine and selected chats through Haarness Cloud.
    Remote(remote_cloud::RemoteArgs),
    /// Open Haarness Desktop, installing it first if needed.
    ///
    /// Desktop also runs this command as its private, versioned bridge, with
    /// a request on standard input.
    Desktop,
    /// Use your own Chrome with Haarness: set up, check or remove Haarness for Chrome.
    Browser(browser::BrowserArgs),
    /// Computer use: hand agents this Mac's screen, mouse and keyboard (macOS).
    Mac(computer_cli::MacArgs),
    /// Manage trusted TypeScript/JavaScript runtime extensions.
    #[command(visible_alias = "extensions")]
    Extension(extensions::ExtensionArgs),
    /// Save, restore, and share portable configuration archives.
    Profile(profile::ProfileArgs),
    /// Cross-project token, cost, model and tool statistics from local history.
    Stats(insights::StatsArgs),
    /// Generate a private HTML report with cross-project findings.
    Insights(insights::InsightsArgs),
    /// Usage statistics shared with Haarness Cloud: status, on, off, preview, send.
    Telemetry(usage_stats::TelemetryArgs),
    /// Serve the Agent Client Protocol over stdin/stdout for editor integrations.
    Acp(AcpArgs),
    /// Run the Haarness server for this folder (--daemon in the background,
    /// --stop to end it).
    Serve(ServeArgs),
    /// Attach the terminal client to an already-running Haarness server.
    Attach(AttachArgs),
    /// Open the terminal UI (the same as running haarness with no command).
    Tui(TuiArgs),
    /// Send one prompt without the terminal UI and print the answer.
    Run(RunArgs),
    /// Store or remove provider credentials.
    Auth {
        #[command(subcommand)]
        command: AuthCommand,
    },
    /// Add and manage MCP servers.
    Mcp {
        #[command(subcommand)]
        command: McpCommand,
    },
    /// Browse, export and import this folder's chats.
    #[command(alias = "session")]
    Sessions {
        #[command(subcommand)]
        command: SessionCommand,
    },
    /// Ask a quick side question about a chat without adding it to the chat.
    Btw {
        /// Chat id.
        id: Uuid,
        /// The side question.
        question: String,
        /// Print the answer as JSON.
        #[arg(long)]
        json: bool,
    },
    /// List project folders and create, open, reset, or remove Git worktrees.
    #[command(name = "worktree", aliases = ["workspace", "workspaces", "worktrees"])]
    Workspace {
        #[command(subcommand)]
        command: WorkspaceCommand,
    },
    /// List configured/discovered providers and connection state.
    Providers {
        /// Print every provider's full details as JSON.
        #[arg(long)]
        verbose: bool,
    },
    /// Add, list, or remove custom provider definitions.
    Provider {
        #[command(subcommand)]
        command: ProviderCommand,
    },
    /// List built-in and configured agent profiles.
    Agents {
        /// Include hidden agents.
        #[arg(long)]
        all: bool,
        /// Print the agents as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Create, inspect, and remove local custom agents.
    #[command(name = "agent")]
    AgentManage {
        #[command(subcommand)]
        command: AgentManageCommand,
    },
    /// Create, inspect, and remove local slash commands.
    #[command(name = "command")]
    Prompt {
        #[command(subcommand)]
        command: CommandManageCommand,
    },
    /// List, show, customize and compare the built-in prompts that prompt files
    /// change.
    #[command(name = "prompt", visible_alias = "prompts")]
    PromptFiles {
        #[command(subcommand)]
        command: prompt_files::PromptCommand,
    },
    /// Create, inspect, and remove local Agent Skills.
    #[command(name = "skill", visible_alias = "skills")]
    SkillManage {
        #[command(subcommand)]
        command: SkillManageCommand,
    },
    /// Browse, install and manage Haarness marketplace resources.
    Marketplace(marketplace::Args),
    /// Manage runtime capability availability as JSON.
    Capability {
        /// JSON request, such as '{"action":"list"}'.
        #[arg(default_value = "{\"action\":\"list\"}")]
        request: String,
    },
    /// Manage plugins (Claude Code marketplace format).
    Plugin {
        #[command(subcommand)]
        command: PluginCommand,
    },
    /// Discover, run, and manage durable dynamic workflows.
    Workflow {
        #[command(subcommand)]
        command: WorkflowCommand,
    },
    /// Run a prompt on a timetable, such as every morning or once tomorrow.
    Schedule {
        #[command(subcommand)]
        command: ScheduleCommand,
    },
    /// List every harness-compatible model, using live provider discovery
    /// when credentials are available.
    Models {
        /// Restrict output to one provider id.
        provider: Option<String>,
        /// Include context, output, capability, and pricing metadata as JSON.
        #[arg(long)]
        verbose: bool,
    },
    /// Check the install and show where its files are.
    Doctor,
    /// Show where logs live, or tail the newest log file.
    Logs {
        /// Print the last N lines of the newest log file.
        #[arg(long)]
        tail: Option<usize>,
        #[command(subcommand)]
        action: Option<LogsCommand>,
    },
    /// Install a checksum-verified release from Haarness Cloud.
    Upgrade(upgrade::UpgradeArgs),
}

#[derive(Args)]
struct AcpArgs {
    /// Override the provider used for newly-created ACP sessions.
    #[arg(long)]
    provider: Option<String>,
    /// Override the model used for newly-created ACP sessions.
    #[arg(short = 'm', long)]
    model: Option<String>,
    /// Override the agent profile used for newly-created ACP sessions.
    #[arg(long)]
    agent: Option<String>,
}

#[derive(Args, Clone, Default)]
struct PasswordArgs {
    /// Username for password authentication (defaults to haarness).
    #[arg(long, env = "HAARNESS_SERVER_USERNAME")]
    username: Option<String>,
    /// Optional password for server authentication.
    #[arg(long, env = "HAARNESS_SERVER_PASSWORD", hide_env_values = true)]
    password: Option<String>,
}

#[derive(Args)]
#[allow(clippy::struct_excessive_bools)] // independent CLI switches validated by clap
struct ServeArgs {
    #[command(flatten)]
    authentication: PasswordArgs,
    /// Address to listen on: an IP address, or `localhost`.
    #[arg(long, default_value = "127.0.0.1", value_parser = parse_listen_host)]
    host: IpAddr,
    /// Port to listen on (default: 4096, or a free port while another
    /// program holds that one; 0 picks a free port). A port given here must
    /// be free.
    #[arg(long)]
    port: Option<u16>,
    /// Bearer token clients must send. Without one (or a password), the
    /// server answers any program on this computer, which is why it listens
    /// only on this computer unless `--anonymous` says otherwise.
    #[arg(long, env = "HAARNESS_SERVER_TOKEN", hide_env_values = true)]
    token: Option<String>,
    /// Start (or reuse) the workspace server in the background and return.
    #[arg(long, conflicts_with = "stop")]
    daemon: bool,
    /// Ask the discovered workspace server to stop gracefully.
    #[arg(long, conflicts_with = "daemon")]
    stop: bool,
    /// Internal marker used by the detached launcher.
    #[arg(long, hide = true)]
    background_child: bool,
    /// Internal: where a detached server writes why it stopped, for the
    /// launcher to quote (its own stderr goes nowhere).
    #[arg(long, hide = true, requires = "background_child")]
    start_log: Option<PathBuf>,
    /// Internal: the mark of this launch on its start-log lines.
    #[arg(long, hide = true, requires = "start_log")]
    start_id: Option<String>,
    /// Accept requests without a password or token. A network address needs
    /// this to listen without one: anyone who can reach the port can then run
    /// commands as you.
    #[arg(long)]
    anonymous: bool,
}
#[derive(Args)]
struct AttachArgs {
    #[command(flatten)]
    authentication: PasswordArgs,
    /// Base URL of the running Haarness server.
    url: String,
    /// Bearer token for the server. Defaults to HAARNESS_SERVER_TOKEN or a
    /// matching private local runtime discovery record.
    #[arg(long, env = "HAARNESS_SERVER_TOKEN", hide_env_values = true)]
    token: Option<String>,
    /// Open a copy of the selected or continued chat.
    #[arg(long)]
    fork: bool,
}
#[derive(Args)]
struct TuiArgs {
    #[command(flatten)]
    authentication: PasswordArgs,
    /// URL of a running Haarness server to use instead of this folder's own.
    #[arg(long, visible_alias = "attach", value_name = "URL")]
    connect: Option<String>,
    /// Bearer token for --connect.
    #[arg(long, env = "HAARNESS_SERVER_TOKEN", hide_env_values = true)]
    token: Option<String>,
    /// Open a copy of the selected or continued chat.
    #[arg(long)]
    fork: bool,
}
#[derive(Args)]
// These booleans are independent, user-facing Clap switches rather than an
// application state machine; combining them into an enum would remove valid
// flag combinations and make the command-line contract less explicit.
#[allow(clippy::struct_excessive_bools)]
struct RunArgs {
    #[command(flatten)]
    authentication: PasswordArgs,
    /// Prompt text; when omitted, read it from piped stdin.
    #[arg(value_name = "MESSAGE")]
    prompt: Vec<String>,
    /// Attach a local PDF, image, audio, or video file (repeatable).
    /// Exact media support depends on the selected provider and model.
    #[arg(short = 'f', long = "file", value_name = "PATH")]
    files: Vec<PathBuf>,
    /// Provider for a model id given without one.
    #[arg(long)]
    provider: Option<String>,
    /// Model as provider/model, or a model id. Without it, a new chat uses
    /// your default model (the configured one, else a connected provider's)
    /// and a continued chat keeps its own.
    #[arg(short = 'm', long)]
    model: Option<String>,
    /// Agent profile. Without it, a new chat uses your default agent and a
    /// continued chat keeps its own.
    #[arg(long)]
    agent: Option<String>,
    /// Opt this run into task-based workflow orchestration and the strongest
    /// reasoning effort supported by the selected model.
    #[arg(long)]
    ultracode: bool,
    /// Treat the positional or piped prompt as a standing objective and
    /// pursue it across turns until the goal reaches a terminal state.
    #[arg(long, conflicts_with_all = ["ultracode", "workflow"])]
    goal: bool,
    /// Reasoning/model variant for a normal turn or workflow-wide child-agent
    /// default. `--ultracode` is shorthand for the ultracode variant.
    #[arg(long, conflicts_with = "ultracode")]
    variant: Option<String>,
    /// Execute one discovered workflow directly instead of starting a model
    /// turn. The prompt becomes its `input` argument.
    #[arg(long, value_name = "NAME", conflicts_with = "ultracode")]
    workflow: Option<String>,
    /// Add a workflow argument as KEY=VALUE (repeatable). Values parse as JSON
    /// when possible and otherwise remain strings.
    #[arg(long = "workflow-arg", value_name = "KEY=VALUE", requires = "workflow")]
    workflow_args: Vec<String>,
    /// Expand and execute a discovered prompt command; positional text is
    /// passed as its arguments.
    #[arg(long, value_name = "NAME", conflicts_with_all = ["workflow", "goal", "ultracode"])]
    command: Option<String>,
    /// Title for a new chat.
    #[arg(long)]
    title: Option<String>,
    /// Output plain assistant text or newline-delimited JSON records.
    #[arg(long, value_enum, default_value_t = RunFormat::Default)]
    format: RunFormat,
    /// Wait for background subagents, workflows and shell commands launched
    /// by the model, and for what the agent says when they end. The shell
    /// commands waited for are those started in the chat once the run's turn
    /// began (with --session or --continue, others' too: give
    /// --background-timeout-ms there). Shell commands the agent starts in the
    /// background stop at execution.shell_timeout_ms; a run that stops
    /// waiting (the timeout, Ctrl-C) stops those it waited for. Without this
    /// flag, they continue on the workspace server.
    #[arg(long)]
    wait_background: bool,
    /// Maximum background wait in milliseconds; implies --wait-background.
    #[arg(long, value_name = "MS")]
    background_timeout_ms: Option<u64>,
    /// Include completed reasoning blocks in CLI output. This is the default;
    /// the flag remains accepted for script compatibility.
    #[arg(long)]
    thinking: bool,
    /// Hide completed reasoning blocks from CLI output.
    #[arg(long, conflicts_with = "thinking")]
    no_thinking: bool,
    /// Run in a copy of the selected or continued chat. Requires
    /// `--session`/`--thread` or `--continue`.
    #[arg(long)]
    fork: bool,
    /// Run the chat on an already-running Haarness server instead of the
    /// auto-discovered local workspace server.
    #[arg(long, visible_alias = "connect", value_name = "URL")]
    attach: Option<String>,
    /// Bearer token for --attach. Defaults to HAARNESS_SERVER_TOKEN or a
    /// matching private local runtime discovery record.
    #[arg(long, env = "HAARNESS_SERVER_TOKEN", hide_env_values = true)]
    token: Option<String>,
}

impl RunArgs {
    fn show_thinking(&self) -> bool {
        self.thinking || !self.no_thinking
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
enum RunFormat {
    #[default]
    Default,
    Json,
}
#[derive(Subcommand)]
enum AuthCommand {
    /// Store an API key for a provider.
    Set {
        /// Provider id, such as openai or anthropic.
        provider: String,
        /// The key. Without it, the key is read from piped stdin, or asked
        /// for at the terminal.
        #[arg(long)]
        key: Option<String>,
    },
    /// Add a provider credential (ChatGPT OAuth or an API key).
    Login {
        /// Provider id, such as openai or anthropic.
        provider: String,
        /// OpenAI supports browser and headless ChatGPT login; xAI and GitHub
        /// Copilot support browser-assisted and headless device login. Other
        /// built-in providers use API keys.
        #[arg(long, value_enum)]
        method: Option<AuthLoginMethod>,
    },
    /// Log out from a provider and remove its stored credential.
    #[command(visible_alias = "remove")]
    Logout {
        /// Provider id.
        provider: String,
    },
    /// List providers with stored credentials.
    List,
}

#[derive(Subcommand)]
enum ProviderCommand {
    /// Connect a self-hosted Haarness Router and discover its models.
    ConnectRouter {
        /// The router's URL.
        url: String,
        /// Name shown for the router (default: Haarness Router).
        #[arg(long)]
        name: Option<String>,
        /// Read an optional router access key from stdin, never process arguments.
        #[arg(long)]
        key_stdin: bool,
        /// Save the router in this project's configuration instead of the
        /// global one.
        #[arg(long, visible_alias = "local")]
        project: bool,
    },
    /// List configured and discovered providers.
    List {
        /// Print every provider's full details as JSON.
        #[arg(long)]
        verbose: bool,
    },
    /// Add or replace a custom provider definition.
    Add {
        /// Provider id: lowercase letters, digits, hyphens and underscores.
        id: String,
        /// Name shown for the provider (default: its id).
        #[arg(long)]
        name: Option<String>,
        /// API base URL: https, or http on this computer or its local
        /// network. A pasted endpoint (`…/v1/chat/completions`) is saved as
        /// its base, and the address is checked before it is saved.
        #[arg(long)]
        url: String,
        /// Native wire transport (for example azure-openai, google-vertex,
        /// github-copilot, or amazon-bedrock).
        #[arg(long, default_value = "openai-chat-completions")]
        protocol: String,
        /// Environment variable containing the provider API key.
        #[arg(long)]
        api_key_env: Option<String>,
        /// Explicit model allowlist. Repeat for multiple models.
        #[arg(long = "model")]
        models: Vec<String>,
        /// Static request header as NAME=VALUE. Use NAME=${ENV_VAR} to keep
        /// the value out of the config file.
        #[arg(long = "header", value_name = "NAME=VALUE")]
        headers: Vec<String>,
        /// Mark the endpoint usable without a stored API key.
        #[arg(long)]
        no_auth: bool,
        /// Write to this project's configuration (haarness.json) instead of
        /// the global one.
        #[arg(long, visible_alias = "local")]
        project: bool,
        /// Print the saved address and what the check found as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Remove a custom provider definition. Stored credentials are retained.
    Remove {
        /// Provider id.
        id: String,
        /// Remove it from this project's configuration instead of the global
        /// one.
        #[arg(long, visible_alias = "local")]
        project: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum AuthLoginMethod {
    Browser,
    Headless,
    Api,
}
#[derive(Subcommand)]
enum McpCommand {
    /// List configured MCP servers and whether each is connected.
    #[command(alias = "ls")]
    List,
    /// Connect one MCP server again.
    Reconnect {
        /// MCP server name.
        name: String,
    },
    /// Close one live connection without changing its configuration.
    Disconnect {
        /// MCP server name.
        name: String,
    },
    /// List the tools currently advertised by one connected MCP server.
    Tools {
        /// MCP server name.
        name: String,
    },
    /// Invoke one advertised MCP tool with a JSON object.
    Call {
        /// MCP server name.
        name: String,
        /// Tool name.
        tool: String,
        /// Tool arguments as a JSON object.
        #[arg(long, default_value = "{}")]
        arguments: String,
    },
    /// List resources advertised by one connected MCP server.
    Resources {
        /// MCP server name.
        name: String,
    },
    /// List parameterized resource templates advertised by a server.
    ResourceTemplates {
        /// MCP server name.
        name: String,
    },
    /// Read one MCP resource by URI.
    Read {
        /// MCP server name.
        name: String,
        /// Resource URI.
        uri: String,
    },
    /// List prompts advertised by one connected MCP server.
    Prompts {
        /// MCP server name.
        name: String,
    },
    /// Resolve one MCP prompt with a JSON argument object.
    Prompt {
        /// MCP server name.
        name: String,
        /// Prompt name.
        prompt: String,
        /// Prompt arguments as a JSON object.
        #[arg(long, default_value = "{}")]
        arguments: String,
    },
    /// Authorize a remote MCP server using public OAuth 2.1 + PKCE.
    Auth {
        /// MCP server name.
        name: String,
        /// Use this project's configuration instead of the global one.
        #[arg(long, visible_alias = "local")]
        project: bool,
        /// Print the sign-in link instead of opening a browser.
        #[arg(long)]
        no_browser: bool,
        /// Loopback callback port; use 0 to request an ephemeral port.
        #[arg(long, default_value_t = 19_876)]
        callback_port: u16,
    },
    /// Remove the locally stored OAuth grant for one remote MCP server.
    Logout {
        /// MCP server name.
        name: String,
        /// Use this project's configuration instead of the global one.
        #[arg(long, visible_alias = "local")]
        project: bool,
    },
    /// Show one MCP configuration. Environment and header values, and
    /// credentials in the URL or arguments, are redacted unless
    /// --show-secrets is explicitly supplied.
    Get {
        /// MCP server name.
        name: String,
        /// Use this project's configuration instead of the global one.
        #[arg(long, visible_alias = "local")]
        project: bool,
        /// Show environment and header values and URL and argument
        /// credentials instead of hiding them.
        #[arg(long)]
        show_secrets: bool,
    },
    /// Add (or overwrite) an MCP server in the global config.
    /// Stdio: --command with optional --arg (repeatable) and --env KEY=VALUE.
    /// Remote: --url with optional --header KEY=VALUE (Streamable HTTP).
    Add {
        /// MCP server name.
        name: String,
        /// Program that runs a local (stdio) server.
        #[arg(long)]
        command: Option<String>,
        /// Argument for --command (repeatable).
        #[arg(long = "arg", allow_hyphen_values = true)]
        args: Vec<String>,
        /// Environment variable for --command as KEY=VALUE (repeatable).
        #[arg(long = "env", value_name = "KEY=VALUE")]
        env: Vec<String>,
        /// URL of a remote (Streamable HTTP) server.
        #[arg(long)]
        url: Option<String>,
        /// Request header for --url as KEY=VALUE (repeatable).
        #[arg(long = "header", value_name = "KEY=VALUE")]
        headers: Vec<String>,
        /// Force generic MCP OAuth discovery for this remote server.
        #[arg(long, conflicts_with = "no_oauth")]
        oauth: bool,
        /// Disable generic OAuth auto-detection for this remote server.
        #[arg(long, conflicts_with = "oauth")]
        no_oauth: bool,
        /// Pre-registered public OAuth client id (otherwise use discovery/DCR).
        #[arg(long, requires = "url")]
        oauth_client_id: Option<String>,
        /// OAuth scope to request. Repeat for multiple scopes.
        #[arg(long = "oauth-scope", requires = "url")]
        oauth_scopes: Vec<String>,
        /// Add the entry without connecting it.
        #[arg(long)]
        disabled: bool,
        /// Write to this project's configuration (haarness.json) instead of
        /// the global one.
        #[arg(long, visible_alias = "local")]
        project: bool,
    },
    /// Enable one configured MCP server.
    Enable {
        /// MCP server name.
        name: String,
        /// Use this project's configuration instead of the global one.
        #[arg(long, visible_alias = "local")]
        project: bool,
    },
    /// Disable one configured MCP server without deleting its configuration.
    Disable {
        /// MCP server name.
        name: String,
        /// Use this project's configuration instead of the global one.
        #[arg(long, visible_alias = "local")]
        project: bool,
    },
    /// Remove an MCP server from the global (or --project) config.
    #[command(alias = "rm")]
    Remove {
        /// MCP server name.
        name: String,
        /// Use this project's configuration instead of the global one.
        #[arg(long, visible_alias = "local")]
        project: bool,
    },
    /// Keep a secret in the system's keychain (macOS Keychain, Windows
    /// Credential Manager, Linux Secret Service) for MCP settings to name as
    /// `${keychain:NAME}` in an `env` or `headers` value.
    Secret {
        #[command(subcommand)]
        command: McpSecretCommand,
    },
}

#[derive(Subcommand)]
enum McpSecretCommand {
    /// Store a secret, replacing one of that name. It is read from a hidden
    /// prompt, or from standard input when that is piped, and never shown.
    Set {
        /// Entry name: a letter or digit, then letters, digits, '.', '_' and '-'.
        name: String,
    },
    /// Remove a stored secret.
    #[command(alias = "rm")]
    Remove {
        /// Entry name.
        name: String,
    },
}

#[derive(Subcommand)]
enum AgentManageCommand {
    /// List built-in and custom agents.
    #[command(alias = "ls")]
    List {
        /// Include hidden agents.
        #[arg(long)]
        all: bool,
        /// Print the agents as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show one custom agent as JSON.
    Get {
        /// Agent name.
        name: String,
    },
    /// Create a custom agent.
    Create {
        /// Agent name.
        name: String,
        /// When to use the agent, in one line.
        #[arg(long)]
        description: String,
        /// The agent's instructions.
        #[arg(long, conflicts_with = "file")]
        prompt: Option<String>,
        /// Read the instructions from a file.
        #[arg(long, value_name = "PATH", conflicts_with = "prompt")]
        file: Option<PathBuf>,
        /// primary (choose it for a chat), subagent (delegate to it) or all.
        #[arg(long)]
        mode: Option<String>,
        /// Model as provider/model (default: the chat's).
        #[arg(long)]
        model: Option<String>,
        /// Per-agent tool ceiling, repeatable (for example: --tool bash=false).
        #[arg(long = "tool", value_name = "NAME=BOOL")]
        tools: Vec<String>,
        /// Per-agent permission rule, repeatable (for example: --permission 'edit:*=deny').
        #[arg(long = "permission", value_name = "PATTERN=allow|ask|deny")]
        permissions: Vec<String>,
        /// Save it in this project instead of for all projects.
        #[arg(long, visible_alias = "local")]
        project: bool,
        /// Replace an agent with the same name.
        #[arg(long)]
        force: bool,
    },
    /// Delete a custom agent.
    #[command(alias = "rm", alias = "delete")]
    Remove {
        /// Agent name.
        name: String,
        /// Remove it from this project instead of from all projects.
        #[arg(long, visible_alias = "local")]
        project: bool,
    },
}

#[derive(Subcommand)]
enum CommandManageCommand {
    /// List slash commands.
    #[command(alias = "ls")]
    List,
    /// Show one command as JSON.
    Get {
        /// Command name, without the slash.
        name: String,
    },
    /// Create a slash command.
    Create {
        /// Command name, without the slash.
        name: String,
        /// What the command does, in one line.
        #[arg(long, default_value = "")]
        description: String,
        /// The prompt it sends; $ARGUMENTS is replaced by what follows the
        /// command.
        #[arg(long, conflicts_with = "file")]
        template: Option<String>,
        /// Read the prompt from a file.
        #[arg(long, value_name = "PATH", conflicts_with = "template")]
        file: Option<PathBuf>,
        /// Agent that runs it.
        #[arg(long)]
        agent: Option<String>,
        /// Model as provider/model.
        #[arg(long)]
        model: Option<String>,
        /// Hint shown for its arguments, such as "[file]".
        #[arg(long)]
        argument_hint: Option<String>,
        /// Save it in this project instead of for all projects.
        #[arg(long, visible_alias = "local")]
        project: bool,
        /// Replace a command with the same name.
        #[arg(long)]
        force: bool,
    },
    /// Delete a slash command.
    #[command(alias = "rm", alias = "delete")]
    Remove {
        /// Command name, without the slash.
        name: String,
        /// Remove it from this project instead of from all projects.
        #[arg(long, visible_alias = "local")]
        project: bool,
    },
}

#[derive(Subcommand)]
enum SkillManageCommand {
    /// List Agent Skills.
    #[command(alias = "ls")]
    List,
    /// Print one skill's instructions.
    Get {
        /// Skill name.
        name: String,
    },
    /// Create an Agent Skill.
    Create {
        /// Skill name.
        name: String,
        /// When the agent should use the skill, in one line.
        #[arg(long)]
        description: String,
        /// The skill's instructions.
        #[arg(long, conflicts_with = "file")]
        instructions: Option<String>,
        /// Read the instructions from a file.
        #[arg(long, value_name = "PATH", conflicts_with = "instructions")]
        file: Option<PathBuf>,
        /// Save it in this project instead of for all projects.
        #[arg(long, visible_alias = "local")]
        project: bool,
        /// Replace a skill with the same name.
        #[arg(long)]
        force: bool,
    },
    /// Delete an Agent Skill.
    #[command(alias = "rm", alias = "delete")]
    Remove {
        /// Skill name.
        name: String,
        /// Remove it from this project instead of from all projects.
        #[arg(long, visible_alias = "local")]
        project: bool,
    },
}

#[derive(Subcommand)]
enum SessionCommand {
    /// List this folder's chats, newest first.
    #[command(alias = "ls")]
    List {
        /// Include archived chats.
        #[arg(long)]
        all: bool,
        /// Print the chats as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show one chat as JSON.
    Get {
        /// Chat id.
        id: Uuid,
        /// Include the complete transcript item stream.
        #[arg(long)]
        transcript: bool,
    },
    /// Hide a chat from lists without deleting it.
    Archive {
        /// Chat id.
        id: Uuid,
    },
    /// Show an archived chat in lists again.
    Unarchive {
        /// Chat id.
        id: Uuid,
    },
    /// Copy a chat into a new one, to continue it in another direction.
    Fork {
        /// Chat id.
        id: Uuid,
        /// Title for the copy.
        #[arg(long)]
        title: Option<String>,
        /// Fork only through this transcript sequence.
        #[arg(long)]
        at: Option<u64>,
        /// Print the new chat as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Export a chat and the chats it started as portable JSON.
    Export {
        /// Chat id.
        id: Uuid,
        /// Replace transcript content and other potentially sensitive text
        /// with stable redaction markers.
        #[arg(long)]
        sanitize: bool,
        /// Write the archive to a file instead of standard output.
        #[arg(short, long, value_name = "FILE")]
        output: Option<PathBuf>,
        /// Replace an existing output file.
        #[arg(long, requires = "output")]
        force: bool,
    },
    /// Import an exported chat, or merge it into the copy already here.
    Import {
        /// Session archive (.json) made by `sessions export`.
        #[arg(value_name = "FILE")]
        file: PathBuf,
        /// Print the complete machine-readable import result.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum WorkspaceCommand {
    /// List registered projects, their main folders, and worktrees.
    #[command(alias = "ls")]
    List {
        /// Print the folders as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Create a linked Git worktree with a unique branch.
    Create {
        /// Worktree name.
        name: String,
        /// Branch or commit to start from (default: the current one).
        #[arg(long = "from", value_name = "REF")]
        from_ref: Option<String>,
        /// Name for the new branch (default: from the worktree name).
        #[arg(long)]
        branch: Option<String>,
        /// Folder for the checkout (default: inside Haarness's data folder).
        #[arg(long)]
        path: Option<PathBuf>,
    },
    /// Open a project folder or worktree in the TUI.
    Open {
        /// Worktree name, path or id.
        reference: String,
        /// Resolve and print the path without launching a TUI.
        #[arg(long)]
        path_only: bool,
    },
    /// Move a managed worktree branch back to its recorded (or supplied) ref.
    Reset {
        /// Worktree name, path or id.
        reference: String,
        /// Required acknowledgement that commits may be discarded.
        #[arg(long)]
        confirm: bool,
        /// Also discard tracked working-tree modifications.
        #[arg(long)]
        discard_changes: bool,
        /// Also delete untracked files. Ignored files are always preserved.
        #[arg(long, requires = "discard_changes")]
        remove_untracked: bool,
        /// Branch or commit to move it to (default: the one it started
        /// from).
        #[arg(long = "to", value_name = "REF")]
        to_ref: Option<String>,
    },
    /// Remove a Haarness-managed worktree. Local workspaces are never removed.
    #[command(alias = "rm")]
    Remove {
        /// Worktree name, path or id.
        reference: String,
        /// Required acknowledgement that the checkout directory is deleted.
        #[arg(long)]
        confirm: bool,
        /// Permit removal when the worktree has local changes.
        #[arg(long)]
        discard_changes: bool,
        /// Delete the branch only when Git confirms it is merged.
        #[arg(long)]
        delete_branch: bool,
    },
}

#[derive(Subcommand)]
enum PluginCommand {
    /// Register a marketplace: a git URL, owner/repo, or local directory
    /// holding .claude-plugin/marketplace.json. A Git address may end in
    /// #<branch or tag> to follow that ref instead of the default branch.
    /// `marketplace update [name]` fetches registered Git marketplaces again
    /// and updates their installed plugins; `marketplace auto-update <name>
    /// [--off]` says whether one is fetched again in the background.
    Marketplace {
        /// Git URL or owner/repo, either with an optional #<branch or tag>, or
        /// a local folder; or `add`, `update` or `auto-update`.
        source: String,
        /// The source after `add`, or the marketplace after `update` or `auto-update`.
        compatibility_source: Option<String>,
        /// With `auto-update`: stop fetching it in the background.
        #[arg(long)]
        off: bool,
    },
    /// Install a plugin: name@marketplace, or a local plugin directory/plugin.json.
    Install {
        /// name@marketplace, or a local plugin folder or plugin.json.
        spec: String,
    },
    /// Refresh an installed marketplace plugin from its source.
    Update {
        /// Plugin name.
        name: String,
    },
    /// Installed plugins and registered marketplaces.
    List,
    /// Turn an installed plugin on.
    Enable {
        /// Plugin name.
        name: String,
    },
    /// Turn an installed plugin off without removing it.
    Disable {
        /// Plugin name.
        name: String,
    },
    /// Uninstall a plugin.
    Remove {
        /// Plugin name.
        name: String,
    },
}

#[derive(Subcommand)]
enum WorkflowCommand {
    /// List reusable project, plugin, and global workflow definitions.
    List,
    /// Print one discovered workflow's source.
    Source {
        /// Workflow name.
        name: String,
    },
    /// List recent durable runs.
    Runs {
        /// Show at most this many runs (1-500).
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// Start a named workflow. By default this waits for completion.
    Run {
        /// Workflow name, as `workflow list` shows it.
        name: String,
        /// JSON value passed to the workflow.
        #[arg(long)]
        args: Option<String>,
        /// Workflow-wide child-agent profile default.
        #[arg(long)]
        agent: Option<String>,
        /// Workflow-wide child-agent model default as provider/model.
        #[arg(long)]
        model: Option<String>,
        /// Workflow-wide child-agent reasoning/model variant default.
        #[arg(long)]
        variant: Option<String>,
        /// Return immediately after the durable run is created.
        #[arg(long)]
        detach: bool,
        /// Stop waiting after this many milliseconds; the run continues on
        /// the server.
        #[arg(long, value_name = "MS")]
        timeout_ms: Option<u64>,
        /// Print the whole run record as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show one run's status, phase and result.
    Inspect {
        /// Run id, as `workflow runs` shows it.
        run_id: Uuid,
        /// Print the whole run record as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Stop a running workflow.
    Cancel {
        /// Run id, as `workflow runs` shows it.
        run_id: Uuid,
        /// Print the whole run record as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Pause a running workflow.
    Pause {
        /// Run id, as `workflow runs` shows it.
        run_id: Uuid,
        /// Print the whole run record as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Continue a paused workflow.
    Resume {
        /// Run id, as `workflow runs` shows it.
        run_id: Uuid,
        /// Print the whole run record as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Delete a run's record.
    Delete {
        /// Run id, as `workflow runs` shows it.
        run_id: Uuid,
    },
}

#[derive(Subcommand)]
enum ScheduleCommand {
    /// List schedules.
    #[command(alias = "ls")]
    List {
        /// Print the schedules as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show one schedule as JSON.
    Get {
        /// Schedule name or id.
        reference: String,
    },
    /// Create a schedule: a prompt that runs on a timetable.
    Add(ScheduleAddArgs),
    /// Change a schedule.
    Update(ScheduleUpdateArgs),
    /// Delete a schedule and stop the system from starting it.
    #[command(alias = "rm")]
    Remove {
        /// Schedule name or id.
        reference: String,
    },
    /// Turn a schedule on.
    Enable {
        /// Schedule name or id.
        reference: String,
    },
    /// Turn a schedule off without deleting it.
    Disable {
        /// Schedule name or id.
        reference: String,
    },
    /// Run a schedule now and wait for its answer.
    Run {
        /// Schedule name or id.
        reference: String,
        /// Print the run record as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show a schedule's recent runs, newest first.
    History {
        /// Schedule name or id.
        reference: String,
        /// Show at most this many runs (1-500).
        #[arg(long, default_value_t = 20)]
        limit: usize,
        /// Print the runs as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Print where a schedule's log file is, or the folder holding every
    /// schedule's log.
    Logs {
        /// Schedule name or id.
        reference: Option<String>,
        /// Print the last N lines of the schedule's log instead of its path.
        #[arg(
            long,
            value_name = "N",
            requires = "reference",
            conflicts_with = "open"
        )]
        tail: Option<usize>,
        /// Also show the log in the file manager (Finder on macOS).
        #[arg(long)]
        open: bool,
    },
    /// Internal native-service entry point.
    #[command(hide = true)]
    Trigger {
        reference: String,
        #[arg(long)]
        source: ScheduleRunSource,
    },
}

#[derive(Args)]
struct ScheduleAddArgs {
    /// Name to run, change or remove the schedule by (default: from the prompt).
    #[arg(long)]
    name: Option<String>,
    /// What the scheduled chat is asked to do.
    #[arg(long, conflicts_with = "natural")]
    prompt: Option<String>,
    /// Timing and prompt in one phrase, such as "every day at 8am to
    /// summarize the repo", "every Monday at 9am to ...", "in 10 minutes to
    /// ..." or "on 2026-12-01 to ...".
    #[arg(long, value_name = "PHRASE", conflicts_with_all = ["every", "cron", "at"])]
    natural: Option<String>,
    /// Project folder the chat runs in (default: the current one).
    #[arg(long)]
    directory: Option<PathBuf>,
    /// Provider-qualified model, for example openai/gpt-5.6 (default: your
    /// default model).
    #[arg(long)]
    model: Option<String>,
    /// Agent profile for the chat.
    #[arg(long)]
    agent: Option<String>,
    /// Reasoning or model variant, such as high.
    #[arg(long)]
    variant: Option<String>,
    /// IANA time zone for cron times on Linux, such as Europe/Paris (default:
    /// this computer's).
    #[arg(long)]
    timezone: Option<String>,
    /// Save the schedule without turning it on.
    #[arg(long)]
    disabled: bool,
    /// Repeat at a fixed interval: 30m, 2h or 1d (at least one minute).
    #[arg(long, value_name = "INTERVAL", conflicts_with_all = ["cron", "at"])]
    every: Option<String>,
    /// Five-field cron expression in numbers (no day or month names): minute
    /// hour day month weekday, where Sunday is 0, such as "0 8 * * 1-5".
    #[arg(long, value_name = "EXPRESSION", conflicts_with_all = ["every", "at"])]
    cron: Option<String>,
    /// Run once at an RFC 3339 time, such as 2026-12-01T09:00:00+01:00.
    #[arg(long, value_name = "TIME", conflicts_with_all = ["every", "cron"])]
    at: Option<String>,
}

#[derive(Args)]
struct ScheduleUpdateArgs {
    /// Schedule name or id.
    reference: String,
    /// New name.
    #[arg(long)]
    name: Option<String>,
    /// New prompt.
    #[arg(long, conflicts_with = "natural")]
    prompt: Option<String>,
    /// New timing and prompt in one phrase, as for `schedule add --natural`.
    #[arg(long, value_name = "PHRASE", conflicts_with_all = ["every", "cron", "at"])]
    natural: Option<String>,
    /// New project folder.
    #[arg(long)]
    directory: Option<PathBuf>,
    /// New provider-qualified model, for example openai/gpt-5.6.
    #[arg(long)]
    model: Option<String>,
    /// New agent profile.
    #[arg(long)]
    agent: Option<String>,
    /// New reasoning or model variant.
    #[arg(long)]
    variant: Option<String>,
    /// New IANA time zone for cron times on Linux, such as Europe/Paris.
    #[arg(long)]
    timezone: Option<String>,
    /// Turn the schedule on.
    #[arg(long, conflicts_with = "disable")]
    enable: bool,
    /// Turn the schedule off.
    #[arg(long, conflicts_with = "enable")]
    disable: bool,
    /// Repeat at a fixed interval: 30m, 2h or 1d.
    #[arg(long, value_name = "INTERVAL", conflicts_with_all = ["cron", "at"])]
    every: Option<String>,
    /// Five-field cron expression: minute hour day month weekday.
    #[arg(long, value_name = "EXPRESSION", conflicts_with_all = ["every", "at"])]
    cron: Option<String>,
    /// Run once at an RFC 3339 time.
    #[arg(long, value_name = "TIME", conflicts_with_all = ["every", "cron"])]
    at: Option<String>,
}

#[tokio::main]
async fn main() -> Result<()> {
    // Which executable this process is, before an update can replace it.
    started_from();
    let outcome = Box::pin(cli_main()).await;
    if let Err(error) = &outcome {
        // Each refusal was already said on its own line.
        if error.downcast_ref::<RunRefused>().is_some() {
            std::process::exit(EXIT_REFUSED);
        }
        record_start_failure(&format!("{error:#}"));
    }
    outcome
}

async fn cli_main() -> Result<()> {
    quiet_closed_stdout();
    let args = std::env::args_os().collect::<Vec<_>>();
    // Chrome's bridge: stdout is its message channel, and it must not touch
    // the data folder, register a workspace or start a server.
    if browser::native_host_requested(&args) {
        return browser::native_host::main().await;
    }
    if let Some((typo, command)) = misspelled_subcommand(&args) {
        use clap::CommandFactory;
        let prompt = shorthand_words(&args).join(" ");
        Cli::command()
            .error(
                clap::error::ErrorKind::InvalidSubcommand,
                format!(
                    "unrecognized subcommand '{typo}'\n\n  tip: a similar subcommand exists: '{command}'\n  tip: to ask the model instead, run: haarness run \"{prompt}\""
                ),
            )
            .exit();
    }
    let cli = {
        use clap::FromArgMatches as _;
        let matches = cli_command().get_matches_from(normalize_natural_language_args(args));
        if chat_home_unnamed(&matches) {
            cli_command()
                .error(
                    clap::error::ErrorKind::MissingRequiredArgument,
                    "--chat-home needs the folder it makes the chat home: --workspace <folder>",
                )
                .exit();
        }
        Cli::from_arg_matches(&matches).unwrap_or_else(|error| error.exit())
    };
    if cli.update {
        if cli.command.is_some() {
            cli_command()
                .error(
                    clap::error::ErrorKind::ArgumentConflict,
                    "--update installs the newest Haarness and does nothing else; run it on its own",
                )
                .exit();
        }
        return upgrade::run(upgrade::UpgradeArgs::latest());
    }
    // Letting agents do more without asking is a person's call, never that of
    // a program that runs for an agent (a terminal a person opened in Haarness
    // is theirs). A server a launcher leaves running in the background is
    // judged by that launcher, which was judged itself.
    let for_agent = running_for_agent(cli.command.as_ref());
    if let Some(flag) = cli.raised_approvals()
        && for_agent
    {
        anyhow::bail!(approvals_refused(flag));
    }
    if let Some(Command::Serve(ServeArgs {
        start_log: Some(path),
        start_id: Some(id),
        ..
    })) = &cli.command
    {
        watch_start_failures(StartLog::new(path.clone(), id.clone()));
    }
    #[cfg(all(unix, not(target_vendor = "apple")))]
    if !matches!(cli.command, Some(Command::Doctor | Command::Logs { .. })) {
        require_system_certificates()?;
    }
    let base_paths = Paths::new(cli.data_dir.as_deref())?;
    // `--data-dir` holds the server's own files too (preview versions, saved
    // tool output, workflow leases), as HAARNESS_DATA_DIR always did.
    if base_paths.root.is_some() {
        haarness_server::use_data_folder(base_paths.data.clone());
        haarness_workflows::use_cache_folder(base_paths.cache.clone());
    } else {
        // Without `--data-dir` the server keeps its files in a folder of
        // its own, which need not be the data folder made private above.
        haarness_server::keep_data_folder_private();
    }
    // An edit of the global configuration or the system folder asks a person;
    // tell the permission engine which folders those are in this process.
    haarness_core::set_global_config_dir(base_paths.config_dir().to_path_buf());
    haarness_core::set_system_config_dir(crate::layout::system_config_dir());
    // A model-run read of where sign-ins are kept asks a person every time.
    base_paths.record_credential_stores();
    // A Haarness program that may carry someone else's request is known for a server by its runtime record.
    haarness_core::process_tree::note_server_records(&base_paths.cache);
    if let Some(problem) = haarness_protocol::system_config_dir_problem() {
        tracing::warn!("{problem}");
        // A server started in the background has only its log.
        if !matches!(cli.command, Some(Command::Serve(_))) {
            eprintln!("haarness: {problem}");
        }
    }
    // Analytics must not register workspaces, migrate databases, start daemons or load credentials.
    let background_child = is_background_child(cli.command.as_ref());
    let live_agent = for_agent && targets_live_registry(&base_paths, background_child);
    match &cli.command {
        Some(Command::Login(args)) => {
            return account::login(args, (&base_paths.data, base_paths.config_dir())).await;
        }
        Some(Command::Logout) => {
            if live_agent {
                anyhow::bail!(
                    "Only you can sign out of Haarness; this command runs for an agent. Run it yourself."
                );
            }
            return account::logout(&base_paths).await;
        }
        Some(Command::Account(args)) => {
            return account::account(args, &base_paths).await;
        }
        Some(Command::Cloud(args)) => {
            return account::cloud(args, (&base_paths.data, base_paths.config_dir())).await;
        }
        Some(Command::Profile(args)) => {
            return profile::run(&base_paths, &cli.workspace, args).await;
        }
        Some(Command::Stats(args)) => {
            return insights::stats(&base_paths.data, &cli.workspace, args);
        }
        Some(Command::Insights(args)) => {
            return insights::insights(&base_paths.data, &cli.workspace, args);
        }
        Some(Command::Telemetry(args)) => {
            return usage_stats::run(&base_paths.data, base_paths.config_dir(), args).await;
        }
        // Logs belong to the data folder, not to a project: `haarness logs`
        // run from anywhere (Desktop runs it from the home folder, the TUI
        // from wherever it started) must not register that folder.
        Some(Command::Logs { tail, action }) => {
            return match action {
                None => logs_command(&base_paths, *tail),
                Some(LogsCommand::Level {
                    level,
                    window,
                    until_stopped,
                    json,
                }) => logs::level_command(
                    &base_paths.data,
                    level.as_deref(),
                    *window,
                    *until_stopped,
                    *json,
                ),
                Some(LogsCommand::Export { output, full, json }) => {
                    logs::export_command(&base_paths.data, output.clone(), *full, *json)
                }
            };
        }
        Some(Command::Browser(args)) => {
            if live_agent && args.mutates_real_browsers() {
                anyhow::bail!(
                    "Only you can set up or remove Chrome integration for Haarness; this command runs for an agent. Run it yourself."
                );
            }
            return browser::run(
                &base_paths.data,
                &base_paths.cache,
                cli.data_dir.as_deref(),
                args,
            )
            .await;
        }
        Some(Command::Mac(args)) => {
            return computer_cli::run(&computer_use(&base_paths), args).await;
        }
        Some(Command::Remote(args)) if live_agent && args.mutates_access() => {
            anyhow::bail!(
                "Only you can turn Remote Control on or off or change remote hosts on this computer; this command runs for an agent. Run it yourself."
            );
        }
        Some(Command::Auth { command })
            if live_agent
                && matches!(
                    command,
                    AuthCommand::Set { .. }
                        | AuthCommand::Login { .. }
                        | AuthCommand::Logout { .. }
                ) =>
        {
            anyhow::bail!(
                "Only you can store or remove provider credentials; this command runs for an agent. Run it yourself."
            );
        }
        _ => {}
    }
    // Logs always land in <data>/logs (rotated daily) so problems seen in
    // the TUI can be run down afterwards; stderr is opt-in because the TUI
    // owns the terminal. `serve` streams to stderr by default.
    // `serve --stop` and the `--daemon` launcher are control commands: they
    // print their result, not the server's log. A detached server's stderr
    // goes nowhere.
    let stderr_logs = if matches!(&cli.command, Some(Command::Serve(args))
            if !args.stop && !args.daemon && !args.background_child)
    {
        // Everyone the server answers would wait on a reader that stopped.
        StderrLogs::Queued
    } else if cli.print_logs {
        StderrLogs::InPlace
    } else {
        StderrLogs::Off
    };
    // Read-only commands stay out of the log files they inspect (`logs`
    // returned above, before logging starts).
    let file_logs = !matches!(cli.command, Some(Command::Doctor));
    // Processes that live as long as a window or a server get no command span:
    // one span lasting hours is lost when the process is killed, and every
    // request would nest under it. Their traces start per request instead.
    let long_running = matches!(
        cli.command,
        None | Some(
            Command::Tui(_)
                | Command::Attach(_)
                | Command::Serve(_)
                | Command::Desktop
                | Command::Acp(_)
                | Command::Remote(_)
        )
    );
    let role = match &cli.command {
        Some(Command::Serve(_)) => otel::ProcessRole::Server,
        None | Some(Command::Tui(_) | Command::Attach(_)) => otel::ProcessRole::Tui,
        _ => otel::ProcessRole::Cli,
    };
    let command_name = cli.command.as_ref().map_or("tui", Command::name);
    if let Some(level) = &cli.log_level {
        // The workspace server this process starts logs at the same level.
        let _ = REQUESTED_LOG_LEVEL.set(level.clone());
    }
    let telemetry_guard = init_logging(
        &base_paths,
        cli.log_level.as_deref(),
        stderr_logs,
        file_logs,
        role,
        command_name,
        !long_running && io::stderr().is_terminal(),
    )?;
    let workspace = dunce::canonicalize(&cli.workspace).context("canonicalize workspace")?;
    // Before this run registers its project: one first opened now must not
    // count among those that used a key saved before (see key_addresses).
    key_addresses::note_first_run(&base_paths);
    let need = workspace_need(cli.command.as_ref());
    let workspace_manager = base_paths.workspace_manager()?;
    let (paths, chat_home) = match need {
        WorkspaceNeed::Register => {
            let current_workspace = register_workspace(
                &base_paths,
                &workspace,
                cli.chat_home,
                for_agent,
                background_child,
            )?;
            let chat_home = current_workspace.chat_home;
            // The pre-workspace database belongs to the first project, never to the
            // chat home.
            let migrate_legacy = !chat_home && workspace_manager.registered_count()? == 1;
            let paths = base_paths.scoped(&current_workspace.id, migrate_legacy)?;
            (paths, chat_home)
        }
        WorkspaceNeed::ExistingOnly => {
            let existing = workspace_manager.find_by_path(&workspace)?;
            let chat_home = cli.chat_home
                || existing.as_ref().is_some_and(|w| w.chat_home)
                || workspace_manager.is_inside_chat_home(&workspace)?;
            let paths = match existing {
                Some(existing) => base_paths.scoped(&existing.id, false)?,
                None => base_paths.clone(),
            };
            (paths, chat_home)
        }
        WorkspaceNeed::None => {
            let existing = workspace_manager.find_by_path(&workspace)?;
            let chat_home = cli.chat_home
                || existing.as_ref().is_some_and(|w| w.chat_home)
                || workspace_manager.is_inside_chat_home(&workspace)?;
            (base_paths.clone(), chat_home)
        }
    };
    // The chat home (named so once, it stays one) holds chats without a
    // project: no project's configuration applies there.
    let disable_project_config = cli.disable_project_config || chat_home;
    let project_config = !disable_project_config;
    let project_config_override = if disable_project_config {
        Some(false)
    } else {
        cli.trust_project.then_some(true)
    };
    let command_span = if long_running {
        tracing::Span::none()
    } else {
        tracing::info_span!(
            "haarness.command",
            "otel.name" = format!("haarness {command_name}"),
            "haarness.command.name" = command_name,
            "haarness.workspace.id" = paths.workspace_id.as_deref().unwrap_or(""),
        )
    };
    // Boxed: every command's future lives in this one, which is too large for the stack.
    let outcome = Box::pin(async {
        tracing::info!(
            version = env!("CARGO_PKG_VERSION"),
            // `build.rs`: `<sha>[-dirty]`, or `unknown` without this repository's git checkout.
            commit = option_env!("HAARNESS_BUILD_COMMIT").unwrap_or("unknown"),
            workspace = %workspace.display(),
            "haarness starting"
        );
        let approvals = cli.approval_launch();
        match cli.command {
        Some(Command::Remote(args)) => remote_cloud::run(&paths, &workspace, project_config, args).await,
        Some(Command::Desktop) => {
            desktop::run(
                &base_paths,
                &workspace,
                cli.chat_home,
                cli.disable_project_config,
                for_agent,
            )
            .await
        }
        Some(Command::Login(_) | Command::Logout | Command::Account(_) | Command::Cloud(_)) => unreachable!("account command handled before project setup"),
        Some(Command::Stats(_) | Command::Insights(_) | Command::Profile(_) | Command::Telemetry(_) | Command::Browser(_) | Command::Mac(_)) => unreachable!("standalone commands dispatched before runtime setup"),
        None => {
            interactive(
                &paths,
                workspace,
                project_config,
                approvals,
                cli.thread,
                cli.continue_last,
            )
            .await
        }
        Some(Command::Acp(args)) => {
            let discovery =
                ensure_workspace_server(&paths, &workspace, project_config).await?;
            // It follows the project's server when an update replaces it, or
            // starts it again when it stopped, as the TUI does.
            let client = haarness_tui::api::ApiClient::new(&discovery.url, &discovery.token)?
                .with_endpoint_resolver(runtime_endpoint_resolver(&paths, &workspace))
                .with_server_restarter(workspace_server_restarter(
                    &paths,
                    &workspace,
                    project_config,
                ));
            // `-m provider/model` names its provider, as for `haarness run`:
            // left whole, the id would go to the default provider, which can be
            // another account's.
            let (provider, model) = if args.provider.is_some() || args.model.is_some() {
                let (provider, model) = requested_run_model(
                    args.provider.as_deref(),
                    args.model.as_deref(),
                    &client.providers().await?,
                    &withheld_here(&paths, &workspace, project_config),
                )?;
                (Some(provider), Some(model))
            } else {
                (None, None)
            };
            acp::serve(acp::Config {
                client,
                workspace,
                provider,
                model,
                agent: args.agent,
                auto_approve: cli.yolo,
            })
            .await
        }
        Some(Command::Serve(args)) => {
            serve_command(&paths, workspace, project_config, cli.yolo, args).await
        }
        Some(Command::Attach(args)) => {
            attach_command(
                &paths,
                &workspace,
                args,
                approvals.mode,
                cli.thread,
                cli.continue_last,
            )
            .await
        }
        Some(Command::Tui(args)) => {
            tui_command(
                &paths,
                &workspace,
                project_config,
                approvals,
                args,
                cli.thread,
                cli.continue_last,
            )
            .await
        }
        Some(Command::Run(args)) => {
            // Boxed: the chats it reads and waits on make its future large.
            Box::pin(run_command(
                &paths,
                workspace,
                project_config,
                approvals,
                cli.thread,
                cli.continue_last,
                args,
            ))
            .await
        }
        Some(Command::Auth { command }) => {
            auth_command(&paths, &workspace, project_config, command).await
        }
        Some(Command::Mcp { command }) => {
            mcp_command(&paths, &workspace, project_config, command).await
        }
        Some(Command::Sessions { command }) => {
            session_command(&paths, &workspace, project_config, command).await
        }
        Some(Command::Btw { id, question, json }) => {
            btw_command(
                &paths,
                &workspace,
                project_config,
                ThreadId(id),
                question,
                json,
            )
            .await
        }
        Some(Command::Workspace { command }) => {
            workspace_command(
                &paths,
                paths.workspace_id.as_deref(),
                project_config,
                approvals,
                cli.thread,
                cli.continue_last,
                command,
            )
            .await
        }
        Some(Command::Providers { verbose }) => {
            providers_command(&paths, &workspace, project_config, verbose).await
        }
        Some(Command::Provider { command }) => {
            provider_command(&paths, &workspace, project_config, command).await
        }
        Some(Command::Agents { all, json }) => {
            agents_command(&paths, &workspace, project_config, all, json)
        }
        Some(Command::AgentManage { command }) => {
            agent_manage_command(&paths, &workspace, project_config, command)
        }
        Some(Command::Prompt { command }) => {
            command_manage_command(&paths, &workspace, project_config, command)
        }
        Some(Command::PromptFiles { command }) => {
            prompt_files::run(paths.config_dir(), &workspace, command)
        }
        Some(Command::SkillManage { command }) => {
            skill_manage_command(&paths, &workspace, project_config, command).await
        }
        Some(Command::Extension(args)) => extensions::run(&paths, &workspace, project_config, args).await,
        Some(Command::Marketplace(args)) => marketplace::run(&paths, &workspace, project_config, args).await,
        Some(Command::Capability { request }) => {
            let service=marketplace::service(&paths,&workspace,project_config).await?;
            let request = serde_json::from_str(&request).with_context(|| format!("The capability request must be JSON, such as '{{\"action\":\"list\"}}'; got {request}"))?;
            println!("{}",serde_json::to_string_pretty(&service.capability_request(&request).await?)?);
            Ok(())
        },
        Some(Command::Plugin { command }) => {
            plugin_command(&paths, &workspace, project_config, &command)
        }
        Some(Command::Workflow { command }) => {
            workflow_command(&paths, &workspace, project_config, cli.yolo, command).await
        }
        Some(Command::Schedule { command }) => {
            schedule_command(&paths, &workspace, project_config, project_config_override, command).await
        }
        Some(Command::Models { provider, verbose }) => {
            models_command(
                &paths,
                &workspace,
                project_config,
                provider.as_deref(),
                verbose,
            )
            .await
        }
        Some(Command::Doctor) => doctor(&paths, &workspace, project_config),
        Some(Command::Logs { .. }) => unreachable!("logs handled before project setup"),
        Some(Command::Upgrade(args)) => upgrade::run(args),
        }
    }
    .instrument(command_span))
    .await;
    // Returned from main, the error reaches only stderr, which a detached
    // server does not have and the TUI hides: the log keeps why it ended.
    if let Err(error) = &outcome
        && error.downcast_ref::<RunRefused>().is_none()
    {
        tracing::error!(
            command = command_name,
            error = %haarness_core::redact::log_text(&format!("{error:#}"), 2_000),
            "command failed"
        );
    }
    // A sign-in renewal its server already answered must be saved, or the
    // next one sends a spent token and the sign-in ends.
    haarness_account::renewals::settle(Duration::from_secs(5)).await;
    drop(telemetry_guard);
    outcome
}

#[derive(Subcommand)]
enum LogsCommand {
    /// Show the log level, raise it for every Haarness process on this
    /// machine for a while, or stop a raised level.
    Level {
        /// trace, debug, info, warn or error; or stop.
        level: Option<String>,
        /// How long the level lasts, like 30m or 2h (default 30m, at most 4h).
        #[arg(long = "for", value_parser = logs::parse_duration, conflicts_with = "until_stopped")]
        window: Option<Duration>,
        /// Keep the level until `haarness logs level stop`, across restarts.
        #[arg(long)]
        until_stopped: bool,
        /// Print the level in force afterwards as JSON, for Desktop and the TUI.
        #[arg(long)]
        json: bool,
    },
    /// Pack the log files into a zip with known secret shapes removed.
    Export {
        /// Where to write the zip (default: haarness-logs-<time>.zip here).
        #[arg(long, short)]
        output: Option<PathBuf>,
        /// Pack the files as they are, removing nothing.
        #[arg(long)]
        full: bool,
        /// Print what was written as JSON, for Desktop and the TUI.
        #[arg(long)]
        json: bool,
    },
}

impl Command {
    const fn name(&self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::Browser(_) => "browser",
            Self::Mac(_) => "mac",
            Self::Login(_) => "login",
            Self::Logout => "logout",
            Self::Account(_) => "account",
            Self::Cloud(_) => "cloud",
            Self::Remote(_) => "remote",
            Self::Profile(_) => "profile",
            Self::Extension(_) => "extension",
            Self::Stats(_) => "stats",
            Self::Insights(_) => "insights",
            Self::Telemetry(_) => "telemetry",
            Self::Acp(_) => "acp",
            Self::Serve(_) => "serve",
            Self::Attach(_) => "attach",
            Self::Tui(_) => "tui",
            Self::Run(_) => "run",
            Self::Auth { .. } => "auth",
            Self::Mcp { .. } => "mcp",
            Self::Sessions { .. } => "sessions",
            Self::Btw { .. } => "btw",
            Self::Workspace { .. } => "workspace",
            Self::Providers { .. } => "providers",
            Self::Provider { .. } => "provider",
            Self::Agents { .. } => "agents",
            Self::AgentManage { .. } => "agent",
            Self::Prompt { .. } => "command",
            Self::PromptFiles { .. } => "prompt",
            Self::SkillManage { .. } => "skill",
            Self::Marketplace(..) => "marketplace",
            Self::Capability { .. } => "capability",
            Self::Plugin { .. } => "plugin",
            Self::Workflow { .. } => "workflow",
            Self::Schedule { .. } => "schedule",
            Self::Models { .. } => "models",
            Self::Doctor => "doctor",
            Self::Logs { .. } => "logs",
            Self::Upgrade(_) => "upgrade",
        }
    }
}

fn normalize_natural_language_args(args: impl IntoIterator<Item = OsString>) -> Vec<OsString> {
    let mut args = args.into_iter().collect::<Vec<_>>();
    let Some(first) = args.get(1).and_then(|value| value.to_str()) else {
        return args;
    };
    if first.starts_with('-')
        || is_cli_subcommand(first)
        || pathlike_cli_argument(first)
        || Path::new(first).exists()
    {
        return args;
    }
    let option_index = args
        .iter()
        .enumerate()
        .skip(1)
        .find_map(|(index, value)| {
            let value = value.to_string_lossy();
            (value == "--" || value.starts_with('-')).then_some(index)
        })
        .unwrap_or(args.len());
    if option_index == 1 {
        return args;
    }
    args.insert(1, OsString::from("run"));
    args
}

/// `haarness sessions list | head` closes stdout before the list ends. End
/// quietly then, as other command-line tools do, rather than with the panic
/// `println!` raises on a broken pipe.
///
/// Any other panic is also written to the log (once logging is set up) with
/// where it happened: tokio catches a panic in a spawned task and only the
/// default hook prints it, to stderr, which a background server sends
/// nowhere.
fn quiet_closed_stdout() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let message = info
            .payload()
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| info.payload().downcast_ref::<&str>().copied())
            .unwrap_or_default();
        if message.starts_with("failed printing to stdout") && message.contains("Broken pipe") {
            std::process::exit(0);
        }
        let location = info.location().map(ToString::to_string);
        tracing::error!(
            location = location.as_deref(),
            thread = std::thread::current().name(),
            "panic: {}",
            message.chars().take(500).collect::<String>()
        );
        // A server's stderr log goes through its queue, which the line above
        // reached, as the log file did. The message itself (with its
        // backtrace note) follows once the queue is read; while a reader that
        // stopped leaves it waiting, writing past it would hold the panicking
        // thread, and the log line has to do.
        if !logs::STDERR_QUEUED.load(std::sync::atomic::Ordering::Relaxed)
            || logs::stderr_drained(Duration::from_millis(100))
        {
            default_hook(info);
        }
    }));
}

/// The terminal UI draws on stdout and reads keys from stdin. Without a
/// terminal on both it would print escape codes and fail with "Device not
/// configured".
fn require_terminal() -> Result<()> {
    if io::stdin().is_terminal() && io::stdout().is_terminal() {
        return Ok(());
    }
    anyhow::bail!(
        "The terminal UI needs an interactive terminal. For scripts, use `haarness run \"…\"`; it reads piped text too, as in `git diff | haarness run \"Review this\"`."
    )
}

/// The leading words of a command line, before any option.
fn shorthand_words(args: &[OsString]) -> Vec<&str> {
    args.iter()
        .skip(1)
        .map_while(|value| value.to_str())
        .take_while(|value| !value.starts_with('-'))
        .collect()
}

/// A first word that misspells a command (`doctr`, `sesions list`), and the
/// command it most likely means. The `haarness "prompt"` shorthand would
/// otherwise send the typo to the model. Only a lone word, or one followed
/// by that command's own subcommand, counts: a sentence stays a prompt.
fn misspelled_subcommand(args: &[OsString]) -> Option<(String, String)> {
    use clap::CommandFactory;
    let words = shorthand_words(args);
    let typo = *words.first()?;
    if typo.len() < 3
        || !typo.chars().all(|c| c.is_ascii_lowercase() || c == '-')
        || is_cli_subcommand(typo)
        || Path::new(typo).exists()
    {
        return None;
    }
    let cli = Cli::command();
    let (command, _) = cli
        .get_subcommands()
        .flat_map(|command| {
            std::iter::once(command.get_name())
                .chain(command.get_all_aliases())
                .map(move |name| (command, name))
        })
        .filter_map(|(command, name)| {
            let distance = strsim::osa_distance(typo, name);
            // One slip in a short name, two in a long one.
            (distance <= if name.len() >= 7 { 2 } else { 1 }).then_some((command, distance))
        })
        .min_by_key(|(_, distance)| *distance)?;
    let names = |command: &clap::Command, word: &str| {
        command.get_name() == word || command.get_all_aliases().any(|alias| alias == word)
    };
    let fits = words.get(1).is_none_or(|next| {
        command
            .get_subcommands()
            .any(|subcommand| names(subcommand, next))
    });
    fits.then(|| (typo.to_owned(), command.get_name().to_owned()))
}

/// `--chat-home` without `--workspace`: whatever folder a command happens to
/// run in must not become the chat home, so it is named.
fn chat_home_unnamed(matches: &clap::ArgMatches) -> bool {
    matches.get_flag("chat_home")
        && matches.value_source("workspace") != Some(clap::parser::ValueSource::CommandLine)
}

/// Where a global option means something: only in these commands, or in
/// every command but these.
enum GlobalScope {
    Only(&'static [&'static str]),
    Except(&'static [&'static str]),
}

/// Global options and the commands they apply to. Elsewhere they are still
/// accepted, so scripts that pass them everywhere keep working, but a
/// command's help lists only what it uses: `serve --help` offers no chat to
/// continue.
const GLOBAL_SCOPES: &[(&str, GlobalScope)] = &[
    (
        "thread",
        GlobalScope::Only(&["tui", "run", "attach", "worktree"]),
    ),
    (
        "continue_last",
        GlobalScope::Only(&["tui", "run", "attach", "worktree"]),
    ),
    (
        "auto",
        GlobalScope::Only(&["tui", "run", "attach", "worktree"]),
    ),
    (
        "approvals",
        GlobalScope::Only(&["tui", "run", "attach", "worktree"]),
    ),
    (
        "yolo",
        GlobalScope::Only(&[
            "acp", "serve", "tui", "run", "mcp", "sessions", "btw", "worktree", "workflow",
            "schedule",
        ]),
    ),
    (
        "workspace",
        GlobalScope::Except(&[
            "login",
            "logout",
            "account",
            "cloud",
            "telemetry",
            "upgrade",
            "doctor",
            "logs",
            "browser",
        ]),
    ),
    (
        "chat_home",
        GlobalScope::Except(&[
            "login",
            "logout",
            "account",
            "cloud",
            "telemetry",
            "upgrade",
            "doctor",
            "logs",
            "profile",
            "stats",
            "insights",
            "browser",
        ]),
    ),
    (
        "disable_project_config",
        GlobalScope::Except(&[
            "login",
            "logout",
            "account",
            "cloud",
            "telemetry",
            "upgrade",
            "doctor",
            "logs",
            "profile",
            "stats",
            "insights",
            "browser",
        ]),
    ),
    ("log_level", GlobalScope::Except(STANDALONE_AND_REPORTS)),
    ("print_logs", GlobalScope::Except(STANDALONE_AND_REPORTS)),
];

/// Commands that return before logging starts.
const STANDALONE_AND_REPORTS: &[&str] = &[
    "login",
    "logout",
    "account",
    "cloud",
    "telemetry",
    "profile",
    "stats",
    "insights",
    "browser",
];

/// The parser, with each command's help limited to the global options it
/// uses (see `GLOBAL_SCOPES`).
fn cli_command() -> clap::Command {
    use clap::CommandFactory;
    fn hide(command: &mut clap::Command, ignored: &[&str]) {
        *command = std::mem::take(command).mut_args(|argument| {
            if argument.is_global_set() && ignored.contains(&argument.get_id().as_str()) {
                argument.hide(true)
            } else {
                argument
            }
        });
        for subcommand in command.get_subcommands_mut() {
            hide(subcommand, ignored);
        }
    }
    let mut command = Cli::command();
    // Build first: that copies global options into every subcommand.
    command.build();
    for subcommand in command.get_subcommands_mut() {
        let name = subcommand.get_name().to_owned();
        let ignored: Vec<&str> = GLOBAL_SCOPES
            .iter()
            .filter(|(_, scope)| match scope {
                GlobalScope::Only(commands) => !commands.contains(&name.as_str()),
                GlobalScope::Except(commands) => commands.contains(&name.as_str()),
            })
            .map(|(id, _)| *id)
            .collect();
        hide(subcommand, &ignored);
    }
    command
}

/// Whether `name` is a subcommand or alias the parser accepts. Read from
/// the clap definition rather than a hand-kept list, which fell behind when
/// `remote`, `extension`, `marketplace` and `capability` were added and
/// turned `haarness remote enable` into a one-shot prompt.
fn is_cli_subcommand(name: &str) -> bool {
    use clap::CommandFactory;
    name == "help"
        || Cli::command().get_subcommands().any(|command| {
            command.get_name() == name || command.get_all_aliases().any(|alias| alias == name)
        })
}

fn pathlike_cli_argument(value: &str) -> bool {
    value == "."
        || value == ".."
        || value.starts_with("./")
        || value.starts_with("../")
        || value.starts_with(".\\")
        || value.starts_with("..\\")
        || value.starts_with("~/")
        || value.starts_with("~\\")
        || value.starts_with('/')
        || value.starts_with('\\')
        || value.contains('/')
        || value.contains('\\')
        || value
            .as_bytes()
            .get(1)
            .is_some_and(|character| *character == b':')
}

async fn models_command(
    paths: &Paths,
    workspace: &Path,
    trust: bool,
    provider_filter: Option<&str>,
    verbose: bool,
) -> Result<()> {
    let config = load_config(paths, workspace, trust)?;
    let (auth, fence) = key_addresses::current_or_none(paths, workspace, &config);
    let credentials = resolved_credentials(&auth);
    let (instances, disabled) = provider_instances(&config, &credentials, &fence);
    let providers = NativeProviderRegistry::discover_with_providers_and_store(
        instances,
        &disabled,
        Arc::new(CredentialStore::new(paths.auth.clone())),
        &fence.providers(),
    )
    .await;
    let listed = providers.list();
    // `haarness models together` lists Together AI (`togetherai`).
    let filter = provider_filter.map(|filter| {
        haarness_providers::listed_provider_id(
            haarness_protocol::provider_storage_id(filter.trim()),
            |id| listed.iter().any(|provider| provider.id == id),
        )
    });
    let mut found_provider = provider_filter.is_none();
    for provider in listed
        .iter()
        .filter(|provider| filter.is_none_or(|filter| provider.id == filter))
    {
        found_provider = true;
        for model in &provider.models {
            println!(
                "{}/{}",
                haarness_protocol::provider_display_id(&provider.id),
                model.id
            );
            if verbose {
                println!("{}", serde_json::to_string_pretty(model)?);
            }
        }
    }
    if !found_provider {
        anyhow::bail!(
            "provider not found: {}",
            provider_filter.unwrap_or_default()
        );
    }
    Ok(())
}

async fn providers_command(
    paths: &Paths,
    workspace: &Path,
    trust: bool,
    verbose: bool,
) -> Result<()> {
    let config = load_config(paths, workspace, trust)?;
    let (auth, fence) = key_addresses::current_or_none(paths, workspace, &config);
    let credentials = resolved_credentials(&auth);
    let (instances, disabled) = provider_instances(&config, &credentials, &fence);
    let providers = NativeProviderRegistry::discover_with_providers_and_store(
        instances,
        &disabled,
        Arc::new(CredentialStore::new(paths.auth.clone())),
        &fence.providers(),
    )
    .await;
    for provider in providers.list() {
        if verbose {
            println!("{}", serde_json::to_string_pretty(&provider)?);
        } else {
            println!(
                "{}\t{}\t{}\t{}",
                provider.id,
                provider.name,
                plural(provider.models.len(), "model", "models"),
                if provider.authenticated {
                    "connected"
                } else {
                    "not authenticated"
                }
            );
        }
    }
    Ok(())
}

async fn provider_command(
    paths: &Paths,
    workspace: &Path,
    trust: bool,
    command: ProviderCommand,
) -> Result<()> {
    match command {
        ProviderCommand::ConnectRouter {
            url,
            name,
            key_stdin,
            project,
        } => {
            let mut key = String::new();
            if key_stdin {
                std::io::stdin().read_line(&mut key)?;
            }
            let result = router_connection::connect(
                paths,
                workspace,
                trust,
                &router_connection::ConnectRequest {
                    url,
                    name: name.unwrap_or_default(),
                    key: key.trim().into(),
                    project,
                },
            )
            .await?;
            match result {
                router_connection::ConnectResult::NeedsKey => anyhow::bail!(
                    "This router requires an access key. Supply it through --key-stdin."
                ),
                router_connection::ConnectResult::Connected { id, models: 0, .. } => {
                    println!("Connected {id} · no models yet");
                    println!("{}", router_connection::NO_MODELS_YET);
                }
                router_connection::ConnectResult::Connected { id, models, .. } => {
                    println!(
                        "Connected {id} · {} available",
                        plural(models, "model", "models")
                    );
                }
            }
            Ok(())
        }
        ProviderCommand::List { verbose } => {
            providers_command(paths, workspace, trust, verbose).await
        }
        ProviderCommand::Add {
            id,
            name,
            url,
            protocol,
            api_key_env,
            models,
            headers,
            no_auth,
            project,
            json,
        } => {
            validate_custom_provider_id(&id)?;
            let wire = haarness_providers::CompatibleProtocol::parse(&protocol)
                .map_err(anyhow::Error::msg)?;
            let url = provider_url_with_scheme(&url).map_err(anyhow::Error::msg)?;
            let headers = parse_mcp_key_values(&headers, "header")?;
            // Validate names, values, and environment references before the
            // config write. Secret values are never included in errors.
            let resolved = provider_headers(&headers).map_err(anyhow::Error::msg)?;
            if models.iter().any(|model| model.trim().is_empty()) {
                anyhow::bail!("provider model ids must be non-empty");
            }
            let name = name.unwrap_or_else(|| id.clone());
            // Ask the address for its models before saving: what can't work
            // is said now, not on the first chat.
            let key = api_key_env
                .as_deref()
                .and_then(|variable| std::env::var(variable).ok());
            let checked = haarness_providers::endpoint::check(
                &name,
                wire,
                &url,
                key.as_deref(),
                &resolved,
                &models,
            )
            .await;
            let section = ProviderSection {
                protocol,
                name: Some(name),
                base_url: Some(checked.base_url),
                api_key_env,
                headers,
                models,
                requires_auth: !no_auth,
                ..ProviderSection::default()
            };
            let target = provider_config_target(paths, workspace, project);
            let scope = jsonconfig::SaveScope::of(project, workspace);
            write_provider_entry(&target, &scope, &id, Some(&section))?;
            if json {
                println!(
                    "{}",
                    serde_json::json!({
                        "id": id,
                        "path": target,
                        "baseUrl": section.base_url,
                        "models": checked.models,
                        "notes": checked.notes,
                    })
                );
                return Ok(());
            }
            println!("Added custom provider '{id}' to {}.", target.display());
            for note in &checked.notes {
                println!("{note}");
            }
            if section.requires_auth && section.api_key_env.is_none() && section.headers.is_empty()
            {
                println!("Connect it with `haarness auth set {id}` before use.");
            }
            if project && !trust {
                println!("Note: project configuration is turned off for this invocation.");
            }
            reload_notice(paths);
            Ok(())
        }
        ProviderCommand::Remove { id, project } => {
            validate_provider_id(&id)?;
            let target = provider_config_target(paths, workspace, project);
            let scope = jsonconfig::SaveScope::of(project, workspace);
            write_provider_entry(&target, &scope, &id, None)?;
            println!("Removed custom provider '{id}' from {}.", target.display());
            println!(
                "Stored credentials were retained; use `haarness auth logout {id}` to remove them."
            );
            reload_notice(paths);
            Ok(())
        }
    }
}

fn validate_provider_id(id: &str) -> Result<()> {
    if id.is_empty()
        || !id.chars().all(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || matches!(character, '-' | '_')
        })
    {
        anyhow::bail!(
            "provider id must contain only lowercase ASCII letters, digits, hyphens, or underscores"
        );
    }
    Ok(())
}

/// A new custom provider's id: a built-in id would quietly replace that
/// provider and send its stored credentials to the new endpoint.
fn validate_custom_provider_id(id: &str) -> Result<()> {
    validate_provider_id(id)?;
    if haarness_providers::builtin_provider(id) {
        anyhow::bail!(
            "{id} is a built-in provider. Give your endpoint its own ID, for example {id}-proxy"
        );
    }
    Ok(())
}

#[cfg(test)]
fn valid_provider_url(value: &str) -> bool {
    provider_url_problem(value).is_none()
}

/// What keeps `value` from being a custom provider's address, in words that
/// say what to change; `None` for an address Haarness can use. Cleartext
/// `http://` is for this computer and the local network (a runtime on
/// another computer at home, a server on the office network or a Tailscale
/// address), where the key does not cross the internet unencrypted.
fn provider_url_problem(value: &str) -> Option<String> {
    let example = "Enter the provider's address starting with https://, for example https://api.example.com/v1.";
    let Ok(url) = reqwest::Url::parse(value) else {
        return Some(example.into());
    };
    if !url.username().is_empty() || url.password().is_some() {
        return Some(
            "Leave the user name and password out of the address, and give the key as the provider's API key."
                .into(),
        );
    }
    let Some(host) = url.host() else {
        return Some(example.into());
    };
    match url.scheme() {
        "https" => None,
        "http" if local_network_host(&host) => None,
        "http" => Some(format!(
            "Use https:// for {host}: an http:// address on the internet would send the API key unencrypted. http:// works for this computer and your local network."
        )),
        _ => Some(example.into()),
    }
}

/// Whether `host` is this computer or on its local network: a loopback,
/// private, link-local or shared (Tailscale) address, or a name that only a
/// local network resolves.
fn local_network_host(host: &url::Host<&str>) -> bool {
    match host {
        url::Host::Ipv4(ip) => {
            let [a, b, ..] = ip.octets();
            ip.is_loopback()
                || ip.is_private()
                || ip.is_link_local()
                || (a == 100 && (64..128).contains(&b))
        }
        url::Host::Ipv6(ip) => {
            let first = ip.segments()[0];
            ip.is_loopback() || (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
        }
        url::Host::Domain(name) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            !name.contains('.')
                || [
                    ".localhost",
                    ".local",
                    ".lan",
                    ".home.arpa",
                    ".internal",
                    ".ts.net",
                ]
                .iter()
                .any(|suffix| name.ends_with(suffix))
        }
    }
}

/// A custom provider's address as it is saved: trimmed, with `https://` (or
/// `http://` for this computer and the local network) when it names no
/// scheme, and without the endpoint path people paste with it.
fn normalized_provider_url(
    protocol: haarness_providers::CompatibleProtocol,
    value: &str,
) -> std::result::Result<String, String> {
    Ok(haarness_providers::endpoint::normalized_base_url(
        protocol,
        &provider_url_with_scheme(value)?,
    ))
}

/// `value` trimmed, with the scheme it means when it names none, if it is
/// an address a custom provider can use.
fn provider_url_with_scheme(value: &str) -> std::result::Result<String, String> {
    let value = value.trim();
    let value = if value.contains("://") {
        value.to_owned()
    } else {
        let local = reqwest::Url::parse(&format!("http://{value}"))
            .ok()
            .is_some_and(|url| url.host().is_some_and(|host| local_network_host(&host)));
        format!("{}://{value}", if local { "http" } else { "https" })
    };
    match provider_url_problem(&value) {
        Some(problem) => Err(problem),
        None => Ok(value),
    }
}

fn agents_command(
    paths: &Paths,
    workspace: &Path,
    trust: bool,
    include_hidden: bool,
    json_output: bool,
) -> Result<()> {
    let config_dir = paths
        .config
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let home = haarness_protocol::home_dir();
    let plugin_roots =
        plugins::all_enabled_roots(&paths.data, paths.config_dir(), workspace, trust);
    let layers = jsonconfig::load_layers(
        &config_dir,
        home.as_deref(),
        workspace,
        trust,
        &plugin_roots,
    );
    let mut profiles = haarness_core::builtin_profiles();
    for agent in layers.agents {
        if let Some(profile) = profiles.iter_mut().find(|profile| profile.id == agent.id) {
            profile.description = agent.description;
            if agent.mode.is_some() {
                profile.mode = agent.mode;
            }
            profile.model = agent.model;
        } else {
            profiles.push(haarness_protocol::AgentProfile {
                id: agent.id.clone(),
                name: agent.id,
                description: agent.description,
                hidden: agent.hidden,
                max_subagents: 4,
                mode: Some(agent.mode.unwrap_or_else(|| "all".into())),
                model: agent.model,
            });
        }
    }
    let config = load_config(paths, workspace, trust)?;
    let execution: haarness_core::ExecutionSettings =
        serde_json::from_value(serde_json::to_value(&config.execution)?)?;
    execution.validate()?;
    for profile in &mut profiles {
        profile.max_subagents = if execution.subagent_depth == 0 || profile.max_subagents == 0 {
            0
        } else {
            u8::try_from(execution.subagent_concurrency).unwrap_or(u8::MAX)
        };
    }
    profiles.retain(|profile| include_hidden || !profile.hidden);
    if json_output {
        println!("{}", serde_json::to_string_pretty(&profiles)?);
        return Ok(());
    }
    for profile in profiles {
        let mut details = Vec::new();
        if let Some(mode) = profile.mode {
            details.push(format!("mode={mode}"));
        }
        if let Some(model) = profile.model {
            details.push(format!("model={model}"));
        }
        let suffix = if details.is_empty() {
            String::new()
        } else {
            format!("\t{}", details.join(" "))
        };
        println!("{}\t{}{}", profile.id, profile.description, suffix);
    }
    Ok(())
}

fn asset_layers(paths: &Paths, workspace: &Path, trust: bool) -> jsonconfig::JsonLayers {
    let config = paths
        .config
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let home = haarness_protocol::home_dir();
    let plugins = plugins::all_enabled_roots(&paths.data, paths.config_dir(), workspace, trust);
    jsonconfig::load_layers(&config, home.as_deref(), workspace, trust, &plugins)
}

fn agent_manage_command(
    paths: &Paths,
    workspace: &Path,
    trust: bool,
    command: AgentManageCommand,
) -> Result<()> {
    match &command {
        AgentManageCommand::List { .. } => {}
        AgentManageCommand::Get { name }
        | AgentManageCommand::Create { name, .. }
        | AgentManageCommand::Remove { name, .. } => management::ensure_user_agent(name)?,
    }
    match command {
        AgentManageCommand::List { all, json } => {
            agents_command(paths, workspace, trust, all, json)
        }
        AgentManageCommand::Get { name } => {
            let agent = asset_layers(paths, workspace, trust)
                .agents
                .into_iter()
                .find(|agent| agent.id == name)
                .with_context(|| format!("no custom agent named '{name}'"))?;
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "name": agent.id,
                    "description": agent.description,
                    "mode": agent.mode,
                    "model": agent.model,
                    "tools": agent.tools,
                    "permissions": agent.permissions,
                    "prompt": agent.prompt,
                }))?
            );
            Ok(())
        }
        AgentManageCommand::Create {
            name,
            description,
            prompt,
            file,
            mode,
            model,
            tools,
            permissions,
            project,
            force,
        } => {
            validate_asset_name(&name, "agent")?;
            if let Some(mode) = mode.as_deref()
                && !matches!(mode, "primary" | "subagent" | "all")
            {
                anyhow::bail!("agent mode must be primary, subagent, or all");
            }
            if let Some(model) = model.as_deref() {
                validate_qualified_model(model, "agent")?;
            }
            let tools = parse_agent_tools(&tools)?;
            let permissions = parse_agent_permissions(&permissions)?;
            let tools_json = if tools.is_empty() {
                None
            } else {
                Some(serde_json::to_string(&tools)?)
            };
            let permissions_json = if permissions.is_empty() {
                None
            } else {
                Some(serde_json::to_string(&permissions)?)
            };
            let body = asset_body(prompt, file, "agent prompt", "--prompt")?;
            let target = managed_asset_path(paths, workspace, project, "agents", &name, "md")?;
            let mut metadata = vec![
                ("name", Some(name.as_str())),
                ("description", Some(description.as_str())),
                ("mode", mode.as_deref()),
                ("model", model.as_deref()),
                ("tools", tools_json.as_deref()),
                ("permissions", permissions_json.as_deref()),
            ];
            write_markdown_asset(&target, &mut metadata, &body, force)?;
            println!("Created agent '{name}' at {}.", target.display());
            reload_notice(paths);
            Ok(())
        }
        AgentManageCommand::Remove { name, project } => {
            let target = managed_asset_path(paths, workspace, project, "agents", &name, "md")?;
            remove_managed_asset(&target, false, &format!("custom agent named '{name}'"))?;
            println!("Removed agent '{name}' from {}.", target.display());
            reload_notice(paths);
            Ok(())
        }
    }
}

fn command_manage_command(
    paths: &Paths,
    workspace: &Path,
    trust: bool,
    command: CommandManageCommand,
) -> Result<()> {
    match command {
        CommandManageCommand::List => {
            let commands = asset_layers(paths, workspace, trust).commands;
            if commands.is_empty() {
                println!("No commands. Create one with `haarness command create <name>`.");
            }
            for command in commands {
                println!("{}\t{}", command.name, command.description);
            }
            Ok(())
        }
        CommandManageCommand::Get { name } => {
            let command = asset_layers(paths, workspace, trust)
                .commands
                .into_iter()
                .find(|command| command.name.eq_ignore_ascii_case(&name))
                .with_context(|| format!("no command named '{name}'"))?;
            println!("{}", serde_json::to_string_pretty(&command)?);
            Ok(())
        }
        CommandManageCommand::Create {
            name,
            description,
            template,
            file,
            agent,
            model,
            argument_hint,
            project,
            force,
        } => {
            validate_asset_name(&name, "command")?;
            if let Some(model) = model.as_deref() {
                validate_qualified_model(model, "command")?;
            }
            let body = asset_body(template, file, "command template", "--template")?;
            let target = managed_asset_path(paths, workspace, project, "commands", &name, "md")?;
            let mut metadata = vec![
                ("description", Some(description.as_str())),
                ("agent", agent.as_deref()),
                ("model", model.as_deref()),
                ("argument-hint", argument_hint.as_deref()),
            ];
            write_markdown_asset(&target, &mut metadata, &body, force)?;
            println!("Created command '/{name}' at {}.", target.display());
            reload_notice(paths);
            Ok(())
        }
        CommandManageCommand::Remove { name, project } => {
            let target = managed_asset_path(paths, workspace, project, "commands", &name, "md")?;
            remove_managed_asset(&target, false, &format!("custom command named '{name}'"))?;
            println!("Removed command '/{name}' from {}.", target.display());
            reload_notice(paths);
            Ok(())
        }
    }
}

async fn skill_manage_command(
    paths: &Paths,
    workspace: &Path,
    trust: bool,
    command: SkillManageCommand,
) -> Result<()> {
    let file_config = load_config(paths, workspace, trust)?;
    let registry =
        FilesystemSkillRegistry::new_scoped(skill_roots(paths, workspace, trust, &file_config));
    match command {
        SkillManageCommand::List => {
            let skills = registry.discover().await?;
            if skills.is_empty() {
                println!("No skills. Create one with `haarness skill create <name>`.");
            }
            for skill in skills {
                println!("{}\t{}\t{}", skill.name, skill.description, skill.path);
            }
            Ok(())
        }
        SkillManageCommand::Get { name } => {
            println!("{}", registry.load(&name).await?);
            Ok(())
        }
        SkillManageCommand::Create {
            name,
            description,
            instructions,
            file,
            project,
            force,
        } => {
            validate_asset_name(&name, "skill")?;
            let body = asset_body(instructions, file, "skill instructions", "--instructions")?;
            let root = if project {
                workspace.join(".haarness/skills")
            } else {
                paths.skills.clone()
            };
            let directory = managed_name_path(&root, &name)?;
            let target = directory.join("SKILL.md");
            let mut metadata = vec![
                ("name", Some(name.as_str())),
                ("description", Some(description.as_str())),
            ];
            write_markdown_asset(&target, &mut metadata, &body, force)?;
            println!("Created skill '{name}' at {}.", target.display());
            reload_notice(paths);
            Ok(())
        }
        SkillManageCommand::Remove { name, project } => {
            let root = if project {
                workspace.join(".haarness/skills")
            } else {
                paths.skills.clone()
            };
            let target = managed_name_path(&root, &name)?;
            remove_managed_asset(&target, true, &format!("custom skill named '{name}'"))?;
            println!("Removed skill '{name}' from {}.", target.display());
            reload_notice(paths);
            Ok(())
        }
    }
}

/// Ordered skill roots: the system folder's, plugins, Agent Skills homes, Claude Code roots when
/// `compatibility.claude_code.skills` opts in, native global/project roots,
/// then `skills.paths` folders and cached `skills.urls` indexes. Later roots
/// win on name collisions.
fn skill_roots(
    paths: &Paths,
    workspace: &Path,
    trust: bool,
    file_config: &FileConfig,
) -> Vec<(PathBuf, bool, Option<PathBuf>)> {
    let config = paths
        .config
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let home = haarness_protocol::home_dir();
    let plugins = plugins::all_enabled_roots(&paths.data, paths.config_dir(), workspace, trust);
    // The system folder's skills come first, so every other root replaces one
    // of the same name: each skill folder on its own, so none a link leads
    // into the project is read.
    let mut roots = layout::SystemFolder::for_workspace(workspace)
        .into_iter()
        .flat_map(|base| {
            ["skill", "skills"]
                .into_iter()
                .flat_map(move |name| base.skill_folders(name))
        })
        .map(|path| (path, true, None))
        .collect::<Vec<_>>();
    roots.extend(plugins.into_iter().flat_map(|root| {
        haarness_core::definitions::component_paths(&root, "skills")
            .into_iter()
            .map(move |path| (path, true, Some(root.clone())))
    }));
    if let Some(home) = home.as_deref() {
        roots.push((home.join(".agents/skills"), true, None));
    }
    let claude = claude_compat(file_config);
    for (directory, project) in jsonconfig::claude_directories(home.as_deref(), workspace, trust) {
        if claude.files(project).skills() {
            roots.push((directory.join("skills"), true, None));
        }
    }
    roots.push((paths.skills.clone(), true, None));
    for root in layout::resource_roots(&config, home.as_deref(), workspace, trust) {
        for name in ["skill", "skills"] {
            roots.push((root.join(name), true, None));
        }
    }
    if trust {
        for directory in layout::project_directories(workspace) {
            roots.push((directory.join(".agents/skills"), true, None));
        }
    }
    for path in jsonconfig::configured_skill_paths(file_config, home.as_deref(), workspace) {
        roots.push((path, true, None));
    }
    for root in remote_skill_roots(paths, file_config) {
        roots.push((root, true, None));
    }
    roots
}

/// Cache directory for skills pulled from `skills.urls`.
fn remote_skill_cache(paths: &Paths) -> PathBuf {
    paths.data.join("remote-skills")
}

/// Pull every configured remote skill index (best effort) and return the
/// cache roots that now hold at least one skill.
fn remote_skill_roots(paths: &Paths, file_config: &FileConfig) -> Vec<PathBuf> {
    let cache = remote_skill_cache(paths);
    let mut roots = Vec::new();
    for url in file_config
        .skills
        .as_ref()
        .map(|skills| skills.urls.as_slice())
        .unwrap_or_default()
    {
        match jsonconfig::pull_remote_skills(&cache, url) {
            Ok(Some(root)) => {
                if !roots.contains(&root) {
                    roots.push(root);
                }
            }
            Ok(None) => tracing::warn!(
                "config: remote skill index {} lists no usable skills",
                haarness_core::redact::url(url)
            ),
            Err(error) => tracing::warn!(
                "config: skipped remote skill index {}: {}",
                haarness_core::redact::url(url),
                haarness_core::redact::urls_in(&error)
            ),
        }
    }
    roots
}

fn validate_asset_name(name: &str, kind: &str) -> Result<()> {
    if name.is_empty()
        || name.split(':').any(|part| {
            part.is_empty()
                || !part.chars().all(|character| {
                    character.is_ascii_alphanumeric() || matches!(character, '-' | '_')
                })
        })
    {
        anyhow::bail!(
            "{kind} name must contain colon-separated ASCII letters, digits, hyphens, or underscores"
        );
    }
    Ok(())
}

fn validate_qualified_model(model: &str, kind: &str) -> Result<()> {
    if model == "inherit" || haarness_core::definitions::unqualified_model(model) {
        return Ok(());
    }
    if model
        .split_once('/')
        .is_none_or(|(provider, model)| provider.trim().is_empty() || model.trim().is_empty())
    {
        anyhow::bail!(
            "{kind} model must use provider/model form, a model family (sonnet, opus, haiku, fable) or a Claude model id"
        );
    }
    Ok(())
}

fn managed_name_path(root: &Path, name: &str) -> Result<PathBuf> {
    validate_asset_name(name, "asset")?;
    Ok(name
        .split(':')
        .fold(root.to_path_buf(), |path, part| path.join(part)))
}

fn managed_asset_path(
    paths: &Paths,
    workspace: &Path,
    project: bool,
    kind: &str,
    name: &str,
    extension: &str,
) -> Result<PathBuf> {
    let root = if project {
        workspace.join(".haarness").join(kind)
    } else {
        paths.config.parent().unwrap_or(Path::new(".")).join(kind)
    };
    let mut target = managed_name_path(&root, name)?;
    target.set_extension(extension);
    Ok(target)
}

fn asset_body(
    inline: Option<String>,
    file: Option<PathBuf>,
    label: &str,
    flag: &str,
) -> Result<String> {
    let body = match (inline, file) {
        (Some(body), None) => body,
        (None, Some(path)) => fs::read_to_string(&path)
            .with_context(|| format!("read {label} from {}", path.display()))?,
        (None, None) => anyhow::bail!("provide the {label} with {flag} or --file"),
        (Some(_), Some(_)) => unreachable!("clap rejects conflicting body inputs"),
    };
    if body.trim().is_empty() {
        anyhow::bail!("{label} must not be empty");
    }
    Ok(body)
}

fn parse_agent_tools(values: &[String]) -> Result<std::collections::HashMap<String, bool>> {
    let mut tools = std::collections::HashMap::new();
    for value in values {
        let (name, enabled) = value
            .rsplit_once('=')
            .with_context(|| format!("agent tool must be NAME=true|false: {value}"))?;
        if name.trim().is_empty() {
            anyhow::bail!("agent tool name cannot be empty: {value}");
        }
        let enabled = match enabled {
            "true" => true,
            "false" => false,
            _ => anyhow::bail!("agent tool must end in =true or =false: {value}"),
        };
        tools.insert(name.trim().to_owned(), enabled);
    }
    Ok(tools)
}

fn parse_agent_permissions(values: &[String]) -> Result<Vec<haarness_core::PermissionRule>> {
    use haarness_core::{PermissionDecision, PermissionRule};

    values
        .iter()
        .map(|value| {
            let (pattern, decision) = value.rsplit_once('=').with_context(|| {
                format!("agent permission must be PATTERN=allow|ask|deny: {value}")
            })?;
            if pattern.trim().is_empty() {
                anyhow::bail!("agent permission pattern cannot be empty: {value}");
            }
            // In any letter case, as in haarness.json.
            let decision = match decision.to_ascii_lowercase().as_str() {
                "allow" => PermissionDecision::Allow,
                "ask" => PermissionDecision::Ask,
                "deny" => PermissionDecision::Deny,
                _ => anyhow::bail!("agent permission must end in =allow, =ask, or =deny: {value}"),
            };
            Ok(PermissionRule {
                pattern: pattern.trim().to_owned(),
                decision,
            })
        })
        .collect()
}

fn write_markdown_asset(
    path: &Path,
    metadata: &mut [(&str, Option<&str>)],
    body: &str,
    force: bool,
) -> Result<()> {
    if path.exists() && !force {
        anyhow::bail!(
            "{} already exists; pass --force to replace it",
            path.display()
        );
    }
    let parent = path
        .parent()
        .context("managed asset has no parent directory")?;
    fs::create_dir_all(parent)?;
    let mut content = String::from("---\n");
    for (name, value) in metadata.iter_mut() {
        if let Some(value) = value.filter(|value| !value.is_empty()) {
            use std::fmt::Write as _;
            let value = one_line_metadata(value);
            // JSON tools and permissions are YAML flow collections; other text
            // that would not read back as written (`Fix: typo`) is quoted.
            if serde_json::from_str::<serde_json::Value>(&value)
                .is_ok_and(|value| value.is_object() || value.is_array())
                || haarness_core::definitions::plain_value(&value)
            {
                writeln!(content, "{name}: {value}")?;
            } else {
                writeln!(content, "{name}: {}", serde_json::to_string(&value)?)?;
            }
        }
    }
    content.push_str("---\n");
    content.push_str(body.trim());
    content.push('\n');
    fs::write(path, content).with_context(|| format!("write {}", path.display()))?;
    Ok(())
}

fn one_line_metadata(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace(['\r', '\n'], " ")
}

/// A chat title, a schedule's or a terminal's name as the CLI prints it:
/// one line, with nothing in it a terminal would act on (a sequence that
/// sets the window title or writes the clipboard). An older server's title
/// or a name a program set can still hold one.
fn printed_title(title: &str) -> String {
    one_line_metadata(&haarness_protocol::clean_chat_title(title))
}

/// A schedule's row in `haarness schedule list`, `add` and `update`. An
/// agent can name a schedule, so its name is printed as a title is.
fn schedule_line(schedule: &haarness_scheduler::Schedule) -> String {
    format!(
        "{} {}",
        schedule.id,
        printed_title(&Scheduler::summary(schedule))
    )
}

/// `value` as indented JSON fit for a terminal. A string holding DEL or a
/// code of the 8-bit control set (U+007F–U+009F) comes out of serde_json
/// unescaped; here each is a `\u` escape instead, which decodes to the same
/// string.
fn printed_json(value: &impl Serialize) -> Result<String> {
    Ok(json_without_raw_controls(serde_json::to_string_pretty(
        value,
    )?))
}

fn json_without_raw_controls(json: String) -> String {
    use std::fmt::Write as _;
    let raw = |character: char| ('\u{7f}'..='\u{9f}').contains(&character);
    if !json.contains(raw) {
        return json;
    }
    let mut escaped = String::with_capacity(json.len() + 16);
    for character in json.chars() {
        if raw(character) {
            // Only a string can hold one, and an escape there reads the same.
            let _ = write!(escaped, "\\u{:04x}", u32::from(character));
        } else {
            escaped.push(character);
        }
    }
    escaped
}

fn remove_managed_asset(path: &Path, directory: bool, what: &str) -> Result<()> {
    if !path.exists() {
        anyhow::bail!(
            "There is no {what} in {}.",
            path.parent().unwrap_or(path).display()
        );
    }
    if directory {
        fs::remove_dir_all(path)?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(())
}

/// Running workspace servers hot-reload configuration and assets, so a change
/// needs no restart (and a restart would cancel a running turn).
fn reload_notice(paths: &Paths) {
    if read_runtime(paths).is_ok() {
        println!("The running Haarness server picks this up once no turn is running.");
    }
}

#[allow(clippy::too_many_arguments)]
async fn btw_command(
    paths: &Paths,
    workspace: &Path,
    trust: bool,
    thread_id: ThreadId,
    question: String,
    json_output: bool,
) -> Result<()> {
    if paths.workspace_id.is_none() {
        anyhow::bail!("chat {thread_id} not found in {}", workspace.display());
    }
    let discovery = ensure_workspace_server(paths, workspace, trust).await?;
    let client = haarness_tui::api::ApiClient::new(&discovery.url, &discovery.token)?;
    let response = client.btw(thread_id, question, Vec::new()).await?;
    if json_output {
        println!("{}", serde_json::to_string_pretty(&response)?);
    } else {
        println!("{}", response.answer);
    }
    Ok(())
}

async fn session_command(
    paths: &Paths,
    workspace: &Path,
    trust: bool,
    command: SessionCommand,
) -> Result<()> {
    if paths.workspace_id.is_none() {
        match command {
            SessionCommand::List { json, .. } => {
                if json {
                    println!("[]");
                } else {
                    println!("No chats in this folder yet.");
                }
                return Ok(());
            }
            SessionCommand::Import { .. } => {
                anyhow::bail!("current workspace is not registered");
            }
            _ => {
                anyhow::bail!("No chats in this folder yet.");
            }
        }
    }
    let discovery = ensure_workspace_server(paths, workspace, trust).await?;
    let client = haarness_tui::api::ApiClient::new(&discovery.url, &discovery.token)?;
    match command {
        SessionCommand::List { all, json } => {
            let sessions = if all {
                client.threads_including_archived().await?
            } else {
                client.threads().await?
            };
            if json {
                println!("{}", printed_json(&sessions)?);
            } else if sessions.is_empty() {
                println!("No chats in this folder yet.");
            } else {
                for session in sessions {
                    // One row per chat, whatever the title holds: scripts cut
                    // this list on tabs and lines.
                    println!(
                        "{}\t{}\t{}/{}\t{}{}",
                        session.id,
                        printed_title(&session.title),
                        session.provider,
                        session.model,
                        session
                            .updated_at
                            .with_timezone(&chrono::Local)
                            .format("%Y-%m-%d %H:%M"),
                        if session.archived { "\tarchived" } else { "" }
                    );
                }
            }
        }
        SessionCommand::Get { id, transcript } => {
            let id = ThreadId(id);
            let session = client.thread(id).await?;
            if transcript {
                let items = client.items(id).await?;
                println!(
                    "{}",
                    printed_json(&json!({"session": session, "items": items}))?
                );
            } else {
                println!("{}", printed_json(&session)?);
            }
        }
        SessionCommand::Archive { id } => {
            let session = client
                .update_thread(ThreadId(id), session_archive_request(true))
                .await?;
            println!(
                "Archived {} ({})",
                printed_title(&session.title),
                session.id
            );
        }
        SessionCommand::Unarchive { id } => {
            let session = client
                .update_thread(ThreadId(id), session_archive_request(false))
                .await?;
            println!(
                "Unarchived {} ({})",
                printed_title(&session.title),
                session.id
            );
        }
        SessionCommand::Fork {
            id,
            title,
            at,
            json,
        } => {
            let session = client
                .fork_thread_with(
                    ThreadId(id),
                    haarness_protocol::ForkThreadRequest {
                        title,
                        up_to_sequence: at,
                        before_item_id: None,
                    },
                )
                .await?;
            if json {
                println!("{}", printed_json(&session)?);
            } else {
                println!(
                    "Forked into {} ({})",
                    printed_title(&session.title),
                    session.id
                );
            }
        }
        SessionCommand::Export {
            id,
            sanitize,
            output,
            force,
        } => {
            let info = client.info().await?;
            if !info
                .capabilities
                .iter()
                .any(|capability| capability == SESSION_ARCHIVE_CAPABILITY)
            {
                anyhow::bail!(
                    "the connected Haarness server does not support {SESSION_ARCHIVE_CAPABILITY}"
                );
            }
            let archive = client
                .export_session_archive(ThreadId(id), sanitize)
                .await?;
            let mut payload = serde_json::to_vec_pretty(&archive)?;
            payload.push(b'\n');
            if let Some(path) = output {
                write_archive(&path, &payload, force).with_context(|| {
                    format!("failed to create session archive {}", path.display())
                })?;
                println!(
                    "Exported {} to {}{}",
                    plural(archive.threads.len(), "chat", "chats"),
                    path.display(),
                    if archive.sanitized {
                        " (sanitized)"
                    } else {
                        ""
                    }
                );
            } else {
                // Standard output may be a terminal: DEL and C1 controls go
                // as escapes there, which read back the same. `--output`
                // writes the archive as serialized.
                let payload = json_without_raw_controls(String::from_utf8(payload)?);
                io::stdout().write_all(payload.as_bytes())?;
            }
        }
        SessionCommand::Import { file, json } => {
            let info = client.info().await?;
            if !info
                .capabilities
                .iter()
                .any(|capability| capability == SESSION_ARCHIVE_CAPABILITY)
            {
                anyhow::bail!(
                    "the connected Haarness server does not support {SESSION_ARCHIVE_CAPABILITY}"
                );
            }
            let payload = fs::read(&file)
                .with_context(|| format!("failed to read session archive {}", file.display()))?;
            let archive: SessionArchive = serde_json::from_slice(&payload)
                .with_context(|| format!("invalid session archive JSON in {}", file.display()))?;
            let sanitized = archive.sanitized;
            let result = client.import_session_archive(archive).await?;
            if json {
                println!("{}", printed_json(&result)?);
            } else {
                println!(
                    "Imported chat {}: {} created, {} already here",
                    result.root.id,
                    result.created.len(),
                    result.merged.len()
                );
                if !result.restored.is_empty() {
                    println!(
                        "Replaced the redacted content of {} with this archive's.",
                        plural(result.restored.len(), "chat", "chats")
                    );
                } else if sanitized && !result.merged.is_empty() {
                    println!(
                        "This archive is sanitized, so chats already here kept their content."
                    );
                }
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn workspace_command(
    paths: &Paths,
    current_workspace_id: Option<&str>,
    trust: bool,
    approvals: haarness_tui::ApprovalLaunch,
    thread: Option<Uuid>,
    continue_last: bool,
    command: WorkspaceCommand,
) -> Result<()> {
    let manager = paths.workspace_manager()?;
    match command {
        WorkspaceCommand::List { json } => {
            let response = manager.list(current_workspace_id)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&response)?);
                return Ok(());
            }
            for project in &response.projects {
                println!(
                    "project\t{}\t{}\t{}{}",
                    project.id,
                    project.name,
                    project.root,
                    if project.git { "\tgit" } else { "" }
                );
                for workspace in response
                    .workspaces
                    .iter()
                    .filter(|workspace| workspace.project_id == project.id)
                {
                    println!(
                        "  {}\t{}\t{}\t{}{}{}",
                        if current_workspace_id == Some(workspace.id.as_str()) {
                            "*"
                        } else {
                            " "
                        },
                        workspace.id,
                        workspace.name,
                        workspace.path,
                        workspace
                            .branch
                            .as_deref()
                            .map_or_else(String::new, |branch| format!("\t{branch}")),
                        if workspace.exists { "" } else { "\tmissing" }
                    );
                }
            }
        }
        WorkspaceCommand::Create {
            name,
            from_ref,
            branch,
            path,
        } => {
            let current_workspace_id =
                current_workspace_id.context("current workspace is not registered")?;
            let response = manager.create_worktree(
                current_workspace_id,
                &WorkspaceCreateRequest {
                    name,
                    from_ref,
                    branch,
                    path: path.map(|path| path.display().to_string()),
                },
            )?;
            println!("{}", response.message);
            println!("{}", response.workspace.path);
        }
        WorkspaceCommand::Open {
            reference,
            path_only,
        } => {
            let workspace = manager.open_workspace(&reference)?;
            if path_only {
                println!("{}", workspace.path);
            } else {
                let target_paths = paths.scoped(&workspace.id, false)?;
                interactive(
                    &target_paths,
                    PathBuf::from(&workspace.path),
                    trust,
                    approvals,
                    thread,
                    continue_last,
                )
                .await?;
            }
        }
        WorkspaceCommand::Reset {
            reference,
            confirm,
            discard_changes,
            remove_untracked,
            to_ref,
        } => {
            let response = manager
                .reset_worktree(
                    &reference,
                    &WorkspaceResetRequest {
                        confirm,
                        discard_changes,
                        remove_untracked,
                        to_ref,
                    },
                )
                .map_err(worktree_flag_words)?;
            println!("{}", response.message);
        }
        WorkspaceCommand::Remove {
            reference,
            confirm,
            discard_changes,
            delete_branch,
        } => {
            let response = manager
                .remove_worktree(
                    &reference,
                    &WorkspaceRemoveRequest {
                        confirm,
                        discard_changes,
                        delete_branch,
                    },
                )
                .map_err(worktree_flag_words)?;
            println!("{}", response.message);
        }
    }
    Ok(())
}

/// The worktree manager names the API's fields (`confirm=true`); here they
/// are command-line flags.
fn worktree_flag_words(error: haarness_workspaces::WorkspaceError) -> anyhow::Error {
    let message = match &error {
        haarness_workspaces::WorkspaceError::Invalid(message) => message.clone(),
        other => other.to_string(),
    };
    anyhow::anyhow!(
        "{}",
        message
            .replace("confirm=true", "--confirm")
            .replace("discardChanges=true", "--discard-changes")
            .replace("removeUntracked", "--remove-untracked")
    )
}

fn session_archive_request(archived: bool) -> UpdateThreadRequest {
    UpdateThreadRequest {
        title: None,
        archived: Some(archived),
        agent: None,
        provider: None,
        model: None,
        ultracode: None,
    }
}

async fn workflow_command(
    paths: &Paths,
    workspace: &Path,
    trust: bool,
    yolo: bool,
    command: WorkflowCommand,
) -> Result<()> {
    // --yolo approves while `workflow run` waits; a detached run has nobody
    // left to approve for it.
    if yolo && matches!(command, WorkflowCommand::Run { detach: true, .. }) {
        anyhow::bail!(
            "--yolo approves a workflow's requests only while `haarness workflow run` waits for it; leave out --detach, or allow its tools with permission rules"
        );
    }
    // Read-only workflow discovery reads the filesystem directly without
    // registering the folder as a project or starting a background daemon.
    match &command {
        WorkflowCommand::List => {
            let catalog = build_workflow_catalog(paths, workspace, trust).list();
            if catalog.workflows.is_empty() {
                println!(
                    "No workflows. Save one in .haarness/workflows/ in this project, for example .haarness/workflows/audit.ts."
                );
            }
            for definition in catalog.workflows {
                let description = definition.meta.description.as_deref().unwrap_or("");
                if description.is_empty() {
                    println!("{}\t{}", definition.invocation, definition.path);
                } else {
                    println!(
                        "{}\t{}\t{}",
                        definition.invocation, description, definition.path
                    );
                }
            }
            for invalid in catalog.invalid {
                eprintln!("invalid workflow {}: {}", invalid.path, invalid.error);
            }
            return Ok(());
        }
        WorkflowCommand::Source { name } => {
            let source = build_workflow_catalog(paths, workspace, trust)
                .read_source(name)
                .map_err(|error| match error {
                    haarness_workflow_catalog::CatalogError::NotFound(invocation) => {
                        anyhow::anyhow!("workflow not found: {invocation}")
                    }
                    haarness_workflow_catalog::CatalogError::Read { path, message } => {
                        anyhow::anyhow!("cannot read workflow {path}: {message}")
                    }
                })?;
            print!("{}", source.source);
            return Ok(());
        }
        _ => {}
    }
    if paths.workspace_id.is_none() {
        match command {
            WorkflowCommand::Runs { .. } => {
                println!("No workflow runs yet. Start one with `haarness workflow run <name>`.");
                return Ok(());
            }
            WorkflowCommand::Inspect { run_id, .. }
            | WorkflowCommand::Cancel { run_id, .. }
            | WorkflowCommand::Pause { run_id, .. }
            | WorkflowCommand::Resume { run_id, .. }
            | WorkflowCommand::Delete { run_id } => {
                anyhow::bail!("workflow run {run_id} not found");
            }
            WorkflowCommand::Run { .. } => {
                anyhow::bail!("current workspace is not registered");
            }
            WorkflowCommand::List | WorkflowCommand::Source { .. } => unreachable!(),
        }
    }
    // Workflow mutations belong to the durable server too. In particular,
    // `workflow run --detach` must not be a task spawned inside a process that
    // exits immediately afterwards.
    let discovery = ensure_workspace_server(paths, workspace, trust).await?;
    let client = haarness_tui::api::ApiClient::new(&discovery.url, &discovery.token)?;

    match command {
        WorkflowCommand::List | WorkflowCommand::Source { .. } => {
            unreachable!("handled before the server starts")
        }
        WorkflowCommand::Runs { limit } => {
            let runs = client.workflow_runs(limit.clamp(1, 500)).await?;
            if runs.is_empty() {
                println!("No workflow runs yet. Start one with `haarness workflow run <name>`.");
            }
            for run in runs {
                println!(
                    "{}\t{}\t{}\t{}",
                    run.id,
                    workflow_status(run.status),
                    run.workflow_name,
                    run.time.updated.to_rfc3339()
                );
            }
        }
        WorkflowCommand::Run {
            name,
            args,
            agent,
            model,
            variant,
            detach,
            timeout_ms,
            json,
        } => {
            let args = args
                .as_deref()
                .map(serde_json::from_str)
                .transpose()
                .context("--args must be valid JSON")?;
            let started = client
                .start_workflow(WorkflowStartRequest {
                    name: Some(name),
                    args,
                    agent,
                    model,
                    variant,
                    // Always detach at the transport boundary. Synchronous
                    // CLI behavior is a client-side wait, so a client timeout
                    // or exit can never cancel the server-owned run.
                    wait: false,
                    timeout_ms: None,
                    ..WorkflowStartRequest::default()
                })
                .await?;
            if detach {
                print_workflow_run(&started, json)?;
            } else {
                let deadline =
                    timeout_ms.map(|timeout| Instant::now() + Duration::from_millis(timeout));
                let run = loop {
                    let run = client.workflow_run(started.id, None).await?;
                    if run.status != haarness_protocol::WorkflowRunStatus::Running {
                        break run;
                    }
                    if yolo && let Some(root) = run.thread_id {
                        approve_run_requests_once(&client, root).await?;
                    }
                    if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                        anyhow::bail!(
                            "workflow wait timed out; {} continues on the Haarness server (run {})",
                            run.workflow_name,
                            run.id
                        );
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                };
                print_workflow_run(&run, json)?;
            }
        }
        WorkflowCommand::Inspect { run_id, json } => {
            print_workflow_run(&client.workflow_run(WorkflowId(run_id), None).await?, json)?;
        }
        WorkflowCommand::Cancel { run_id, json } => {
            print_workflow_run(&client.cancel_workflow(WorkflowId(run_id)).await?, json)?;
        }
        WorkflowCommand::Pause { run_id, json } => {
            print_workflow_run(&client.pause_workflow(WorkflowId(run_id)).await?, json)?;
        }
        WorkflowCommand::Resume { run_id, json } => {
            print_workflow_run(&client.resume_workflow(WorkflowId(run_id)).await?, json)?;
        }
        WorkflowCommand::Delete { run_id } => {
            client.delete_workflow(WorkflowId(run_id)).await?;
            println!("deleted {run_id}");
        }
    }
    Ok(())
}

async fn schedule_command(
    paths: &Paths,
    workspace: &Path,
    trust: bool,
    project_config_override: Option<bool>,
    command: ScheduleCommand,
) -> Result<()> {
    // A schedule's runs approve their own requests: only a person sets one
    // up, changes it or switches it on.
    if matches!(
        command,
        ScheduleCommand::Add(_) | ScheduleCommand::Update(_) | ScheduleCommand::Enable { .. }
    ) && haarness_core::process_tree::this_process_for_agent()
    {
        anyhow::bail!(
            "Only you can set up a schedule or switch one on: its runs approve their own requests, and this command runs for an agent (in its command, a hook or another program Haarness started). Run it yourself."
        );
    }
    let scheduler = Scheduler::discover(std::env::current_exe()?, paths.root.clone())?;
    match command {
        ScheduleCommand::List { json } => {
            let jobs = scheduler.list()?;
            if json {
                println!("{}", serde_json::to_string_pretty(&jobs)?);
            } else if jobs.is_empty() {
                println!("No schedules configured.");
            } else {
                for schedule in jobs {
                    println!("{}", schedule_line(&schedule));
                }
            }
        }
        ScheduleCommand::Get { reference } => {
            println!(
                "{}",
                serde_json::to_string_pretty(&scheduler.require(&reference)?)?
            );
        }
        ScheduleCommand::Add(args) => {
            let directory = args.directory.unwrap_or_else(|| workspace.to_path_buf());
            let model = match args.model {
                Some(model) => Some(check_schedule_model(paths, &directory, trust, &model).await?),
                None => None,
            };
            let schedule = scheduler.create(CreateSchedule {
                name: args.name,
                prompt: args.prompt,
                request: args.natural,
                workspace: directory,
                directory: None,
                model,
                agent: args.agent,
                variant: args.variant,
                trust_project: trust,
                enabled: !args.disabled,
                trigger: schedule_trigger(args.every, args.cron, args.at)?,
                timezone: args.timezone,
            })?;
            println!("{}", schedule_line(&schedule));
        }
        ScheduleCommand::Update(mut args) => {
            if let Some(model) = args.model.clone().filter(|model| !model.trim().is_empty()) {
                let directory = match &args.directory {
                    Some(directory) => directory.clone(),
                    None => scheduler.require(&args.reference)?.workspace,
                };
                args.model = Some(check_schedule_model(paths, &directory, trust, &model).await?);
            }
            let enabled = args
                .enable
                .then_some(true)
                .or(args.disable.then_some(false));
            let schedule = scheduler.update(
                &args.reference,
                UpdateSchedule {
                    name: args.name,
                    prompt: args.prompt,
                    request: args.natural,
                    workspace: args.directory,
                    model: args.model.map(Some),
                    agent: args.agent.map(Some),
                    variant: args.variant.map(Some),
                    trust_project: project_config_override,
                    enabled,
                    trigger: schedule_trigger(args.every, args.cron, args.at)?,
                    timezone: args.timezone.map(Some),
                },
            )?;
            println!("{}", schedule_line(&schedule));
        }
        ScheduleCommand::Remove { reference } => {
            let schedule = scheduler.remove(&reference)?;
            println!("Removed {}", printed_title(&schedule.name));
        }
        ScheduleCommand::Enable { reference } => {
            let schedule = scheduler.toggle(&reference, true)?;
            println!("Enabled {}", printed_title(&schedule.name));
        }
        ScheduleCommand::Disable { reference } => {
            let schedule = scheduler.toggle(&reference, false)?;
            println!("Disabled {}", printed_title(&schedule.name));
        }
        ScheduleCommand::Run { reference, json } => {
            let schedule = scheduler.require(&reference)?;
            let scheduler = scheduler.clone();
            let run = tokio::task::spawn_blocking(move || scheduler.run_now(&reference)).await??;
            if json {
                println!("{}", serde_json::to_string_pretty(&run)?);
            } else if run.status == ScheduleRunStatus::Skipped {
                println!(
                    "{}: {}",
                    printed_title(&schedule.name),
                    run.error.as_deref().unwrap_or("skipped")
                );
            } else if run.status == ScheduleRunStatus::Success {
                println!(
                    "Ran {}{}",
                    printed_title(&schedule.name),
                    run.thread_id
                        .map(|id| format!(" in chat {id}"))
                        .unwrap_or_default()
                );
                if let Some(response) = run.response.as_deref().filter(|text| !text.is_empty()) {
                    println!("{response}");
                }
                if let Some(note) = &run.note {
                    println!("{note}");
                }
            }
            if run.status == ScheduleRunStatus::Failed {
                anyhow::bail!(
                    "scheduled run failed: {}",
                    run.error.as_deref().unwrap_or("unknown error")
                );
            }
        }
        ScheduleCommand::History {
            reference,
            limit,
            json,
        } => {
            let runs = scheduler.history(&reference, limit.clamp(1, 500))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&runs)?);
            } else if runs.is_empty() {
                println!("This schedule has not run yet.");
            } else {
                for run in runs {
                    let mut row = format!(
                        "{:?}\t{}",
                        run.status,
                        run.finished_at
                            .with_timezone(&chrono::Local)
                            .format("%Y-%m-%d %H:%M")
                    );
                    for field in [
                        run.thread_id.map(|id| format!("chat {id}")),
                        run.error,
                        run.note,
                    ]
                    .into_iter()
                    .flatten()
                    {
                        row.push('\t');
                        row.push_str(&field);
                    }
                    println!("{row}");
                }
            }
        }
        ScheduleCommand::Logs {
            reference,
            tail,
            open,
        } => {
            let is_schedule_log = reference.is_some();
            let path = reference.map_or_else(
                || Ok(scheduler.logs_dir()),
                |reference| {
                    scheduler
                        .require(&reference)
                        .map(|schedule| scheduler.log_path(schedule.id))
                },
            )?;
            if let Some(count) = tail {
                // clap requires a schedule reference with --tail.
                let content = match fs::read_to_string(&path) {
                    Ok(content) => content,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        println!("No runs logged yet in {}", path.display());
                        return Ok(());
                    }
                    Err(error) => return Err(error.into()),
                };
                let lines: Vec<&str> = content.lines().collect();
                for line in &lines[lines.len().saturating_sub(count)..] {
                    println!("{line}");
                }
                return Ok(());
            }
            println!("{}", path.display());
            // Revealing a file is opt-in: over SSH, in scripts and with piped
            // output a file manager window is never what was asked for.
            if open {
                let directory = if is_schedule_log {
                    path.parent().unwrap_or(&path)
                } else {
                    &path
                };
                fs::create_dir_all(directory)?;
                let mut reveal = if cfg!(target_os = "macos") {
                    let mut command = ProcessCommand::new("open");
                    if is_schedule_log && path.is_file() {
                        command.arg("-R").arg(&path);
                    } else {
                        command.arg(directory);
                    }
                    command
                } else if cfg!(target_os = "windows") {
                    let mut command = ProcessCommand::new("explorer");
                    command.arg(directory);
                    command
                } else {
                    let mut command = ProcessCommand::new("xdg-open");
                    command.arg(directory);
                    command
                };
                let status = reveal.status().context("open the schedule log folder")?;
                // explorer.exe exits 1 even when it opened the folder.
                if !status.success() && !cfg!(target_os = "windows") {
                    anyhow::bail!("could not open {}", directory.display());
                }
            }
        }
        ScheduleCommand::Trigger { reference, source } => {
            let run = execute_schedule(paths, &scheduler, &reference, source, trust).await?;
            println!("{}", serde_json::to_string(&run)?);
            if run.status == ScheduleRunStatus::Failed {
                anyhow::bail!(
                    "scheduled run failed: {}",
                    run.error.as_deref().unwrap_or("unknown error")
                );
            }
        }
    }
    Ok(())
}

/// A schedule runs unattended, maybe hours later, so a provider that does not
/// exist is refused now. A model missing from a provider's list only warns:
/// some providers serve more models than they list. Returns the model to
/// store: a preset's other id (`together/…`) becomes the id the provider is
/// listed under, which is the one a run can find.
async fn check_schedule_model(
    paths: &Paths,
    workspace: &Path,
    trust: bool,
    model: &str,
) -> Result<String> {
    // The scheduler itself explains the provider/model form.
    let Some((provider_id, model_id)) = model.trim().split_once('/') else {
        return Ok(model.to_owned());
    };
    let config = load_config(paths, workspace, trust)?;
    let (auth, fence) = key_addresses::current_or_none(paths, workspace, &config);
    let credentials = resolved_credentials(&auth);
    let (instances, disabled) = provider_instances(&config, &credentials, &fence);
    let providers = NativeProviderRegistry::discover_with_providers_and_store(
        instances,
        &disabled,
        Arc::new(CredentialStore::new(paths.auth.clone())),
        &fence.providers(),
    )
    .await;
    let listed = providers.list();
    let storage_id = haarness_protocol::provider_storage_id(provider_id);
    let listed_id = haarness_providers::listed_provider_id(storage_id, |id| {
        listed.iter().any(|provider| provider.id == id)
    });
    let Some(provider) = listed.iter().find(|provider| provider.id == listed_id) else {
        anyhow::bail!(
            "no provider named '{provider_id}' for --model {model}; run `haarness providers` to see the provider ids"
        );
    };
    if !provider.models.is_empty() && !provider.models.iter().any(|known| known.id == model_id) {
        eprintln!(
            "Warning: {} does not list {model_id}; check `haarness models {provider_id}`. The schedule fails when it runs if the model is not offered.",
            provider.name
        );
    }
    Ok(if listed_id == storage_id {
        model.to_owned()
    } else {
        format!("{listed_id}/{model_id}")
    })
}

fn schedule_trigger(
    every: Option<String>,
    cron: Option<String>,
    at: Option<String>,
) -> Result<Option<ScheduleTrigger>> {
    if let Some(value) = every {
        let value = value.trim().to_lowercase();
        let split = value
            .find(|character: char| !character.is_ascii_digit())
            .context("--every must look like 5m, 2h, or 1d")?;
        let amount = value[..split].parse::<u64>()?;
        let unit = value[split..].trim();
        let factor = match unit {
            "s" | "sec" | "second" | "seconds" => 1,
            "m" | "min" | "minute" | "minutes" => 60,
            "h" | "hour" | "hours" => 60 * 60,
            "d" | "day" | "days" => 60 * 60 * 24,
            _ => anyhow::bail!("invalid --every unit: {unit}"),
        };
        return Ok(Some(ScheduleTrigger::Interval {
            seconds: amount
                .checked_mul(factor)
                .context("schedule interval is too large")?,
        }));
    }
    if let Some(expression) = cron {
        return Ok(Some(ScheduleTrigger::Cron { expression }));
    }
    if let Some(at) = at {
        let at = chrono::DateTime::parse_from_rfc3339(&at)
            .map(|value| value.with_timezone(&chrono::Utc))
            .with_context(
                || "--at must be an RFC3339 timestamp such as 2026-08-27T09:00:00+09:00",
            )?;
        return Ok(Some(ScheduleTrigger::Once { at }));
    }
    Ok(None)
}

async fn execute_schedule(
    paths: &Paths,
    scheduler: &Scheduler,
    reference: &str,
    source: ScheduleRunSource,
    trust: bool,
) -> Result<ScheduleRun> {
    let schedule = scheduler.require(reference)?;
    let started_at = chrono::Utc::now();
    if !schedule.enabled && source != ScheduleRunSource::Manual {
        return Ok(ScheduleRun {
            id: Uuid::now_v7(),
            schedule_id: schedule.id,
            status: ScheduleRunStatus::Skipped,
            source,
            started_at,
            finished_at: started_at,
            thread_id: None,
            turn_id: None,
            response: None,
            error: Some("Schedule is disabled.".into()),
            note: None,
        });
    }
    let Some(guard) = scheduler.acquire(&schedule)? else {
        let run = ScheduleRun {
            id: Uuid::now_v7(),
            schedule_id: schedule.id,
            status: ScheduleRunStatus::Skipped,
            source,
            started_at,
            finished_at: chrono::Utc::now(),
            thread_id: None,
            turn_id: None,
            response: None,
            error: Some("Skipped: the previous run was still going.".into()),
            note: None,
        };
        scheduler.record(&schedule, &run)?;
        return Ok(run);
    };

    let mut thread_id = None;
    let mut turn_id = None;
    let result = async {
        // Resolve the schedule's configured workspace only after confirming
        // the schedule exists, so an invalid trigger never registers a folder.
        let schedule_workspace =
            dunce::canonicalize(&schedule.workspace).unwrap_or_else(|_| schedule.workspace.clone());
        let workspace_manager = paths.workspace_manager()?;
        let registered = workspace_manager
            .register_local(&schedule_workspace)
            .map_err(anyhow::Error::new)?;
        let migrate_legacy = !registered.chat_home && workspace_manager.registered_count()? == 1;
        let scoped = paths.scoped(&registered.id, migrate_legacy)?;
        let discovery = ensure_workspace_server(
            &scoped,
            &schedule_workspace,
            schedule.trust_project && trust && !registered.chat_home,
        )
        .await?;
        let client = haarness_tui::api::ApiClient::new(&discovery.url, &discovery.token)?;
        let (provider, model) = schedule
            .model
            .as_deref()
            .map(|value| {
                value
                    .split_once('/')
                    .map(|(provider, model)| (Some(provider.to_owned()), Some(model.to_owned())))
                    .context("scheduled model must use provider/model form")
            })
            .transpose()?
            .unwrap_or((None, None));
        let thread = client
            .create_thread(CreateThreadRequest {
                id: None,
                schedule: Some(haarness_protocol::ScheduleOrigin {
                    id: schedule.id,
                    name: schedule.name.clone(),
                }),
                title: Some(schedule_run_title(&schedule.name, chrono::Local::now())),
                parent_id: None,
                agent: schedule.agent.clone(),
                provider: provider.clone(),
                model: model.clone(),
                ultracode: None,
                // A schedule made in a chat with a folder of its own works there.
                directory: schedule
                    .directory
                    .as_ref()
                    .map(|folder| folder.display().to_string()),
            })
            .await?;
        thread_id = Some(thread.id.0);
        let turn = client
            .start_turn(
                thread.id,
                StartTurnRequest {
                    request_id: RequestId::new(),
                    text: schedule.prompt.clone(),
                    attachments: Vec::new(),
                    resources: Vec::new(),
                    synthetic: false,
                    auto_approve: true,
                    agent: schedule.agent.clone(),
                    provider,
                    model,
                    reasoning_effort: schedule.variant.clone(),
                    tools: Some(HashMap::from([("question".into(), false)])),
                    command: None,
                    ..Default::default()
                },
            )
            .await?;
        turn_id = Some(turn.id.0);
        follow_scheduled_run(
            &client,
            thread.id,
            turn.id,
            schedule_background_limit(),
            schedule_run_ceiling(),
        )
        .await
    };
    // A run may last longer than a lock nothing can check is trusted for
    // (an hour unwritten), so it keeps its lock fresh while it goes.
    let keeper = guard.keeper();
    let beat = tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            keeper.refresh();
        }
    });
    let result = result.await;
    beat.abort();

    let run = match result {
        Ok(end) => ScheduleRun {
            id: Uuid::now_v7(),
            schedule_id: schedule.id,
            status: if end.error.is_none() {
                ScheduleRunStatus::Success
            } else {
                ScheduleRunStatus::Failed
            },
            source,
            started_at,
            finished_at: chrono::Utc::now(),
            thread_id,
            turn_id,
            response: Some(end.response),
            error: end.error,
            note: end.note,
        },
        Err(error) => ScheduleRun {
            id: Uuid::now_v7(),
            schedule_id: schedule.id,
            status: ScheduleRunStatus::Failed,
            source,
            started_at,
            finished_at: chrono::Utc::now(),
            thread_id,
            turn_id,
            response: None,
            error: Some(format!("{error:#}")),
            note: None,
        },
    };
    scheduler.finish(&schedule, run, guard)
}

/// How a scheduled run ended, beside what its agent said.
#[derive(Debug, PartialEq, Eq)]
struct ScheduledEnd {
    /// What the agent said in the run's own turns.
    response: String,
    /// Why the run failed, when it did.
    error: Option<String>,
    /// A line beside a success: what the run stopped as it ended.
    note: Option<String>,
}

/// A scheduled run from its first turn `first` on: it waits for that turn,
/// then for the work the run's own turns left in the background (see
/// [`RunWork`]) and the turns its results start, and stops what is left at
/// its end, so none of the run's work outlives it. Nothing a person started
/// in the chat meanwhile is waited for or stopped.
///
/// What holds the run: its subagents, workflows and result turns, for
/// `limit` counted from the end of the first turn or of its last command
/// with a time limit, whichever is later; and its commands with a time limit
/// of their own, until that limit, however long it is. A command with no
/// time limit holds nothing: once the rest has settled it is stopped and
/// named in the run's note. When `limit` runs out, what is left is stopped
/// and the run fails, naming it. Nothing of the run outlasts `ceiling` from
/// its start, its first turn and timed commands included. A first turn that
/// fails, or a wait that fails, stops what the run left too and names it in
/// the error.
async fn follow_scheduled_run(
    client: &haarness_tui::api::ApiClient,
    thread: ThreadId,
    first: TurnId,
    limit: Duration,
    ceiling: Duration,
) -> Result<ScheduledEnd> {
    let mut work = RunWork::new(thread, first);
    let deadline = chrono::Utc::now() + to_delta(ceiling);
    let outcome = match wait_for_first_turn(client, &mut work, deadline).await {
        Ok(()) => wait_for_run_work(client, &mut work, limit, ceiling, deadline).await,
        Err(error) => Err(error),
    };
    match outcome {
        Ok(end) => Ok(end),
        Err(error) => Err(end_failed_run(client, &mut work, error).await),
    }
}

/// The run failed with `error`, and ends here: nothing it started may go on
/// without it. What the last look that worked found is stopped even when
/// the chat can no longer be read, and the error names what was.
async fn end_failed_run(
    client: &haarness_tui::api::ApiClient,
    work: &mut RunWork,
    error: anyhow::Error,
) -> anyhow::Error {
    // A look that fails leaves what the one before it found.
    let _ = work.look(client).await;
    let stopped = end_run_work(client, work).await.unwrap_or_default();
    if stopped.is_empty() {
        return error;
    }
    let error = format!("{error:#}");
    anyhow::anyhow!(
        "{}. What the run had started was stopped: {}.",
        error.trim_end().trim_end_matches('.'),
        stopped.join(", ")
    )
}

/// Wait for the run's first turn to end, declining its questions, or until
/// `deadline`, when what follows stops it.
async fn wait_for_first_turn(
    client: &haarness_tui::api::ApiClient,
    work: &mut RunWork,
    deadline: chrono::DateTime<chrono::Utc>,
) -> Result<()> {
    let first = work.turns[0];
    loop {
        let current = client.turn(first).await?;
        decline_run_questions_client(client, work, true).await?;
        if !matches!(current.status, TurnStatus::Queued | TurnStatus::Running) {
            if current.status != TurnStatus::Completed {
                anyhow::bail!(current.error.unwrap_or_else(|| "turn failed".into()));
            }
            return Ok(());
        }
        if chrono::Utc::now() >= deadline {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// [`follow_scheduled_run`] once the first turn ended, or `deadline` came.
async fn wait_for_run_work(
    client: &haarness_tui::api::ApiClient,
    work: &mut RunWork,
    limit: Duration,
    ceiling: Duration,
    deadline: chrono::DateTime<chrono::Utc>,
) -> Result<ScheduledEnd> {
    let started = chrono::Utc::now();
    // The clock that `limit` counts on: later for each of the run's
    // commands with a time limit that ends (its end may start a turn).
    let mut until = started + to_delta(limit);
    // Why the wait stopped what was left, for the run's record.
    let mut cut = None;
    let mut loose = Vec::new();
    // Nothing held at the last look: the next one, at once, makes sure (a
    // result may have moved between two of that look's reads).
    let mut quiet = false;
    loop {
        work.look(client).await?;
        decline_run_questions_client(client, work, false).await?;
        let left = work.left();
        if let Some(ended) = left.timed_ended {
            until = until.max(ended + to_delta(limit));
        }
        if left.held.is_empty() && left.timed.is_empty() {
            if !quiet {
                quiet = true;
                continue;
            }
            // A command with no time limit holds nothing: it ends with the
            // run, and then the chat is looked at again, since one that
            // ended by itself just before may have started a turn.
            if !end_loose_commands(client, work, &mut loose).await? {
                break;
            }
            quiet = false;
            continue;
        }
        quiet = false;
        let now = chrono::Utc::now();
        // Nothing stops while a command of the run with a time limit runs,
        // short of the run's ceiling.
        let reached = if now >= deadline {
            Some(RunCut::Ceiling(ceiling))
        } else if left.timed.is_empty() && now >= until {
            Some(RunCut::Limit(limit))
        } else {
            None
        };
        if let Some(reached) = reached {
            let stopped = end_run_work(client, work).await?;
            if !stopped.is_empty() {
                cut = Some(reached.line(&stopped));
            }
            break;
        }
        // Closely while the work is young, then every few seconds.
        let every = if now - started < chrono::TimeDelta::minutes(1) {
            Duration::from_millis(250)
        } else {
            Duration::from_secs(2)
        };
        tokio::time::sleep(every).await;
    }
    if cut.is_none() {
        end_loose_commands(client, work, &mut loose).await?;
    }
    let last = match work.last_turn() {
        Some(turn) => Some(client.turn(turn).await?),
        None => None,
    };
    Ok(ScheduledEnd {
        response: work.said.join("\n"),
        error: schedule_outcome(cut.as_deref(), last.as_ref(), &work.failed).err(),
        note: (!loose.is_empty()).then(|| {
            format!(
                "Stopped as the run ended, having no time limit: {}.",
                loose.join(", ")
            )
        }),
    })
}

fn to_delta(duration: Duration) -> chrono::TimeDelta {
    chrono::TimeDelta::from_std(duration).unwrap_or(chrono::TimeDelta::MAX)
}

/// A scheduled run's own work in its chat, read as the chat grows: the
/// run's turns (its first, and each one the result of its own work starts),
/// the subagents, workflows and commands they started, and which of their
/// results reached the chat; and the workflows its subagents started from
/// their own chats, whose results come there. A turn a person starts in
/// the chat, and what it starts, are not the run's, nor what a turn of the
/// run starts once its agent has read a person's message written into it.
#[derive(Debug)]
struct RunWork {
    thread: ThreadId,
    /// The run's turns, in the order they began.
    turns: Vec<TurnId>,
    /// The chat's items read so far, through this sequence.
    read: u64,
    /// Turns whose first item was read: a result steered into a turn
    /// already running starts none.
    begun: std::collections::HashSet<TurnId>,
    /// Each subagent's chat: the turn that started it, and its description.
    subagents: HashMap<ThreadId, (TurnId, String)>,
    /// The descriptions of `task` calls, by call id.
    described: HashMap<String, String>,
    /// `task` calls whose subagent ran in the background.
    in_background: std::collections::HashSet<String>,
    /// Workflow runs the run's turns started in the background, by name.
    workflows: HashMap<WorkflowId, String>,
    /// Those of them the server no longer has: deleted, so ended.
    deleted: std::collections::HashSet<WorkflowId>,
    /// Workflow runs started from the chats under the run's (those of its
    /// subagents, and under them), by id: the chat each was started from,
    /// where its result comes, and its name.
    nested: HashMap<WorkflowId, (ThreadId, String)>,
    /// Those of them that ended and whose chat was quiet since: neither
    /// their result nor a turn it starts is still to come there.
    settled: std::collections::HashSet<WorkflowId>,
    /// The chats of nested runs that ended unsettled, as last asked: the
    /// turn running there, and how many results they are owed.
    nested_chats: HashMap<ThreadId, (Option<TurnId>, u32)>,
    /// Whether a subagent of the run ran at the last listing of nested
    /// runs: one more listing follows its end.
    listed_running: bool,
    /// Whether a subagent of the run was read in the chat since that
    /// listing: the next look lists nested runs, since the subagent may
    /// have started one and ended between two looks (as every foreground
    /// subagent of the first turn has before the first look).
    subagent_read: bool,
    /// The server runs no workflows (it refused to list them).
    no_workflows: bool,
    /// The `workflow` calls that start a run, by call id, with the name
    /// they ask for (the run's own name replaces it once read).
    workflow_starts: HashMap<String, String>,
    /// Commands the run's turns ran, from their results.
    commands: std::collections::HashSet<String>,
    /// The run's commands with no time limit it has asked to stop.
    stopping: std::collections::HashSet<String>,
    /// The parent of each chat under the run's, as far as asked.
    parents: HashMap<ThreadId, Option<ThreadId>>,
    /// Whether the server can stop the run's work, once asked.
    can_stop: Option<bool>,
    /// Background results that reached the chat.
    told: std::collections::HashSet<String>,
    /// The run's commands seen running with a time limit of their own.
    timed: std::collections::HashSet<String>,
    /// Background results the chat is owed, when last asked (anyone's).
    owed: u32,
    /// The chat's commands as last listed.
    listed: Vec<haarness_protocol::ShellCommandInfo>,
    /// The chat's subagents as last listed.
    tasks: Vec<haarness_protocol::BackgroundTaskInfo>,
    /// The chat's running turn, when last asked.
    active: Option<TurnId>,
    /// The run's workflows that are still going, as last asked.
    running: Vec<WorkflowId>,
    /// The run's background subagents that failed, by description.
    failed: Vec<String>,
    /// What the agent said in the run's turns.
    said: Vec<String>,
    /// A person's messages written into the run's turns that its agent
    /// has not read yet, by item, with their turn.
    steers: HashMap<haarness_protocol::ItemId, TurnId>,
    /// The run's turns whose agent has read one: what it says and starts
    /// from then on answers the person, and is theirs.
    answering: std::collections::HashSet<TurnId>,
    /// The calls made in those turns since: the person's.
    persons_calls: std::collections::HashSet<String>,
}

/// What a run still has going (see [`RunWork::left`]).
#[derive(Debug, Default)]
struct RunLeft {
    /// What holds the run until its limit: a turn, subagents, workflows,
    /// results on their way into the chat.
    held: Vec<String>,
    /// Its commands with a time limit that still run.
    timed: Vec<String>,
    /// When the last of its commands with a time limit ended, if one did.
    timed_ended: Option<chrono::DateTime<chrono::Utc>>,
}

impl RunWork {
    fn new(thread: ThreadId, first: TurnId) -> Self {
        Self {
            thread,
            turns: vec![first],
            read: 0,
            begun: std::collections::HashSet::from([first]),
            subagents: HashMap::new(),
            described: HashMap::new(),
            in_background: std::collections::HashSet::new(),
            workflows: HashMap::new(),
            deleted: std::collections::HashSet::new(),
            nested: HashMap::new(),
            settled: std::collections::HashSet::new(),
            nested_chats: HashMap::new(),
            listed_running: false,
            subagent_read: false,
            no_workflows: false,
            workflow_starts: HashMap::new(),
            commands: std::collections::HashSet::new(),
            stopping: std::collections::HashSet::new(),
            parents: HashMap::new(),
            can_stop: None,
            told: std::collections::HashSet::new(),
            timed: std::collections::HashSet::new(),
            owed: 0,
            listed: Vec::new(),
            tasks: Vec::new(),
            active: None,
            running: Vec::new(),
            failed: Vec::new(),
            said: Vec::new(),
            steers: HashMap::new(),
            answering: std::collections::HashSet::new(),
            persons_calls: std::collections::HashSet::new(),
        }
    }

    fn owns(&self, turn: Option<TurnId>) -> bool {
        turn.is_some_and(|turn| self.turns.contains(&turn))
    }

    /// Whether call `call_id` of turn `turn` is the run's: made in a turn of
    /// the run before a person's message there was read.
    fn owns_call(&self, turn: Option<TurnId>, call_id: &str) -> bool {
        self.owns(turn) && !self.persons_calls.contains(call_id)
    }

    /// The run's most recent turn.
    fn last_turn(&self) -> Option<TurnId> {
        self.turns.last().copied()
    }

    /// Read what changed in the chat since the last look. The work in the
    /// background is read first, then the chat, then whether a turn runs:
    /// a result leaves the background only once the turn it starts is in
    /// the chat, so no look finds the run's work in neither.
    async fn look(&mut self, client: &haarness_tui::api::ApiClient) -> Result<()> {
        // Commands before the chat, too: a notice read below names one.
        self.listed = client.shell_commands(self.thread).await?;
        self.tasks = client.background_tasks(self.thread).await?;
        let known = self.untold_workflows();
        self.running = self.workflows_going(client, &known).await?;
        let nested = self.nested_going(client).await?;
        self.running.extend(nested);
        let items = client.items_after(self.thread, self.read).await?;
        for item in &items {
            self.read_item(item);
        }
        self.read = items
            .iter()
            .map(|item| item.sequence)
            .fold(self.read, u64::max);
        // A workflow first seen in these items.
        let fresh = self
            .untold_workflows()
            .into_iter()
            .filter(|id| !known.contains(id))
            .collect::<Vec<_>>();
        let going = self.workflows_going(client, &fresh).await?;
        self.running.extend(going);
        let activity = client.thread_activity(self.thread).await?;
        self.active = activity.active_turn.map(|turn| turn.id);
        self.owed = activity.background;
        self.look_at_nested_chats(client).await?;
        let timed = self
            .own_commands()
            .filter(|command| {
                command.state.is_live() && command.background && command.stops_at.is_some()
            })
            .map(|command| command.id.clone())
            .collect::<Vec<_>>();
        self.timed.extend(timed);
        Ok(())
    }

    /// The workflow runs started from the chats under the run's that are
    /// still going (paused ones too), any new one among them found first.
    /// The chat tree's runs are listed while a subagent of the run runs
    /// (and once after), at the look after one of its subagents was read in
    /// the chat, and while a nested run is not settled: nothing else starts
    /// one. Only a server that can stop them lists a tree's runs.
    async fn nested_going(
        &mut self,
        client: &haarness_tui::api::ApiClient,
    ) -> Result<Vec<WorkflowId>> {
        let running = self.own_tasks().next().is_some();
        let unsettled = self
            .nested
            .keys()
            .any(|id| !self.settled.contains(id) && !self.deleted.contains(id));
        let ran = std::mem::replace(&mut self.listed_running, running);
        let read = std::mem::take(&mut self.subagent_read);
        let list = running || ran || read || unsettled;
        if !list || self.no_workflows || !self.can_stop(client).await? {
            return Ok(Vec::new());
        }
        let going = |status| {
            matches!(
                status,
                haarness_protocol::WorkflowRunStatus::Running
                    | haarness_protocol::WorkflowRunStatus::Paused
            )
        };
        let mut running = Vec::new();
        let mut listed = std::collections::HashSet::new();
        let runs = match client.workflow_runs_in_tree(self.thread, 100).await {
            Ok(runs) => runs,
            // A server that runs no workflows has none to list.
            Err(error)
                if haarness_tui::api::refusal_status(&error)
                    .is_some_and(|status| status.is_client_error()) =>
            {
                self.no_workflows = true;
                return Ok(Vec::new());
            }
            Err(error) => return Err(error),
        };
        for run in runs {
            // The chat's own are told apart by its items.
            let Some(chat) = run
                .definition
                .launch_thread_id
                .filter(|chat| *chat != self.thread)
            else {
                continue;
            };
            if !self.nested.contains_key(&run.id) {
                if !self.owns_chat(client, chat).await? {
                    continue;
                }
                self.nested
                    .insert(run.id, (chat, run.workflow_name.clone()));
            }
            listed.insert(run.id);
            if going(run.status) {
                running.push(run.id);
            }
        }
        // One the list leaves out: deleted, or older than what it shows.
        let missing = self
            .nested
            .keys()
            .filter(|id| {
                !listed.contains(id) && !self.settled.contains(id) && !self.deleted.contains(id)
            })
            .copied()
            .collect::<Vec<_>>();
        for id in missing {
            match client.workflow_run(id, None).await {
                Ok(run) if going(run.status) => running.push(id),
                Ok(_) => {}
                Err(error)
                    if haarness_tui::api::refusal_status(&error)
                        == Some(reqwest::StatusCode::NOT_FOUND) =>
                {
                    self.deleted.insert(id);
                }
                Err(error) => return Err(error),
            }
        }
        Ok(running)
    }

    /// Look at the chats nested runs that ended were started from: each
    /// run's result comes there, and may start a turn there. A chat with
    /// neither a turn running nor a result owed has settled them.
    async fn look_at_nested_chats(&mut self, client: &haarness_tui::api::ApiClient) -> Result<()> {
        let ended = self
            .nested
            .iter()
            .filter(|(id, _)| !self.running.contains(id) && !self.settled.contains(id))
            .map(|(id, (chat, _))| (*id, *chat))
            .collect::<Vec<_>>();
        self.nested_chats.clear();
        let chats = ended
            .iter()
            .map(|(_, chat)| *chat)
            .collect::<std::collections::HashSet<_>>();
        for chat in chats {
            let activity = client.thread_activity(chat).await?;
            let turn = activity.active_turn.map(|turn| turn.id);
            if turn.is_none() && activity.background == 0 {
                self.settled.extend(
                    ended
                        .iter()
                        .filter(|(_, from)| *from == chat)
                        .map(|(id, _)| *id),
                );
            } else {
                self.nested_chats.insert(chat, (turn, activity.background));
            }
        }
        Ok(())
    }

    /// The nested runs that ended whose chat has not settled them, each
    /// with that chat's running turn, if one runs.
    /// A chat where a subagent of the run still runs is left out: that
    /// subagent holds the run, and is stopped with it.
    fn unsettled_results(&self) -> impl Iterator<Item = (&str, Option<TurnId>)> {
        self.nested.iter().filter_map(|(id, (chat, name))| {
            self.nested_chats
                .get(chat)
                .filter(|_| !self.running.contains(id) && !self.settled.contains(id))
                .filter(|_| !self.own_tasks().any(|task| task.child_thread_id == *chat))
                .map(|(turn, _)| (name.as_str(), *turn))
        })
    }

    /// Whether a nested run's result is on its way into its chat, no turn
    /// running there yet.
    fn nested_result_coming(&self) -> bool {
        self.nested_chats
            .values()
            .any(|(turn, owed)| turn.is_none() && *owed > 0)
    }

    /// A workflow of the run by name, its chat's or a nested one.
    fn workflow_name(&self, id: &WorkflowId) -> &str {
        self.workflows
            .get(id)
            .or_else(|| self.nested.get(id).map(|(_, name)| name))
            .map_or("", String::as_str)
    }

    /// The turns the run stops as it ends: its own, and those the results
    /// of nested runs started in their chats.
    fn turns_to_stop(&self) -> Vec<TurnId> {
        let mut turns = self.turns.clone();
        turns.extend(
            self.nested_chats
                .values()
                .filter_map(|(turn, _)| *turn)
                .filter(|turn| !self.turns.contains(turn)),
        );
        turns
    }

    /// Whether the server can stop the run's work, asked once.
    async fn can_stop(&mut self, client: &haarness_tui::api::ApiClient) -> Result<bool> {
        if let Some(can_stop) = self.can_stop {
            return Ok(can_stop);
        }
        let can_stop = client
            .info()
            .await?
            .capabilities
            .iter()
            .any(|capability| capability == haarness_protocol::TURN_WORK_STOP_CAPABILITY);
        self.can_stop = Some(can_stop);
        Ok(can_stop)
    }

    /// The run's workflows whose result has not reached the chat, of those
    /// still there to ask about.
    fn untold_workflows(&self) -> Vec<WorkflowId> {
        self.workflows
            .keys()
            .filter(|id| !self.told.contains(&id.to_string()) && !self.deleted.contains(id))
            .copied()
            .collect()
    }

    /// Those of `ids` still going (paused ones too), each named as its run
    /// is. A run that is gone (deleted with `/workflow delete`, the tool's
    /// `delete` or the API) has ended, and is not asked about again.
    async fn workflows_going(
        &mut self,
        client: &haarness_tui::api::ApiClient,
        ids: &[WorkflowId],
    ) -> Result<Vec<WorkflowId>> {
        let mut going = Vec::new();
        for &id in ids {
            let run = match client.workflow_run(id, None).await {
                Ok(run) => run,
                Err(error)
                    if haarness_tui::api::refusal_status(&error)
                        == Some(reqwest::StatusCode::NOT_FOUND) =>
                {
                    self.deleted.insert(id);
                    continue;
                }
                Err(error) => return Err(error),
            };
            if !run.workflow_name.is_empty() {
                self.workflows.insert(id, run.workflow_name.clone());
            }
            if matches!(
                run.status,
                haarness_protocol::WorkflowRunStatus::Running
                    | haarness_protocol::WorkflowRunStatus::Paused
            ) {
                going.push(id);
            }
        }
        Ok(going)
    }

    fn read_item(&mut self, item: &haarness_protocol::Item) {
        // A person's message written into a turn of the run: once the agent
        // reads it (it is marked consumed as the agent is sent it), the rest
        // of that turn answers them. The result of a person's work that
        // comes into a turn of the run is no message of theirs: the agent
        // reads it as the run's, and the turn stays the run's.
        if let Some(turn) = item.turn_id
            && self.owns(Some(turn))
            && let ItemData::UserMessage {
                queued: true,
                synthetic: false,
                ..
            } = &item.data
        {
            self.steers.insert(item.id, turn);
        }
        if let ItemData::QueueConsumed { item_id } = &item.data
            && let Some(turn) = self.steers.remove(item_id)
        {
            self.answering.insert(turn);
        }
        let answering = item
            .turn_id
            .is_some_and(|turn| self.answering.contains(&turn));
        if answering && let ItemData::ToolCall { call_id, .. } = &item.data {
            self.persons_calls.insert(call_id.clone());
        }
        if let Some(turn) = item.turn_id
            && self.begun.insert(turn)
            && let ItemData::UserMessage {
                text,
                synthetic: true,
                ..
            } = &item.data
            && self.delivers_own(text)
        {
            self.turns.push(turn);
        }
        if let ItemData::UserMessage {
            text,
            synthetic: true,
            ..
        } = &item.data
            && let Some(id) = delivered(text)
        {
            self.told.insert(id.to_owned());
        }
        // A `wait` that took a workflow's result, in any turn of the chat:
        // its end reached the chat there, and no message of it follows.
        if let ItemData::ToolResult { name, metadata, .. } = &item.data
            && name == "workflow"
            && metadata["handedOver"] == true
            && let Some(id) = metadata["runID"].as_str()
        {
            self.told.insert(id.to_owned());
        }
        let own = self.owns(item.turn_id) && !answering;
        match &item.data {
            // What the run said is its answer: a note before a call is not.
            ItemData::AssistantMessage { text, note: false } if own => {
                self.said.push(text.clone());
            }
            ItemData::ToolCall {
                call_id,
                name,
                arguments,
                ..
            } if name == "task" => {
                let description = arguments["description"]
                    .as_str()
                    .map(str::trim)
                    .unwrap_or_default();
                self.described
                    .insert(call_id.clone(), description.to_owned());
            }
            ItemData::ToolCall {
                call_id,
                name,
                arguments,
                ..
            } if own && name == "workflow" && arguments["action"] == "start" => {
                let asked = arguments["name"].as_str().unwrap_or_default();
                self.workflow_starts
                    .insert(call_id.clone(), asked.to_owned());
            }
            // Every subagent, in the foreground too: whose its questions are.
            ItemData::TaskLink {
                call_id,
                child_thread_id,
            } if !self.persons_calls.contains(call_id) => {
                self.subagent_read |= self.owns(item.turn_id);
                if let Some(turn) = item.turn_id {
                    let description = self.described.get(call_id).cloned().unwrap_or_default();
                    self.subagents
                        .entry(*child_thread_id)
                        .or_insert((turn, description));
                }
            }
            ItemData::TaskState {
                call_id,
                child_thread_id,
                state,
                ..
            } if !self.persons_calls.contains(call_id) => {
                self.subagent_read |= self.owns(item.turn_id);
                let description = self
                    .described
                    .get(call_id)
                    .filter(|description| !description.is_empty())
                    .cloned()
                    .unwrap_or_else(|| child_thread_id.to_string());
                match state.as_str() {
                    "running" | "background" => {
                        if let Some(turn) = item.turn_id {
                            self.subagents.insert(*child_thread_id, (turn, description));
                        }
                        if state == "background" {
                            self.in_background.insert(call_id.clone());
                        }
                    }
                    "failed"
                        if self.in_background.contains(call_id)
                            && self
                                .subagents
                                .get(child_thread_id)
                                .is_some_and(|(turn, _)| self.turns.contains(turn))
                            && !self.failed.contains(&description) =>
                    {
                        self.failed.push(description);
                    }
                    _ => {}
                }
            }
            ItemData::ToolResult {
                call_id,
                name,
                metadata,
                ..
            } if self.owns_call(item.turn_id, call_id) => {
                // A workflow the turn started: it runs in the background.
                if name == "workflow"
                    && let Some(asked) = self.workflow_starts.get(call_id)
                    && let Some(id) = metadata["runID"]
                        .as_str()
                        .and_then(|id| id.parse().ok())
                        .map(WorkflowId)
                {
                    let asked = asked.clone();
                    self.workflows.entry(id).or_insert(asked);
                }
                // Only `bash` starts a command: the others read or stop any
                // command of the chat, a person's too.
                if name == "bash"
                    && let Some(id) = metadata.pointer("/command/id").and_then(|id| id.as_str())
                {
                    self.commands.insert(id.to_owned());
                }
            }
            _ => {}
        }
    }

    /// Whether a background result's message ends work of the run's own.
    fn delivers_own(&self, text: &str) -> bool {
        let Some(id) = delivered(text) else {
            return false;
        };
        if text.starts_with("<task ") {
            return id
                .parse::<uuid::Uuid>()
                .ok()
                .and_then(|child| self.subagents.get(&ThreadId(child)))
                .is_some_and(|(turn, _)| self.turns.contains(turn));
        }
        if text.starts_with("<workflow ") {
            return self.workflows.keys().any(|run| run.to_string() == id);
        }
        self.commands.contains(id) || self.own_command(id).is_some()
    }

    /// The run's command `id` in the chat itself (a subagent's commands
    /// end with its turn), as last listed.
    fn own_command(&self, id: &str) -> Option<&haarness_protocol::ShellCommandInfo> {
        self.listed.iter().find(|command| {
            command.id == id
                && command.thread_id == self.thread
                && (self.owns_call(Some(command.turn_id), &command.call_id)
                    || self.commands.contains(id))
        })
    }

    /// The run's subagents in the chat itself, as last listed.
    fn own_tasks(&self) -> impl Iterator<Item = &haarness_protocol::BackgroundTaskInfo> {
        self.tasks.iter().filter(|task| {
            task.parent_thread_id == self.thread
                && self.owns_call(Some(task.parent_turn_id), &task.call_id)
        })
    }

    fn own_commands(&self) -> impl Iterator<Item = &haarness_protocol::ShellCommandInfo> {
        self.listed
            .iter()
            .filter(|command| self.own_command(&command.id).is_some())
    }

    /// What the run still has going, named for its record.
    fn left(&self) -> RunLeft {
        let mut left = RunLeft::default();
        if self.owns(self.active) {
            left.held.push("the turn in progress".into());
        }
        // A turn that began after the chat was read: the next look tells
        // whether it is the run's.
        if self.active.is_some_and(|turn| !self.begun.contains(&turn)) {
            left.held.push("a turn that has just begun".into());
        }
        for task in self.own_tasks() {
            left.held.push(format!(
                "subagent \u{201c}{}\u{201d}",
                task.description.trim()
            ));
        }
        for id in &self.running {
            left.held.push(format!(
                "workflow \u{201c}{}\u{201d}",
                self.workflow_name(id)
            ));
        }
        // A workflow a subagent of the run started, ended, whose result is
        // still to come into that subagent's chat, or runs there.
        for (name, _) in self.unsettled_results() {
            left.held
                .push(format!("the result of workflow \u{201c}{name}\u{201d}"));
        }
        // A background workflow that ended and whose result has not
        // reached the chat yet, while the chat is owed something (one the
        // agent waited for handed its result over in that wait, which a
        // server says; from an older one, only the count tells).
        for (id, name) in &self.workflows {
            if self.owed > 0 && !self.running.contains(id) && !self.told.contains(&id.to_string()) {
                left.held
                    .push(format!("the result of workflow \u{201c}{name}\u{201d}"));
            }
        }
        for command in self.own_commands() {
            let line = format!("command \u{201c}{}\u{201d}", command_line(&command.command));
            if command.state.is_live() {
                if command.background && command.stops_at.is_some() {
                    left.timed.push(line);
                }
                // A foreground one belongs to its turn; one with no time
                // limit holds nothing.
            } else if command.delivers_notice && !self.told.contains(&command.id) {
                left.held.push(format!("the end of {line}"));
            }
        }
        left.timed_ended = self
            .own_commands()
            .filter(|command| {
                !command.state.is_live()
                    && (self.timed.contains(&command.id)
                        || command.state == haarness_protocol::ShellCommandState::TimedOut)
            })
            .filter_map(|command| command.ended_at)
            .max();
        left
    }
}

impl RunWork {
    /// What of the run's work is still going and can be stopped, named for
    /// its record: its turn, subagents, workflows and commands.
    fn going(&self) -> Vec<String> {
        let mut going = Vec::new();
        if self.owns(self.active) {
            going.push("the turn in progress".to_owned());
        }
        going.extend(
            self.own_tasks()
                .map(|task| format!("subagent \u{201c}{}\u{201d}", task.description.trim())),
        );
        going.extend(
            self.running
                .iter()
                .map(|id| format!("workflow \u{201c}{}\u{201d}", self.workflow_name(id))),
        );
        going.extend(
            self.unsettled_results()
                .filter(|(_, turn)| turn.is_some())
                .map(|(name, _)| format!("the result of workflow \u{201c}{name}\u{201d}")),
        );
        going.extend(
            self.own_commands()
                .filter(|command| command.state.is_live())
                .map(|command| {
                    format!("command \u{201c}{}\u{201d}", command_line(&command.command))
                }),
        );
        going
    }
}

/// The id a background result's message is about: `<task id="…"`,
/// `<command id="…"`, `<workflow id="…"`.
fn delivered(text: &str) -> Option<&str> {
    let rest = ["<task id=\"", "<command id=\"", "<workflow id=\""]
        .iter()
        .find_map(|tag| text.strip_prefix(tag))?;
    rest.split_once('"').map(|(id, _)| id)
}

/// Stop what the run still has going, telling the chat nothing, and wait
/// (ten seconds at most) until it has stopped: a result already on its way
/// when the stop came may start a turn of the run, which is stopped too, as
/// is a turn that began after the chat was read once a look shows it is the
/// run's. A look that fails ends the wait: what the last one found has been
/// stopped. Answers what was stopped, named for the run's record.
async fn end_run_work(
    client: &haarness_tui::api::ApiClient,
    work: &mut RunWork,
) -> Result<Vec<String>> {
    let mut stopped = Vec::new();
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        let going = work.going();
        // A turn not read yet may be the run's; a nested run's result on
        // its way starts one.
        let unread = work.active.is_some_and(|turn| !work.begun.contains(&turn))
            || work.nested_result_coming();
        if going.is_empty() {
            if !unread || Instant::now() >= until {
                return Ok(stopped);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            if work.look(client).await.is_err() {
                return Ok(stopped);
            }
            continue;
        }
        ensure_run_work_stops(client, work, &going).await?;
        let request = haarness_protocol::StopTurnWorkRequest {
            turns: work.turns_to_stop(),
            workflows: work.running.clone(),
            commands: work
                .own_commands()
                .filter(|command| command.state.is_live())
                .map(|command| command.id.clone())
                .collect(),
            keep_calls: work.persons_calls.iter().cloned().collect(),
        };
        client.stop_turn_work(work.thread, &request).await?;
        for what in going {
            if !stopped.contains(&what) {
                stopped.push(what);
            }
        }
        if Instant::now() >= until {
            return Ok(stopped);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        if work.look(client).await.is_err() {
            return Ok(stopped);
        }
    }
}

/// Stop the run's commands with no time limit that still run, those alone
/// and telling the chat nothing, adding them to `loose`, and wait (ten
/// seconds at most) until they have stopped. Answers whether there were any
/// it had not asked to stop before.
async fn end_loose_commands(
    client: &haarness_tui::api::ApiClient,
    work: &mut RunWork,
    loose: &mut Vec<String>,
) -> Result<bool> {
    let commands = work
        .own_commands()
        .filter(|command| {
            command.state.is_live()
                && command.background
                && command.stops_at.is_none()
                && !work.stopping.contains(&command.id)
        })
        .map(|command| {
            (
                command.id.clone(),
                format!("command \u{201c}{}\u{201d}", command_line(&command.command)),
            )
        })
        .collect::<Vec<_>>();
    if commands.is_empty() {
        return Ok(false);
    }
    let names = commands
        .iter()
        .map(|(_, name)| name.clone())
        .collect::<Vec<_>>();
    ensure_run_work_stops(client, work, &names).await?;
    let request = haarness_protocol::StopTurnWorkRequest {
        commands: commands.iter().map(|(id, _)| id.clone()).collect(),
        ..Default::default()
    };
    client.stop_turn_work(work.thread, &request).await?;
    for (id, name) in commands {
        work.stopping.insert(id);
        if !loose.contains(&name) {
            loose.push(name);
        }
    }
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(200)).await;
        work.look(client).await?;
        if !work
            .own_commands()
            .any(|command| command.state.is_live() && work.stopping.contains(&command.id))
        {
            break;
        }
    }
    Ok(true)
}

/// Fail, naming `going`, when the server is too old to stop a run's work:
/// it is left running.
async fn ensure_run_work_stops(
    client: &haarness_tui::api::ApiClient,
    work: &mut RunWork,
    going: &[String],
) -> Result<()> {
    if !work.can_stop(client).await? {
        anyhow::bail!(
            "The server is older than this haarness and cannot stop a scheduled run's work, so it was left running: {}.",
            going.join(", ")
        );
    }
    Ok(())
}

/// Decline the questions of the run's own turns and subagents (a scheduled
/// run has nobody to answer them); a person's in the chat are theirs. With
/// `look`, the chat is read first when anything in it asks.
async fn decline_run_questions_client(
    client: &haarness_tui::api::ApiClient,
    work: &mut RunWork,
    look: bool,
) -> Result<()> {
    let asked = client
        .pending_questions()
        .await?
        .into_iter()
        .filter(|question| {
            question.thread_id == work.thread || question.root_thread_id == Some(work.thread)
        })
        .collect::<Vec<_>>();
    if asked.is_empty() {
        return Ok(());
    }
    if look {
        work.look(client).await?;
    }
    for question in asked {
        let own = if question.thread_id == work.thread {
            work.owns(question.turn_id.or(work.active))
                && !question
                    .call_id
                    .as_ref()
                    .is_some_and(|call| work.persons_calls.contains(call))
        } else {
            work.owns_chat(client, question.thread_id).await?
        };
        if own {
            client
                .reply_question(
                    &question.question_id,
                    QuestionReply {
                        answer: noninteractive_answer(&question),
                    },
                )
                .await?;
        }
    }
    Ok(())
}

impl RunWork {
    /// Whether `thread`, a chat under the run's, is the run's: a subagent
    /// one of its turns started, or a chat under one.
    async fn owns_chat(
        &mut self,
        client: &haarness_tui::api::ApiClient,
        mut thread: ThreadId,
    ) -> Result<bool> {
        // Subagents nest a few levels at most.
        for _ in 0..32 {
            if let Some((turn, _)) = self.subagents.get(&thread) {
                return Ok(self.turns.contains(turn));
            }
            let parent = match self.parents.get(&thread) {
                Some(parent) => *parent,
                None => {
                    let parent = client.thread(thread).await?.parent_id;
                    self.parents.insert(thread, parent);
                    parent
                }
            };
            match parent {
                Some(parent) if parent != self.thread => thread = parent,
                _ => return Ok(false),
            }
        }
        Ok(false)
    }
}

/// How long a scheduled run waits, after its first turn, for what that turn
/// left in the background and for the turns their ends start.
const SCHEDULE_BACKGROUND_LIMIT: Duration = Duration::from_secs(30 * 60);

/// [`SCHEDULE_BACKGROUND_LIMIT`], or, with the test provider on, the
/// milliseconds `HAARNESS_SCHEDULE_BACKGROUND_LIMIT_MS` gives, so the
/// end-to-end scripts can reach it.
fn schedule_background_limit() -> Duration {
    schedule_background_limit_from(
        std::env::var_os("HAARNESS_TEST_PROVIDER").is_some(),
        std::env::var("HAARNESS_SCHEDULE_BACKGROUND_LIMIT_MS")
            .ok()
            .as_deref(),
    )
}

fn schedule_background_limit_from(testing: bool, value: Option<&str>) -> Duration {
    test_milliseconds(testing, value).unwrap_or(SCHEDULE_BACKGROUND_LIMIT)
}

/// The longest a scheduled run lasts, from its start: past it, whatever of
/// the run is still going is stopped, commands with a time limit included.
const SCHEDULE_RUN_CEILING: Duration = Duration::from_secs(12 * 60 * 60);

/// [`SCHEDULE_RUN_CEILING`], or, with the test provider on, the
/// milliseconds `HAARNESS_SCHEDULE_CEILING_MS` gives.
fn schedule_run_ceiling() -> Duration {
    test_milliseconds(
        std::env::var_os("HAARNESS_TEST_PROVIDER").is_some(),
        std::env::var("HAARNESS_SCHEDULE_CEILING_MS")
            .ok()
            .as_deref(),
    )
    .unwrap_or(SCHEDULE_RUN_CEILING)
}

/// A positive number of milliseconds, read only while testing.
fn test_milliseconds(testing: bool, value: Option<&str>) -> Option<Duration> {
    value
        .filter(|_| testing)
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|milliseconds| *milliseconds > 0)
        .map(Duration::from_millis)
}

/// A command's first line, short enough for a run's record.
fn command_line(command: &str) -> String {
    let line = command.lines().next().unwrap_or_default().trim();
    if line.chars().count() > 60 {
        format!("{}…", line.chars().take(59).collect::<String>().trim_end())
    } else {
        line.to_owned()
    }
}

/// The limit a scheduled run's wait reached, with its length.
#[derive(Debug, Clone, Copy)]
enum RunCut {
    /// The time its background work has.
    Limit(Duration),
    /// The longest the run lasts.
    Ceiling(Duration),
}

impl RunCut {
    /// The line for the run's record, naming what was `stopped`.
    fn line(self, stopped: &[String]) -> String {
        match self {
            Self::Limit(limit) => format!(
                "Background work was still going after {} and was stopped: {}.",
                wait_length(limit),
                stopped.join(", ")
            ),
            Self::Ceiling(ceiling) => format!(
                "The run was stopped after {}, the longest a scheduled run may last: {}.",
                wait_length(ceiling),
                stopped.join(", ")
            ),
        }
    }
}

/// How a scheduled run ended once nothing it started is left going: failed
/// when its wait stopped work at a limit (`cut` says so), when its last
/// turn failed or was stopped, or when a subagent it ran in the background
/// failed (as `haarness run --wait-background` fails); otherwise a success.
/// The error is a line for the run's record.
fn schedule_outcome(
    cut: Option<&str>,
    last: Option<&haarness_protocol::Turn>,
    failed: &[String],
) -> Result<(), String> {
    if let Some(cut) = cut {
        return Err(cut.to_owned());
    }
    if let Some(turn) =
        last.filter(|turn| matches!(turn.status, TurnStatus::Failed | TurnStatus::Interrupted))
    {
        return Err(turn
            .error
            .clone()
            .filter(|error| !error.trim().is_empty())
            .unwrap_or_else(|| {
                if turn.status == TurnStatus::Interrupted {
                    "The run's last turn was stopped.".into()
                } else {
                    "The run's last turn failed.".into()
                }
            }));
    }
    let quoted = failed
        .iter()
        .map(|description| format!("\u{201c}{description}\u{201d}"))
        .collect::<Vec<_>>();
    match quoted.as_slice() {
        [] => Ok(()),
        [one] => Err(format!("The background subagent {one} failed.")),
        many => Err(format!(
            "The background subagents {} failed.",
            many.join(", ")
        )),
    }
}

/// A wait's length in words: whole hours as hours, whole minutes as
/// minutes, anything else in seconds.
fn wait_length(limit: Duration) -> String {
    let plural = |count: &str| if count == "1" { "" } else { "s" };
    if limit >= Duration::from_secs(3600) && limit.as_millis().is_multiple_of(3_600_000) {
        let hours = (limit.as_secs() / 3600).to_string();
        format!("{hours} hour{}", plural(&hours))
    } else if limit >= Duration::from_secs(60) && limit.as_millis().is_multiple_of(60_000) {
        let minutes = (limit.as_secs() / 60).to_string();
        format!("{minutes} minute{}", plural(&minutes))
    } else {
        let seconds = format!("{:.1}", limit.as_secs_f64());
        let seconds = seconds.strip_suffix(".0").unwrap_or(&seconds);
        format!("{seconds} second{}", plural(seconds))
    }
}

/// A run's status line, then its result (text as is, other values as JSON)
/// or error; `--json` prints the whole record.
fn print_workflow_run(run: &WorkflowRun, json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(run)?);
        return Ok(());
    }
    let phase = run
        .phase
        .as_deref()
        .filter(|_| run.status == haarness_protocol::WorkflowRunStatus::Running)
        .map(|phase| format!(", phase {phase}"))
        .unwrap_or_default();
    println!(
        "{} {} (run {}{phase})",
        run.workflow_name,
        workflow_status(run.status),
        run.id
    );
    match &run.result {
        Some(serde_json::Value::String(text)) => println!("{text}"),
        Some(value) => println!("{}", serde_json::to_string_pretty(value)?),
        None => {}
    }
    if let Some(error) = &run.error {
        println!("Error: {error}");
    }
    Ok(())
}

fn workflow_status(status: haarness_protocol::WorkflowRunStatus) -> &'static str {
    use haarness_protocol::WorkflowRunStatus;
    match status {
        WorkflowRunStatus::Running => "running",
        WorkflowRunStatus::Completed => "completed",
        WorkflowRunStatus::Failed => "failed",
        WorkflowRunStatus::Cancelled => "cancelled",
        WorkflowRunStatus::Paused => "paused",
        WorkflowRunStatus::Interrupted => "interrupted",
    }
}

/// Re-submit loop prompts: each completed turn on a looped thread schedules
/// the next submission after the loop interval; expired loops clear. Armed
/// timers dedup so a boot re-arm and a live finish never double-fire.
fn spawn_loop_driver(runtime: Arc<AgentRuntime>) {
    tokio::spawn(async move {
        let armed: Arc<parking_lot::Mutex<std::collections::HashSet<String>>> =
            Arc::new(parking_lot::Mutex::new(std::collections::HashSet::new()));
        // Boot re-arm for threads that already loop.
        if let Ok(threads) = runtime.list_threads(false).await {
            for thread in threads {
                arm_loop(&runtime, thread.id, &armed).await;
            }
        }
        let subscription = runtime.events().subscribe(None);
        let mut receiver = subscription.receiver;
        loop {
            match receiver.recv().await {
                Ok(event) => {
                    if event.event_type == "turn.finished" {
                        if let Some(thread_id) = event.thread_id {
                            arm_loop(&runtime, thread_id, &armed).await;
                        }
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });
}

async fn arm_loop(
    runtime: &Arc<AgentRuntime>,
    thread_id: haarness_protocol::ThreadId,
    armed: &Arc<parking_lot::Mutex<std::collections::HashSet<String>>>,
) {
    let Ok((_, Some(config))) = runtime.thread_extras(thread_id).await else {
        return;
    };
    if config.expires_at < chrono::Utc::now() {
        let _ = runtime.set_loop(thread_id, None).await;
        tracing::info!(thread = %thread_id, "loop expired");
        return;
    }
    if !armed.lock().insert(thread_id.to_string()) {
        return;
    }
    let runtime = runtime.clone();
    let armed = armed.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(config.interval_seconds)).await;
        armed.lock().remove(&thread_id.to_string());
        // Re-check: the loop may have been stopped while we slept.
        let Ok((_, Some(config))) = runtime.thread_extras(thread_id).await else {
            return;
        };
        if config.expires_at < chrono::Utc::now() {
            let _ = runtime.set_loop(thread_id, None).await;
            return;
        }
        let request = StartTurnRequest {
            request_id: RequestId::new(),
            text: config.prompt,
            attachments: vec![],
            resources: Vec::new(),
            synthetic: false,
            auto_approve: false,
            agent: None,
            provider: None,
            model: None,
            // A loop prompt is not anyone's new choice of effort.
            reasoning_effort: runtime.chat_reasoning_effort(thread_id).await,
            tools: None,
            command: None,
            ..Default::default()
        };
        match runtime.start_turn(thread_id, request).await {
            Ok(_) => tracing::info!(thread = %thread_id, "loop prompt submitted"),
            Err(error) => tracing::debug!(thread = %thread_id, %error, "loop submit skipped"),
        }
    });
}

async fn interactive(
    paths: &Paths,
    workspace: PathBuf,
    trust: bool,
    mut approvals: haarness_tui::ApprovalLaunch,
    thread: Option<Uuid>,
    continue_last: bool,
) -> Result<()> {
    require_terminal()?;
    let manager = paths.workspace_manager()?;
    let mut active_paths = paths.clone();
    let mut active_workspace = workspace;
    let mut initial_thread = thread;
    let mut resume = continue_last;
    loop {
        let discovery = ensure_workspace_server(&active_paths, &active_workspace, trust).await?;
        let selected = haarness_tui::run_with_thread_and_resolver_switching(
            &discovery.url,
            &discovery.token,
            initial_thread,
            resume,
            runtime_endpoint_resolver(&active_paths, &active_workspace),
            workspace_server_restarter(&active_paths, &active_workspace, trust),
            approvals,
        )
        .await?;
        let Some(path) = selected else {
            return Ok(());
        };
        let workspace = manager.register_local(&path)?;
        active_paths = paths.scoped(&workspace.id, false)?;
        active_workspace = PathBuf::from(workspace.path);
        // An explicit session belongs to the workspace it was supplied for;
        // switching restores the target's own most-recent root instead, and
        // `--auto` was said of the chat this command opened, not that one.
        initial_thread = None;
        resume = true;
        approvals.mode = None;
    }
}
/// `haarness serve` listens here unless `--port` says otherwise.
const DEFAULT_SERVE_PORT: u16 = 4096;

/// The port of an `http://host:port` server URL.
fn url_port(url: &str) -> Option<u16> {
    url.trim_end_matches('/').rsplit_once(':')?.1.parse().ok()
}

async fn serve_command(
    paths: &Paths,
    workspace: PathBuf,
    trust: bool,
    yolo: bool,
    args: ServeArgs,
) -> Result<()> {
    if args.stop {
        if paths.workspace_id.is_none() {
            println!("No Haarness server is running for {}.", workspace.display());
            return Ok(());
        }
        stop_workspace_server(paths, &workspace).await?;
        return Ok(());
    }
    let token = args.token.filter(|token| !token.trim().is_empty());
    let access = if let Some(password) = args
        .authentication
        .password
        .filter(|value| !value.is_empty())
    {
        let username = args
            .authentication
            .username
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| "haarness".into());
        let _ = haarness_tui::api::ServerAuth::basic(&username, &password)?;
        haarness_server::auth::ServerAccess::Password {
            username: username.trim().into(),
            password,
        }
    } else if args.anonymous || token.is_none() {
        haarness_server::auth::ServerAccess::Open
    } else {
        haarness_server::auth::ServerAccess::Private
    };
    let port = args.port.unwrap_or(DEFAULT_SERVE_PORT);
    check_network_access(args.host, port, &access, args.anonymous)?;
    if args.daemon && !args.background_child {
        let discovery = ensure_workspace_server_at(
            paths,
            &workspace,
            trust,
            yolo,
            args.host,
            args.port,
            token.unwrap_or_else(random_token),
            Some(access),
            BusyServer::Refuse,
        )
        .await?;
        println!(
            "Haarness server {} is running at {} for {}",
            discovery.pid,
            discovery.url,
            workspace.display()
        );
        if let Some(requested) = args.port.filter(|port| *port != 0)
            && url_port(&discovery.url).is_some_and(|port| port != requested)
        {
            println!(
                "This folder already had a server on another port, so it was reused instead of starting one on {requested}. Run `haarness serve --stop` first to move it."
            );
        }
        return Ok(());
    }
    let token = token.unwrap_or_else(random_token);
    // A running server is named before the lease it holds is tried, which
    // could only say that one is "running or starting".
    let live = inspect_workspace_server(paths, &workspace).await?;
    let lease = match &live {
        Some(_) => None,
        None => try_server_lease(paths)?,
    };
    let Some(_server_lease) = lease else {
        if args.background_child {
            // Its launcher finds the server that won, and reports that one.
            if let Some(live) = live {
                let discovery = live.discovery;
                anyhow::bail!(
                    "Haarness server {} is already running at {} for {}",
                    discovery.pid,
                    discovery.url,
                    workspace.display()
                );
            }
            anyhow::bail!(
                "Another Haarness server is starting for this project. Wait a moment, or stop it with `haarness serve --stop`."
            );
        }
        return serve_through(
            paths, workspace, trust, yolo, args.host, args.port, &token, &access,
        )
        .await;
    };
    // The lease says the folder's previous server is gone. Commands it
    // started and a crash or `kill -9` left running (a dev server holding its
    // port, a `sleep`) stop now; this server then records its own.
    // Dropped before the lease: a server that stops gives its record up
    // before it lets go of the folder, so what it is still stopping is left
    // to it.
    let (stopped, _recording) = haarness_core::process_groups::take_over(
        paths.server_lock.with_file_name("process-groups"),
    );
    if stopped > 0 {
        tracing::info!(stopped, "stopped commands the previous server left running");
    }
    let (listener, took_free_port) =
        bind_serve_listener(args.host, args.port, DEFAULT_SERVE_PORT).await?;
    if took_free_port && !args.background_child {
        eprintln!(
            "haarness: port {DEFAULT_SERVE_PORT} on {} is in use, so this server took a free port.",
            args.host
        );
    }
    // No one answers git's questions on a server's terminal.
    plugins::serve_unattended();
    let (listener, state, hot_reload) =
        application_at(paths, &workspace, trust, yolo, listener, true).await?;
    let address = listener.local_addr()?;
    let upstream_address = if address.ip().is_unspecified() {
        SocketAddr::new(
            if address.is_ipv6() {
                std::net::Ipv6Addr::LOCALHOST.into()
            } else {
                Ipv4Addr::LOCALHOST.into()
            },
            address.port(),
        )
    } else {
        address
    };
    // The chat home runs with project configuration off, which concerns the
    // chat home alone: the projects it starts for Cloud have it on, as
    // Desktop opens them.
    let chat_home = paths.workspace_id.as_deref().is_some_and(|id| {
        paths
            .workspace_manager()
            .and_then(|manager| Ok(manager.get(id)?))
            .is_ok_and(|registered| registered.chat_home)
    });
    let host = Arc::new(remote::Host {
        paths: paths.clone(),
        workspace: workspace.clone(),
        url: format!("http://{upstream_address}"),
        token: token.clone(),
        trust: trust || chat_home,
        locks: tokio::sync::Mutex::new(std::collections::HashMap::new()),
    });
    let access_fingerprint = Some(access.fingerprint(&token));
    let handle =
        haarness_server::api::serve_with_access(listener, &token, state, Some(host), access)
            .await?;
    // Stopping, MCP starts still on their way stop too, and requests
    // waiting for them answer, so the server's own stop is not held up.
    let mcp = hot_reload.mcp.clone();
    let stopping = handle.shutdown_signal();
    tokio::spawn(async move {
        stopping.cancelled().await;
        mcp.close();
    });
    // Installs that follow new versions, and Git plugin marketplaces that
    // follow their repository, kept current in the background.
    auto_update::spawn(hot_reload.management.clone(), handle.shutdown_signal());
    tokio::spawn(hot_reload.run(handle.shutdown_signal()));
    write_runtime(
        paths,
        &RuntimeDiscovery {
            url: format!("http://{}", handle.address),
            token,
            pid: std::process::id(),
            workspace: Some(workspace.display().to_string()),
            executable_fingerprint: Some(current_executable_fingerprint()?),
            release_build: release_build().map(str::to_owned),
            access_fingerprint,
            trace_endpoint: otel::configured_endpoint(),
            system_config_dir: crate::layout::system_config_dir()
                .map(|dir| dir.display().to_string()),
            started: haarness_core::process_groups::process_start(std::process::id()),
        },
    )?;
    // Listening: what goes wrong from here is not a failure to start.
    if let Some(log) = START_LOG.get() {
        log.close();
    }
    if !args.background_child {
        println!("Haarness server listening on http://{}", handle.address);
    }
    let shutdown = handle.shutdown_signal();
    wait_for_shutdown(shutdown.clone()).await?;
    shutdown.cancel();
    let result = handle.wait().await;
    remove_runtime_if_owner(paths, std::process::id());
    result?;
    Ok(())
}

/// `serve` for a folder whose server already runs: the one the TUI or
/// Desktop started in the background, or another `serve`. That server owns
/// the folder's store, chats, terminals and schedules, and a second owner
/// would race it for them, so this command listens where it was asked to,
/// with its own credentials, and hands every request to that server. Stopping
/// it closes only this address: the TUI, Desktop and their work keep the
/// server, which keeps its runtime record.
#[allow(clippy::too_many_arguments)]
async fn serve_through(
    paths: &Paths,
    workspace: PathBuf,
    trust: bool,
    yolo: bool,
    host: IpAddr,
    port: Option<u16>,
    token: &str,
    access: &haarness_server::auth::ServerAccess,
) -> Result<()> {
    if yolo {
        let running = match inspect_workspace_server(paths, &workspace).await? {
            Some(live) => format!(
                "Haarness server {} is already running at {}",
                live.discovery.pid, live.discovery.url
            ),
            None => "Another Haarness server is starting".to_owned(),
        };
        anyhow::bail!(
            "{running} for {}, and --yolo cannot change how it approves requests. Stop it with `haarness --workspace '{}' serve --stop`, then start `haarness serve --yolo` again.",
            workspace.display(),
            workspace.display()
        );
    }
    // The TUI's own check: an idle server of another build or setting is
    // replaced, a busy one used as it is (or refused, if it cannot be).
    let discovery = ensure_workspace_server(paths, &workspace, trust).await?;
    let (listener, took_free_port) = bind_serve_listener(host, port, DEFAULT_SERVE_PORT).await?;
    let upstream = Arc::new(FrontUpstream {
        expected: comparable_workspace(&workspace),
        paths: paths.clone(),
        workspace: workspace.clone(),
        trust,
        running: parking_lot::Mutex::default(),
    });
    let front = haarness_server::front::serve(listener, token, access, upstream)?;
    if took_free_port {
        eprintln!(
            "haarness: port {DEFAULT_SERVE_PORT} on {host} is in use, so this server took a free port."
        );
    }
    eprintln!(
        "haarness: Haarness server {} already runs {}; this address serves it too, and stopping this command leaves that server running.",
        discovery.pid,
        workspace.display()
    );
    println!("Haarness server listening on http://{}", front.address);
    let shutdown = front.shutdown_signal();
    wait_for_shutdown(shutdown.clone()).await?;
    shutdown.cancel();
    front.wait().await
}

/// The folder's server for [`serve_through`]: the one its runtime record
/// names (a replacement included), else the one a client would start.
struct FrontUpstream {
    paths: Paths,
    workspace: PathBuf,
    expected: PathBuf,
    trust: bool,
    /// The process (pid and start) last found to be the record's server, and
    /// when: see [`Self::ended`].
    running: parking_lot::Mutex<Option<(u32, Option<String>, Instant)>>,
}

/// How long [`FrontUpstream`] takes a process for the server it was found to
/// be, while the process runs.
const FRONT_RECHECK: Duration = Duration::from_secs(30);

impl FrontUpstream {
    /// Whether the server `record` names has ended. Asked for every request,
    /// so what its process is (a `ps` on macOS) is read again only once the
    /// record changes or [`FRONT_RECHECK`] has passed; in between only whether
    /// it runs, which the kernel says at once.
    fn ended(&self, record: &RuntimeDiscovery) -> bool {
        if haarness_core::process_groups::process_ended(record.pid) {
            return true;
        }
        let mut running = self.running.lock();
        if running.as_ref().is_some_and(|(pid, started, at)| {
            *pid == record.pid && *started == record.started && at.elapsed() < FRONT_RECHECK
        }) {
            return false;
        }
        let ended = record.recorded_process(rendezvous::written_at(&self.paths.runtime))
            == RecordedProcess::Other;
        *running = (!ended).then(|| (record.pid, record.started.clone(), Instant::now()));
        ended
    }
}

fn front_target(discovery: RuntimeDiscovery) -> haarness_server::remote::WorkspaceTarget {
    haarness_server::remote::WorkspaceTarget {
        url: discovery.url,
        token: discovery.token,
    }
}

#[async_trait::async_trait]
impl haarness_server::front::Upstream for FrontUpstream {
    async fn current(&self) -> Result<haarness_server::remote::WorkspaceTarget> {
        // Read for every request, which costs less than asking the server:
        // the record follows a server that replaced this one. One left by a
        // server that ended is not followed: its port may be another
        // program's now, and is not sent the token.
        match read_runtime(&self.paths) {
            Ok(discovery)
                if discovery.workspace.as_deref().is_some_and(|actual| {
                    comparable_workspace(Path::new(actual)) == self.expected
                }) && !self.ended(&discovery) =>
            {
                Ok(front_target(discovery))
            }
            _ => ensure_workspace_server(&self.paths, &self.workspace, self.trust)
                .await
                .map(front_target),
        }
    }

    async fn recover(
        &self,
        _unreachable: &haarness_server::remote::WorkspaceTarget,
    ) -> Result<haarness_server::remote::WorkspaceTarget> {
        ensure_workspace_server(&self.paths, &self.workspace, self.trust)
            .await
            .map(front_target)
    }
}

/// A scheduled run's chat title: the schedule and when it ran, in local time
/// as people read it (`Schedule: Nightly audit · Oct 11, 01:31`).
fn schedule_run_title<Tz: chrono::TimeZone>(name: &str, at: chrono::DateTime<Tz>) -> String
where
    Tz::Offset: std::fmt::Display,
{
    format!("Schedule: {name} · {}", at.format("%b %-d, %H:%M"))
}

/// A network listener without a password or token serves anyone who can
/// reach it, so it takes an explicit `--anonymous`.
fn check_network_access(
    host: IpAddr,
    port: u16,
    access: &haarness_server::auth::ServerAccess,
    anonymous: bool,
) -> Result<()> {
    if !host.is_loopback()
        && matches!(access, haarness_server::auth::ServerAccess::Open)
        && !anonymous
    {
        anyhow::bail!(
            "Refusing to listen on {host} without a password: anyone who can reach port {port} could run commands as you. Set HAARNESS_SERVER_PASSWORD (or --password), or pass --anonymous to accept unauthenticated access."
        );
    }
    Ok(())
}

async fn attach_command(
    paths: &Paths,
    workspace: &Path,
    args: AttachArgs,
    open_in: Option<haarness_protocol::ApprovalMode>,
    thread: Option<Uuid>,
    continue_last: bool,
) -> Result<()> {
    if args.fork && thread.is_none() && !continue_last {
        anyhow::bail!("--fork requires --session/--thread or --continue");
    }
    require_terminal()?;
    let (server, token) =
        attached_endpoint(paths, &args.url, args.token, args.authentication).await?;
    haarness_tui::run_attached_with_auth(&server, token, thread, continue_last, args.fork, open_in)
        .await?;
    // Keep the local workspace argument meaningful for diagnostics and parity
    // with the other entrypoints; execution itself belongs to server /v1/info.
    tracing::debug!(workspace = %workspace.display(), server = %server, "attached TUI exited");
    Ok(())
}

/// How long `serve --stop` waits for a server that is starting to listen, so
/// as to stop it then.
const STARTING_SERVER_WAIT: Duration = Duration::from_secs(10);

/// Stop the discovered workspace owner. A reachable server gets its normal
/// authenticated drain. Explicit `serve --stop` also recovers the narrower
/// failure mode where discovery and the workspace lease still belong to a
/// Haarness process whose listener has already disappeared.
async fn stop_workspace_server(paths: &Paths, workspace: &Path) -> Result<()> {
    stop_workspace_server_with(
        paths,
        workspace,
        STARTING_SERVER_WAIT,
        RuntimeDiscovery::recorded_process,
    )
    .await
}

/// [`stop_workspace_server`], waiting up to `wait` for a server that is
/// starting, and telling what the process a record names is with `identify`.
async fn stop_workspace_server_with(
    paths: &Paths,
    workspace: &Path,
    wait: Duration,
    identify: impl Fn(&RuntimeDiscovery, Option<std::time::SystemTime>) -> RecordedProcess,
) -> Result<()> {
    let deadline = Instant::now() + wait;
    let mut waiting = false;
    loop {
        let discovery = match read_runtime(paths) {
            Ok(discovery) => discovery,
            Err(error)
                if error
                    .downcast_ref::<io::Error>()
                    .is_some_and(|error| error.kind() == io::ErrorKind::NotFound) =>
            {
                println!("No Haarness server is running for {}.", workspace.display());
                return Ok(());
            }
            Err(error) => return Err(error).context("cannot read stale runtime discovery"),
        };
        let written = rendezvous::written_at(&paths.runtime);
        // One that ended is not asked: see `inspect_workspace_server`.
        if identify(&discovery, written) != RecordedProcess::Other
            && let Some(live) = inspect_discovered_server(discovery.clone(), workspace).await?
        {
            return stop_answering_server(paths, workspace, &live.discovery).await;
        }
        if discovery.workspace.as_deref().is_some_and(|actual| {
            comparable_workspace(Path::new(actual)) != comparable_workspace(workspace)
        }) {
            anyhow::bail!(
                "runtime discovery belongs to a different workspace; refusing to stop process {}",
                discovery.pid
            );
        }

        let lease = fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&paths.server_lock)
            .with_context(|| format!("cannot open {}", paths.server_lock.display()))?;
        match lease.try_lock_exclusive() {
            Ok(()) => {
                // No process owns the workspace lease: discovery is only stale
                // metadata, so never signal a potentially reused PID.
                remove_runtime_if_owner(paths, discovery.pid);
                println!(
                    "Removed stale Haarness discovery for {}.",
                    workspace.display()
                );
                return Ok(());
            }
            Err(error) if lock_busy(&error) => {}
            Err(error) => {
                return Err(error).context("cannot inspect the Haarness workspace lease");
            }
        }
        // A server that was starting may have recorded itself while the
        // record read above was asked: that one is asked in turn.
        if read_runtime(paths).ok().is_none_or(|now| {
            now.pid != discovery.pid || now.url != discovery.url || now.started != discovery.started
        }) {
            continue;
        }

        let found = identify(&discovery, written);
        if found == RecordedProcess::Server {
            return match terminate_unreachable_server(discovery.pid, || {
                identify(&discovery, written)
            })
            .await?
            {
                Terminated::Ended => {
                    remove_runtime_if_owner(paths, discovery.pid);
                    println!("Stopped unresponsive Haarness server {}.", discovery.pid);
                    Ok(())
                }
                Terminated::Unconfirmed => Err(unconfirmed_server(discovery.pid, workspace)),
            };
        }
        // The process discovery names is not that server any more (or cannot
        // be told), and the lease's holder has not recorded itself yet: a
        // server that is starting. It is stopped once it listens.
        if Instant::now() < deadline {
            if !waiting {
                waiting = true;
                eprintln!(
                    "Waiting up to {} seconds for the Haarness server that is starting for {}…",
                    wait.as_secs(),
                    workspace.display()
                );
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        }
        if found == RecordedProcess::Other {
            anyhow::bail!(
                "Haarness server {} has ended, and the new server for {} is still not listening after {} seconds, so nothing was stopped. Its log may say why: `haarness logs --tail 50`.",
                discovery.pid,
                workspace.display(),
                wait.as_secs()
            );
        }
        return Err(unconfirmed_server(discovery.pid, workspace));
    }
}

/// Server `pid` does not answer, and whether that process is still it
/// cannot be told: nothing was stopped, and the person can look.
fn unconfirmed_server(pid: u32, workspace: &Path) -> anyhow::Error {
    let remedy = if cfg!(windows) {
        "end it in Task Manager".to_owned()
    } else {
        format!("end it with `kill {pid}`")
    };
    anyhow::anyhow!(
        "Haarness server {pid} for {} does not answer, and Haarness cannot confirm that process {pid} is still that server, so nothing was stopped. If it is Haarness, {remedy}.",
        workspace.display()
    )
}

/// Ask the server `discovery` names, which answers, to stop, and wait for it.
async fn stop_answering_server(
    paths: &Paths,
    workspace: &Path,
    discovery: &RuntimeDiscovery,
) -> Result<()> {
    haarness_tui::api::ApiClient::new(&discovery.url, &discovery.token)?
        .shutdown_server()
        .await?;
    for _ in 0..100 {
        if inspect_workspace_server(paths, workspace).await?.is_none() {
            // The listener closes just before the server process finishes
            // its final drain and drops the workspace lease.
            tokio::time::sleep(Duration::from_millis(100)).await;
            println!("Stopped Haarness server {}.", discovery.pid);
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    anyhow::bail!("server {} did not stop within 5 seconds", discovery.pid);
}

/// How [`terminate_unreachable_server`] left the server.
#[cfg_attr(not(unix), allow(dead_code))] // never reached there
enum Terminated {
    /// It exited, or its pid is another program's now.
    Ended,
    /// It runs on, and whether it is still the server cannot be told.
    Unconfirmed,
}

/// End server `pid`, which holds its folder's lease but does not answer:
/// SIGTERM, then SIGKILL after 5 seconds. The caller has found that `pid` is
/// still that server; `now` asks again after SIGTERM and SIGKILL, since a
/// pid given to another program meanwhile reads as alive.
#[cfg(unix)]
async fn terminate_unreachable_server(
    pid: u32,
    now: impl Fn() -> RecordedProcess,
) -> Result<Terminated> {
    use nix::{
        errno::Errno,
        sys::signal::{Signal, kill},
        unistd::Pid,
    };

    let raw = i32::try_from(pid).context("server PID exceeds the platform process-id range")?;
    let target = Pid::from_raw(raw);
    let alive = || !matches!(kill(target, None), Err(Errno::ESRCH));
    match kill(target, Signal::SIGTERM) {
        Ok(()) | Err(Errno::ESRCH) => {}
        Err(error) => anyhow::bail!("cannot terminate unresponsive server {pid}: {error}"),
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while alive() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    if alive() {
        match now() {
            RecordedProcess::Server => {}
            RecordedProcess::Other => return Ok(Terminated::Ended),
            RecordedProcess::Unknown => return Ok(Terminated::Unconfirmed),
        }
        kill(target, Signal::SIGKILL)
            .with_context(|| format!("cannot kill unresponsive server {pid}"))?;
        let deadline = Instant::now() + Duration::from_secs(2);
        while alive() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    if alive() {
        match now() {
            RecordedProcess::Server => {
                anyhow::bail!("unresponsive server {pid} did not exit after SIGKILL")
            }
            RecordedProcess::Other => {}
            RecordedProcess::Unknown => return Ok(Terminated::Unconfirmed),
        }
    }
    Ok(Terminated::Ended)
}

/// Never reached: nothing here is taken for a recorded server
/// ([`RuntimeDiscovery::recorded_process`]).
#[cfg(not(unix))]
#[allow(clippy::unused_async)] // awaited like the Unix one
async fn terminate_unreachable_server(
    pid: u32,
    _now: impl Fn() -> RecordedProcess,
) -> Result<Terminated> {
    anyhow::bail!(
        "Haarness server {pid} owns the workspace lease but is unreachable; stop that process with the platform task manager"
    )
}
async fn tui_command(
    paths: &Paths,
    workspace: &Path,
    trust: bool,
    mut approvals: haarness_tui::ApprovalLaunch,
    args: TuiArgs,
    thread: Option<Uuid>,
    continue_last: bool,
) -> Result<()> {
    if args.fork && thread.is_none() && !continue_last {
        anyhow::bail!("--fork requires --session/--thread or --continue");
    }
    require_terminal()?;
    if let Some(server) = args.connect {
        let (server, token) =
            attached_endpoint(paths, &server, args.token, args.authentication).await?;
        return haarness_tui::run_attached_with_auth(
            &server,
            token,
            thread,
            continue_last,
            args.fork,
            approvals.mode,
        )
        .await;
    }
    let manager = paths.workspace_manager()?;
    let mut active_paths = paths.clone();
    let mut active_workspace = workspace.to_path_buf();
    let mut initial_thread = thread;
    let mut resume = continue_last;
    let mut fork = args.fork;
    loop {
        let discovery = ensure_workspace_server(&active_paths, &active_workspace, trust).await?;
        let selected = haarness_tui::run_with_thread_and_resolver_fork_switching(
            &discovery.url,
            &discovery.token,
            initial_thread,
            resume,
            fork,
            runtime_endpoint_resolver(&active_paths, &active_workspace),
            workspace_server_restarter(&active_paths, &active_workspace, trust),
            approvals,
        )
        .await?;
        let Some(path) = selected else {
            return Ok(());
        };
        let workspace = manager.register_local(&path)?;
        active_paths = paths.scoped(&workspace.id, false)?;
        active_workspace = PathBuf::from(workspace.path);
        initial_thread = None;
        resume = true;
        fork = false;
        approvals.mode = None;
    }
}
/// Whether reading stdin would return immediately (data waiting, or the
/// writer already closed it).
#[cfg(unix)]
fn stdin_ready_now() -> bool {
    use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
    use std::os::fd::AsFd as _;
    let stdin = io::stdin();
    let mut fds = [PollFd::new(stdin.as_fd(), PollFlags::POLLIN)];
    match poll(&mut fds, PollTimeout::ZERO) {
        Ok(0) => false,
        Ok(_) => fds[0].revents().is_some_and(|flags| {
            flags.intersects(PollFlags::POLLIN | PollFlags::POLLHUP | PollFlags::POLLERR)
        }),
        Err(_) => true,
    }
}

#[cfg(windows)]
fn stdin_ready_now() -> bool {
    haarness_opentui::stdin_ready_now()
}

async fn run_command(
    paths: &Paths,
    workspace: PathBuf,
    trust: bool,
    approvals: haarness_tui::ApprovalLaunch,
    requested_thread: Option<Uuid>,
    continue_last: bool,
    args: RunArgs,
) -> Result<()> {
    let yolo = approvals.yolo;
    let json_output = args.format == RunFormat::Json;
    let mut chat = None;
    // Boxed: the run's future is too large for the stack.
    let result = Box::pin(async {
        let show_thinking = args.show_thinking();
        let positional = args.prompt.join(" ");
        let mut prompt = positional.clone();
        // Piped context augments the prompt, but an idle pipe (a spawner that
        // never closes stdin) must not hold a prompted run hostage: with a prompt
        // on the command line, only stdin that already has data or EOF is read.
        if !io::stdin().is_terminal() && (args.prompt.is_empty() || stdin_ready_now()) {
            let mut stdin = String::new();
            io::stdin().read_to_string(&mut stdin)?;
            if !stdin.is_empty() {
                if !args.prompt.is_empty() {
                    prompt.push('\n');
                }
                // Piped context augments positional
                // instructions instead of being silently discarded.
                prompt.push_str(&stdin);
            }
        }
        prompt = prompt.trim().to_owned();
        if prompt.is_empty() && args.command.is_none() && args.workflow.is_none() {
            anyhow::bail!("a prompt argument, --command, --workflow, or piped stdin is required");
        }
        if args.background_timeout_ms == Some(0) {
            anyhow::bail!("--background-timeout-ms must be a positive integer");
        }
        let attachments = run_attachments(&args.files)?;
        if args.workflow.is_some() && !attachments.is_empty() {
            anyhow::bail!(
                "--file cannot be combined with --workflow; pass paths through workflow arguments"
            )
        }
        let client = if let Some(server) = args.attach.as_deref() {
            let (server, token) = attached_endpoint(
                paths,
                server,
                args.token.clone(),
                args.authentication.clone(),
            )
            .await?;
            haarness_tui::api::ApiClient::with_auth(&server, token)?.with_attachment_uploads()
        } else {
            let discovery = ensure_workspace_server(paths, &workspace, trust).await?;
            haarness_tui::api::ApiClient::new(&discovery.url, &discovery.token)?
        };
        // Checked before a chat exists, so a refusal leaves no empty chat
        // behind.
        if let Some(mode) = approvals.mode {
            require_shared_approval_modes(&client, mode).await?;
        }
        // Checked before a chat exists, so a typo leaves no empty chat behind.
        let requested_model = if args.provider.is_some() || args.model.is_some() {
            let withheld = if args.attach.is_none() {
                withheld_here(paths, &workspace, trust)
            } else {
                BTreeMap::new()
            };
            Some(requested_run_model(
                args.provider.as_deref(),
                args.model.as_deref(),
                &client.providers().await?,
                &withheld,
            )?)
        } else {
            None
        };
        // The request names the chat; piped context (a diff, a log) would only
        // make the title longer.
        let title = run_title(
            args.title.as_deref(),
            if positional.trim().is_empty() {
                &prompt
            } else {
                &positional
            },
        );
        let (thread, created) =
            match select_run_thread_client(&client, requested_thread, continue_last, args.fork)
                .await?
            {
                Some(thread) => (thread, args.fork),
                None => {
                    let (provider, model) = match requested_model.clone() {
                        Some(chosen) => (Some(chosen.0), Some(chosen.1)),
                        None => default_run_model_client(&client).await?.unzip(),
                    };
                    let thread = client
                        .create_thread(CreateThreadRequest {
                            id: None,
                            schedule: None,
                            title: Some(title),
                            parent_id: None,
                            agent: args.agent.clone(),
                            provider,
                            model,
                            ultracode: None,
                            directory: None,
                        })
                        .await?;
                    (thread, true)
                }
            };
        chat = Some(thread.id);
        // `--auto` (or `--approvals`) puts the chat itself in that mode,
        // before anything runs in it: in Auto the server then answers its
        // eligible requests once, in Yolo every request, for this run, its
        // agents and workflows, and whatever runs in it later, and every app
        // shows the chat in that mode. What always asks is still asked below.
        let mut earlier = None;
        if let Some(mode) = approvals.mode {
            // A chat whose turn runs elsewhere refuses this run's prompt: say
            // so before that turn's chat, and the turn with it, changes mode.
            // A workflow runs in a chat of its own and is not refused.
            let refusable = !created && args.workflow.is_none();
            if refusable && client.active_turn(thread.id).await?.is_some() {
                anyhow::bail!(haarness_core::CHAT_BUSY);
            }
            if refusable {
                let (previous, set) = switch_chat_mode(&client, thread.id, mode).await?;
                earlier = EarlierMode::of(&previous, mode, set.revision);
            } else {
                let set = set_chat_mode(&client, thread.id, mode, None).await;
                discard_refused_chat(&client, &thread, created, set).await?;
            }
        }
        let (provider, model) = requested_model.unzip();
        let goal = args.goal;
        let waits_for_background = args.wait_background || args.background_timeout_ms.is_some();
        // The run's own turn: what it waits for and stops started there or
        // after it (a chat it continues may run others' commands).
        let run_turn = std::sync::OnceLock::new();
        let stop_from = waits_for_background.then_some(&run_turn);
        stop_on_signal(&client, thread.id, goal, stop_from, async {
            // Auto and Yolo answer requests without a person; with nobody
            // to ask, a run refuses what still needs one and goes on.
            let answers = approvals
                .mode
                .is_some_and(|mode| mode != haarness_protocol::ApprovalMode::Review);
            let mut watch = RunWatch::new(yolo).auto(answers).json(json_output);
            if let Some(workflow) = args.workflow {
                let mut values = serde_json::Map::new();
                if !prompt.trim().is_empty() {
                    values.insert("input".into(), serde_json::Value::String(prompt));
                }
                for argument in args.workflow_args {
                    let (key, raw) = argument.split_once('=').with_context(|| {
                        format!("workflow argument must be KEY=VALUE: {argument}")
                    })?;
                    if key.trim().is_empty() {
                        anyhow::bail!("workflow argument key cannot be empty: {argument}");
                    }
                    let value = serde_json::from_str(raw)
                        .unwrap_or_else(|_| serde_json::Value::String(raw.to_owned()));
                    values.insert(key.trim().to_owned(), value);
                }
                let started = client
                    .start_workflow(WorkflowStartRequest {
                        name: Some(workflow),
                        source: None,
                        path: None,
                        args: Some(serde_json::Value::Object(values)),
                        agent: args.agent.clone(),
                        model: provider
                            .as_ref()
                            .zip(model.as_ref())
                            .map(|(provider, model)| format!("{provider}/{model}")),
                        variant: args.variant.clone(),
                        thread_id: Some(thread.id),
                        wait: false,
                        timeout_ms: None,
                    })
                    .await;
                let started = discard_refused_chat(&client, &thread, created, started).await?;
                let run = loop {
                    watch.answer(&client, thread.id).await?;
                    let run = client.workflow_run(started.id, None).await?;
                    if run.status != haarness_protocol::WorkflowRunStatus::Running {
                        break run;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                };
                watch.finish();
                match run.status {
                    haarness_protocol::WorkflowRunStatus::Completed => {
                        if let Some(result) = run.result {
                            match result {
                                serde_json::Value::String(text)
                                    if args.format == RunFormat::Default =>
                                {
                                    println!("{text}")
                                }
                                value if args.format == RunFormat::Default => {
                                    println!("{}", serde_json::to_string_pretty(&value)?)
                                }
                                value => println!(
                                    "{}",
                                    json!({"type":"workflow", "runID":run.id, "result":value})
                                ),
                            }
                        }
                        return Ok(watch.refused());
                    }
                    _ => anyhow::bail!(
                        "workflow {} ended as {:?}: {}",
                        run.workflow_name,
                        run.status,
                        run.error.unwrap_or_else(|| "no result".into())
                    ),
                }
            }
            if goal {
                let set = set_goal_for_run_client(&client, thread.id, prompt.clone()).await;
                // Refused before the run's turn exists (a turn started
                // elsewhere since the check above, the goal itself refused):
                // the chat is not this run's to keep in Auto.
                if set.is_err()
                    && let Some(earlier) = &earlier
                {
                    earlier.put_back(&client, thread.id).await;
                }
                discard_refused_chat(&client, &thread, created, set).await?;
            }
            let turn = client
                .start_turn(
                    thread.id,
                    StartTurnRequest {
                        request_id: RequestId::new(),
                        text: prompt,
                        attachments,
                        resources: Vec::new(),
                        synthetic: false,
                        auto_approve: yolo,
                        agent: args.agent,
                        provider,
                        model,
                        reasoning_effort: args
                            .ultracode
                            .then(|| "ultracode".into())
                            .or(args.variant),
                        // Plain text output shows no file previews.
                        tools: Some(HashMap::from([("preview".into(), false)])),
                        command: args
                            .command
                            .map(|command| command.trim_start_matches('/').to_owned()),
                        // A one-shot run does not follow background work up:
                        // a long command keeps its deadline in the foreground,
                        // and one the agent starts in the background stops
                        // at execution.shell_timeout_ms, as in a schedule.
                        ..Default::default()
                    },
                )
                .await;
            // A turn refused before it exists (one started elsewhere after
            // the check above, an unknown command): the chat is not this
            // run's to keep in Auto. A request whose answer was lost may
            // have started its turn, so only a refusal counts.
            if let Err(error) = &turn
                && haarness_tui::api::refusal_status(error)
                    .is_some_and(|status| status.is_client_error())
                && let Some(earlier) = &earlier
            {
                earlier.put_back(&client, thread.id).await;
            }
            let turn = discard_refused_chat(&client, &thread, created, turn).await?;
            let _ = run_turn.set(turn.id);
            let printed_through = if goal {
                let result =
                    wait_for_goal_client(&client, thread.id, goal_idle_timeout(), &watch).await;
                watch.finish();
                let printed_through = print_run_output_client(
                    &client,
                    thread.id,
                    turn.id,
                    args.format,
                    show_thinking,
                )
                .await?;
                result?;
                printed_through
            } else {
                wait_for_turn_client(&client, turn.id, &watch).await?;
                watch.finish();
                print_run_output_client(&client, thread.id, turn.id, args.format, show_thinking)
                    .await?
            };
            let wait_background = args.wait_background || args.background_timeout_ms.is_some();
            settle_cli_subagents_client(
                &client,
                thread.id,
                turn.id,
                wait_background,
                args.background_timeout_ms,
                args.format,
                show_thinking,
                printed_through,
                &watch,
            )
            .await?;
            settle_cli_workflows_client(
                &client,
                thread.id,
                wait_background,
                args.background_timeout_ms,
                args.format,
                &watch,
            )
            .await?;
            Ok(watch.refused())
        })
        .await
    })
    .await;
    if json_output && let Err(error) = &result {
        // A script reads stdout: the failure, and the chat to look into,
        // belong there as well as on stderr.
        println!(
            "{}",
            json!({"type": "error", "threadID": chat, "message": format!("{error:#}")})
        );
    }
    // The run went on past each refusal by design; its exit status still
    // tells a script that something was left undone.
    match result? {
        0 => Ok(()),
        refused => Err(RunRefused(refused).into()),
    }
}

/// `--file` paths as the server reads them. A folder is refused here rather
/// than by the upload, whose error names neither the path nor the reason.
fn run_attachments(files: &[PathBuf]) -> Result<Vec<String>> {
    files
        .iter()
        .map(|path| {
            let resolved = dunce::canonicalize(path)
                .with_context(|| format!("cannot read attachment {}", path.display()))?;
            if resolved.is_dir() {
                anyhow::bail!(
                    "cannot attach {}: it is a folder. Pass files with -f, one per flag",
                    path.display()
                );
            }
            Ok(resolved.display().to_string())
        })
        .collect()
}

/// A run's start was refused (an unknown command, agent or variant): a chat
/// this run made for it holds nothing, so it is archived rather than left in
/// the recent list. A continued chat stays as it was.
/// The name a message gives an approval mode.
const fn mode_name(mode: haarness_protocol::ApprovalMode) -> &'static str {
    match mode {
        haarness_protocol::ApprovalMode::Auto => "Auto",
        haarness_protocol::ApprovalMode::Review => "Review",
        haarness_protocol::ApprovalMode::Yolo => "Yolo",
    }
}

/// `--auto` and `--approvals` need a server that keeps the approval mode per
/// chat, and Yolo one that lists it; an older one only has the per-run
/// `--yolo`.
async fn require_shared_approval_modes(
    client: &haarness_tui::api::ApiClient,
    mode: haarness_protocol::ApprovalMode,
) -> Result<()> {
    let info = client.info().await?;
    let has = |name: &str| {
        info.capabilities
            .iter()
            .any(|capability| capability == name)
    };
    if !has(haarness_protocol::APPROVAL_MODE_CAPABILITY)
        || (mode == haarness_protocol::ApprovalMode::Yolo
            && !has(haarness_protocol::APPROVAL_YOLO_CAPABILITY))
    {
        anyhow::bail!(
            "This Haarness server cannot keep a chat in {}; update it, or pass --yolo to approve this run's requests",
            mode_name(mode)
        );
    }
    Ok(())
}

/// Put a chat in `mode` on its server: whatever it was, or only while its
/// mode is still at `revision`.
async fn set_chat_mode(
    client: &haarness_tui::api::ApiClient,
    thread: ThreadId,
    mode: haarness_protocol::ApprovalMode,
    revision: Option<String>,
) -> Result<haarness_protocol::ApprovalModeInfo> {
    client
        .set_approval_mode(
            thread,
            &haarness_protocol::SetApprovalModeRequest {
                mode: mode.setting(),
                revision,
            },
        )
        .await
        .with_context(|| format!("Could not put this chat in {}", mode_name(mode)))
}

/// Put a chat the run did not create in `mode`: its mode before, and after.
/// The switch names the version it read, so a mode someone sets between the
/// read and the switch is read again, never lost when it is put back.
async fn switch_chat_mode(
    client: &haarness_tui::api::ApiClient,
    thread: ThreadId,
    mode: haarness_protocol::ApprovalMode,
) -> Result<(
    haarness_protocol::ApprovalModeInfo,
    haarness_protocol::ApprovalModeInfo,
)> {
    let mut attempt = 0;
    loop {
        let previous = client.approval_mode(thread).await?;
        match set_chat_mode(client, thread, mode, Some(previous.revision.clone())).await {
            Ok(set) => return Ok((previous, set)),
            Err(error)
                if attempt < 2
                    && haarness_tui::api::refusal_status(&error)
                        == Some(reqwest::StatusCode::CONFLICT) =>
            {
                attempt += 1;
            }
            Err(error) => return Err(error),
        }
    }
}

/// The setting `--auto` or `--approvals` replaced on a chat the run did not
/// create, the mode it set, and the version its change made.
struct EarlierMode {
    setting: haarness_protocol::ApprovalModeSetting,
    set: haarness_protocol::ApprovalMode,
    revision: String,
}

impl EarlierMode {
    /// `previous` as a setting to put back, or `None` when the chat was in
    /// `set` by its own setting already. `revision` is the one the run set.
    fn of(
        previous: &haarness_protocol::ApprovalModeInfo,
        set: haarness_protocol::ApprovalMode,
        revision: String,
    ) -> Option<Self> {
        use haarness_protocol::ApprovalModeSetting;
        let own = previous.explicit && previous.source_thread_id == previous.thread_id;
        if own && previous.mode == set {
            return None;
        }
        let setting = if own {
            previous.mode.setting()
        } else {
            ApprovalModeSetting::Inherit
        };
        Some(Self {
            setting,
            set,
            revision,
        })
    }

    /// Put the setting back, unless someone changed the mode since; say so
    /// when the chat stays in Auto for another reason.
    async fn put_back(&self, client: &haarness_tui::api::ApiClient, thread: ThreadId) {
        let put = client
            .set_approval_mode(
                thread,
                &haarness_protocol::SetApprovalModeRequest {
                    mode: self.setting,
                    revision: Some(self.revision.clone()),
                },
            )
            .await;
        let Err(error) = put else { return };
        let status = haarness_tui::api::refusal_status(&error);
        if status == Some(reqwest::StatusCode::CONFLICT) {
            return;
        }
        // The status only: a connection error names the server's address.
        let answered = status
            .map(|status| format!(" (the server answered {status})"))
            .unwrap_or_default();
        let _ = writeln!(
            io::stderr(),
            "The chat was left in {}: its earlier mode could not be put back{answered}.",
            mode_name(self.set)
        );
    }
}

#[cfg(test)]
mod earlier_mode_tests {
    use super::EarlierMode;
    use haarness_protocol::{ApprovalMode, ApprovalModeInfo, ApprovalModeSetting, ThreadId};

    fn info(mode: ApprovalMode, explicit: bool, own: bool) -> ApprovalModeInfo {
        let thread = ThreadId::new();
        ApprovalModeInfo {
            thread_id: thread,
            mode,
            source_thread_id: if own { thread } else { ThreadId::new() },
            explicit,
            revision: "r1".into(),
        }
    }

    /// What `--auto` puts back: the chat's own Review, nothing when it was in
    /// Auto by its own setting, and no setting of its own otherwise.
    #[test]
    fn auto_puts_back_the_setting_it_replaced() {
        let back = |previous| {
            EarlierMode::of(&previous, ApprovalMode::Auto, "r2".into())
                .map(|earlier| earlier.setting)
        };
        assert_eq!(
            back(info(ApprovalMode::Review, true, true)),
            Some(ApprovalModeSetting::Review)
        );
        assert_eq!(back(info(ApprovalMode::Auto, true, true)), None);
        assert_eq!(
            back(info(ApprovalMode::Yolo, true, true)),
            Some(ApprovalModeSetting::Yolo)
        );
        assert_eq!(
            back(info(ApprovalMode::Review, false, true)),
            Some(ApprovalModeSetting::Inherit)
        );
        // Auto from the agent that delegated to it: the chat's own setting
        // goes, and it follows that agent again.
        assert_eq!(
            back(info(ApprovalMode::Auto, true, false)),
            Some(ApprovalModeSetting::Inherit)
        );
        assert_eq!(
            EarlierMode::of(
                &info(ApprovalMode::Review, false, true),
                ApprovalMode::Auto,
                "r2".into()
            )
            .unwrap()
            .revision,
            "r2"
        );
        // `--approvals yolo` puts back the chat's own Auto, and nothing
        // when it was in Yolo by its own setting.
        let yolo = |previous| {
            EarlierMode::of(&previous, ApprovalMode::Yolo, "r2".into())
                .map(|earlier| earlier.setting)
        };
        assert_eq!(
            yolo(info(ApprovalMode::Auto, true, true)),
            Some(ApprovalModeSetting::Auto)
        );
        assert_eq!(yolo(info(ApprovalMode::Yolo, true, true)), None);
        assert_eq!(
            yolo(info(ApprovalMode::Yolo, true, false)),
            Some(ApprovalModeSetting::Inherit)
        );
    }
}

async fn discard_refused_chat<T>(
    client: &haarness_tui::api::ApiClient,
    thread: &Thread,
    created: bool,
    started: Result<T>,
) -> Result<T> {
    if created
        && let Err(error) = &started
        && haarness_tui::api::refusal_status(error).is_some_and(|status| status.is_client_error())
    {
        let _ = client
            .update_thread(thread.id, session_archive_request(true))
            .await;
    }
    started
}

const NO_MODEL_CONNECTED: &str = "No model is connected yet. Connect one with `haarness auth login openai` (or another provider, or `haarness login` for Haarness Cloud), or pick one with -m provider/model; `haarness models` lists them.";

/// The model a new chat gets when the command line names none, chosen the way
/// the terminal UI chooses: the configured default (left to the server, so
/// an agent or command can still bring its own) while its provider lists it,
/// else a recent pick or the first connected provider's.
async fn default_run_model_client(
    client: &haarness_tui::api::ApiClient,
) -> Result<Option<(String, String)>> {
    let info = client.info().await?;
    let providers = client.providers().await?;
    if let (Some(provider), Some(model)) = (info.default_provider, info.default_model) {
        let configured = (provider, model);
        let chosen = haarness_tui::listed_default_model(
            &providers,
            configured.clone(),
            &haarness_tui::saved_model_recents(),
        );
        return Ok((chosen != configured).then_some(chosen));
    }
    automatic_run_model(&providers, cloud_can_pay)
        .await
        .map(Some)
        .context(NO_MODEL_CONNECTED)
}

/// The model a run takes when nothing names one: the terminal UI's choice,
/// passing over a Haarness Cloud account that cannot pay (every request
/// would be refused) while another connected provider can answer. Whether
/// it can pay is asked only when that choice depends on it.
async fn automatic_run_model<F: std::future::Future<Output = bool>>(
    providers: &[haarness_protocol::ProviderInfo],
    can_pay: impl FnOnce() -> F,
) -> Option<(String, String)> {
    let chosen = haarness_tui::default_connected_model(providers)?;
    let without_cloud = haarness_tui::default_model_for(providers, false);
    if chosen.0 == "haarness" && without_cloud.as_ref() != Some(&chosen) && !can_pay().await {
        return without_cloud;
    }
    Some(chosen)
}

/// Whether the signed-in Haarness Cloud account can pay, from its billing
/// summary; signed out, or with billing unreadable within 5 s, it counts as
/// able, as before.
async fn cloud_can_pay() -> bool {
    let Ok(client) = haarness_account::Config::from_env().and_then(haarness_account::Client::new)
    else {
        return true;
    };
    tokio::time::timeout(Duration::from_secs(5), client.billing_summary())
        .await
        .ok()
        .and_then(Result::ok)
        .is_none_or(|state| state.cloud_can_pay())
}

/// The provider and model `--provider`/`--model` name, checked against the
/// server's providers. A bare model id belongs to the provider that offers
/// it (a connected one first); a bare provider id means its first model. A
/// preset's other ids name it too (`together` is `togetherai`), and a
/// provider that is not connected is refused before any chat exists.
fn requested_run_model(
    provider: Option<&str>,
    model: Option<&str>,
    providers: &[haarness_protocol::ProviderInfo],
    withheld: &BTreeMap<String, String>,
) -> Result<(String, String)> {
    let listed_id = |id: &str| {
        haarness_providers::listed_provider_id(
            haarness_protocol::provider_storage_id(id.trim()),
            |candidate| providers.iter().any(|info| info.id == candidate),
        )
        .to_owned()
    };
    let by_connection = || {
        providers
            .iter()
            .filter(|info| info.authenticated)
            .chain(providers.iter().filter(|info| !info.authenticated))
    };
    let first_model = |id: &str| {
        let info = providers.iter().find(|info| info.id == id)?;
        let model = info.models.first()?;
        Some((info.id.clone(), model.id.clone()))
    };
    // Many providers' own model ids hold a slash (`--provider together -m
    // zai-org/GLM-5.1`, `--provider openrouter -m anthropic/…`). The chosen
    // provider keeps such a model when it lists it, or when the part before
    // the slash names no provider here.
    let explicit = |provider: &str, model: &str| {
        let (prefix, rest) = model.split_once('/')?;
        if prefix.trim().is_empty() || rest.trim().is_empty() {
            return None;
        }
        let id = listed_id(provider);
        let info = providers.iter().find(|info| info.id == id)?;
        let prefix_listed = providers
            .iter()
            .any(|candidate| candidate.id == listed_id(prefix));
        (info.models.iter().any(|offered| offered.id == model) || !prefix_listed)
            .then(|| (info.id.clone(), model.to_owned()))
    };
    let explicit = provider
        .zip(model.map(str::trim))
        .and_then(|(provider, model)| explicit(provider, model));
    let mut chosen = match (provider, model.map(str::trim)) {
        _ if explicit.is_some() => explicit.expect("checked above"),
        (_, Some(model)) if model.contains('/') => {
            qualified_run_model(provider.unwrap_or_default(), model)?
        }
        (Some(provider), Some(model)) => qualified_run_model(provider, model)?,
        (None, Some(model)) => by_connection()
            .find(|info| info.models.iter().any(|offered| offered.id == model))
            .map(|info| (info.id.clone(), model.to_owned()))
            .or_else(|| first_model(&listed_id(model)))
            .with_context(|| {
                format!(
                    "No provider offers a model called {model}. Pass -m provider/model; `haarness models` lists them."
                )
            })?,
        (Some(provider), None) => {
            let id = listed_id(provider);
            let info = providers
                .iter()
                .find(|info| info.id == id)
                .with_context(|| unavailable_provider(&id))?;
            // A provider that is not connected lists no models yet.
            if !info.authenticated {
                anyhow::bail!(not_connected_provider(info, withheld));
            }
            let model = info.models.first().with_context(|| {
                format!("{} lists no models; pass --model as well", info.name)
            })?;
            (info.id.clone(), model.id.clone())
        }
        (None, None) => anyhow::bail!("pass --model, or --provider"),
    };
    chosen.0 = listed_id(&chosen.0);
    match providers.iter().find(|info| info.id == chosen.0) {
        None if !providers.is_empty() => anyhow::bail!(unavailable_provider(&chosen.0)),
        Some(info) if !info.authenticated => {
            anyhow::bail!(not_connected_provider(info, withheld))
        }
        _ => Ok(chosen),
    }
}

/// Why each provider this workspace's configuration points away from its
/// saved key's address is not sent it (see [`key_addresses`]).
fn withheld_here(paths: &Paths, workspace: &Path, trust: bool) -> BTreeMap<String, String> {
    load_config(paths, workspace, trust)
        .map(|config| {
            key_addresses::current_or_none(paths, workspace, &config)
                .1
                .reasons()
                .clone()
        })
        .unwrap_or_default()
}

/// What to run to connect a provider the command line chose, and why its
/// saved key was not sent when this project points it elsewhere (`withheld`,
/// by id: see [`key_addresses`]).
fn not_connected_provider(
    info: &haarness_protocol::ProviderInfo,
    withheld: &BTreeMap<String, String>,
) -> String {
    if let Some(reason) = withheld.get(&info.id) {
        let mut letters = reason.chars();
        let reason = letters.next().map_or_else(String::new, |first| {
            first.to_lowercase().chain(letters).collect()
        });
        return format!(
            "{} is not connected here: {reason} Connect it with `haarness auth login {}` in this project, then run this again.",
            info.name, info.id
        );
    }
    if info.id == "haarness" {
        format!(
            "{} is not connected. Sign in with `haarness login`, then run this again.",
            info.name
        )
    } else {
        format!(
            "{} is not connected. Connect it with `haarness auth login {}`, then run this again.",
            info.name, info.id
        )
    }
}

fn unavailable_provider(id: &str) -> String {
    // A local runtime is listed only while it answers where it listens.
    let local = match id {
        "ollama" => Some((
            "Ollama",
            haarness_providers::ollama_url(),
            "open the Ollama app or run `ollama serve`",
        )),
        "lmstudio" => Some((
            "LM Studio's server",
            "http://127.0.0.1:1234".to_owned(),
            "turn it on in LM Studio's Developer tab or run `lms server start`",
        )),
        _ => None,
    };
    if let Some((name, url, start)) = local {
        if !accepts_connections(&url, Duration::from_millis(200)) {
            return format!(
                "{name} isn't running on this computer. To start it, {start}, then try again."
            );
        }
    }
    format!("Provider {id} is not available. `haarness providers` lists the ones you can use.")
}

/// Whether something accepts a connection at `url`'s host and port.
fn accepts_connections(url: &str, timeout: Duration) -> bool {
    url::Url::parse(url)
        .ok()
        .and_then(|url| url.socket_addrs(|| None).ok())
        .is_some_and(|addresses| {
            addresses
                .iter()
                .any(|address| std::net::TcpStream::connect_timeout(address, timeout).is_ok())
        })
}

fn qualified_run_model(provider: &str, model: &str) -> Result<(String, String)> {
    if let Some((qualified_provider, qualified_model)) = model.split_once('/') {
        if qualified_provider.trim().is_empty() || qualified_model.trim().is_empty() {
            anyhow::bail!("--model must be a model id or provider/model");
        }
        // Cloud model IDs themselves contain an upstream namespace. An explicit
        // Cloud provider must not turn openai/gpt-* into a direct OpenAI login.
        if haarness_protocol::provider_storage_id(provider) == "haarness"
            && haarness_protocol::provider_storage_id(qualified_provider.trim()) != "haarness"
        {
            return Ok(("haarness".into(), model.trim().to_owned()));
        }
        return Ok((
            haarness_protocol::provider_storage_id(qualified_provider.trim()).to_owned(),
            qualified_model.trim().to_owned(),
        ));
    }
    Ok((
        haarness_protocol::provider_storage_id(provider).to_owned(),
        model.to_owned(),
    ))
}

#[cfg(test)]
#[test]
fn cloud_model_prefix_preserves_the_existing_provider_identity() {
    for prefix in ["haarness", "haarness-cloud"] {
        assert_eq!(
            qualified_run_model("openai", &format!("{prefix}/openai/gpt-6-sol")).unwrap(),
            ("haarness".into(), "openai/gpt-6-sol".into())
        );
        assert_eq!(
            qualified_run_model(prefix, "gpt-6-sol").unwrap().0,
            "haarness"
        );
        for model in [
            "openai/gpt-5-nano",
            "anthropic/claude-haiku-4.5",
            "google/gemini-3.5-flash-lite",
        ] {
            assert_eq!(
                qualified_run_model(prefix, model).unwrap(),
                ("haarness".into(), model.into())
            );
            assert_eq!(
                qualified_run_model(prefix, &format!("{prefix}/{model}")).unwrap(),
                ("haarness".into(), model.into())
            );
        }
        assert!(qualified_run_model(prefix, "openai/").is_err());
    }
    assert_eq!(
        qualified_run_model("openai", "openai/gpt-5-nano").unwrap(),
        ("openai".into(), "gpt-5-nano".into())
    );
}

fn run_title(requested: Option<&str>, prompt: &str) -> String {
    if let Some(title) = requested.filter(|title| !title.trim().is_empty()) {
        return one_line_metadata(title);
    }
    if prompt.trim().is_empty() {
        return "CLI run".into();
    }
    haarness_core::shorten_title(&one_line_metadata(prompt), 50)
}

/// The chat a run continues (`--thread`, `--continue`), forked first with
/// `--fork`; `None` when the run starts a new one.
async fn select_run_thread_client(
    client: &haarness_tui::api::ApiClient,
    requested_thread: Option<Uuid>,
    continue_last: bool,
    fork: bool,
) -> Result<Option<Thread>> {
    if fork && requested_thread.is_none() && !continue_last {
        anyhow::bail!("--fork requires --session/--thread or --continue");
    }
    let base = if let Some(id) = requested_thread {
        Some(client.thread(ThreadId(id)).await?)
    } else if continue_last {
        client
            .threads()
            .await?
            .into_iter()
            .find(|thread| thread.parent_id.is_none() && !thread.archived)
    } else {
        None
    };
    match base {
        Some(thread) if fork => client.fork_thread(thread.id).await.map(Some),
        base => Ok(base),
    }
}

async fn set_goal_for_run_client(
    client: &haarness_tui::api::ApiClient,
    thread_id: ThreadId,
    objective: String,
) -> Result<()> {
    if client.active_turn(thread_id).await?.is_some() {
        anyhow::bail!(
            "cannot start a goal in session {thread_id} while its current turn is still running"
        );
    }
    client
        .goal_action(
            thread_id,
            &GoalActionRequest::Set {
                goal: objective,
                token_budget: None,
            },
        )
        .await?;
    Ok(())
}

/// Why Auto's reviewer left a request to a person, as a run prints it: one
/// sentence, ending with its stop.
fn review_note(review: &haarness_protocol::PermissionReview) -> String {
    // On one line and safe to print, whatever the reviewer wrote.
    terminal_safe(&review_sentence(review), false)
}

fn review_sentence(review: &haarness_protocol::PermissionReview) -> String {
    let reason = review
        .rationale
        .as_deref()
        .map(str::trim)
        .filter(|reason| !reason.is_empty());
    let lead = match review.status {
        haarness_protocol::PermissionReviewStatus::Reviewing => {
            return "Auto review is deciding it.".into();
        }
        haarness_protocol::PermissionReviewStatus::Failed => "Auto review was unavailable",
        haarness_protocol::PermissionReviewStatus::Paused => "Auto review paused for this turn",
        _ => "Auto review left it to a person",
    };
    let rule = review
        .rule
        .as_deref()
        .filter(|rule| !rule.trim().is_empty())
        .map(|rule| format!(" ({rule})"))
        .unwrap_or_default();
    match reason {
        Some(reason) if reason.ends_with(['.', '!', '?']) => format!("{lead}{rule}: {reason}"),
        Some(reason) => format!("{lead}{rule}: {reason}."),
        None => format!("{lead}{rule}."),
    }
}

/// Who answers a permission prompt raised while a run waits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Approver {
    /// The person at this terminal.
    Terminal,
    /// Nobody: the prompt is refused and the run stops, saying how to allow it.
    Nobody,
    /// Another client: a scheduled run's prompts wait in the TUI or Desktop.
    OtherClients,
}

/// What a run does while it waits on the server: show that it is working,
/// and answer what its agents ask.
struct RunWatch {
    approver: Approver,
    /// `--yolo`: the run approves its own requests once, as they come, and
    /// asks the approver only for those that must ask every time.
    yolo: bool,
    /// `--auto`: with nobody to ask, a request that still needs a person is
    /// refused with its reason and the run goes on.
    auto: bool,
    /// `--format json`: each refusal is also a `refused` record on stdout.
    json: bool,
    refusals: std::sync::Mutex<Refusals>,
    /// The calls that succeed in the run, from its event stream, once a
    /// `--auto` run with nobody to ask starts counting.
    progress: std::sync::OnceLock<Progress>,
    activity: Option<RunActivity>,
}

/// Calls that succeeded in a run, counted from the server's events as they
/// come: no listing of chats or transcripts on each refusal.
struct Progress {
    succeeded: Arc<std::sync::atomic::AtomicUsize>,
    /// The stream was lost or replayed since the last refusal: the count may
    /// have missed some.
    lost: Arc<std::sync::atomic::AtomicBool>,
    tasks: [tokio::task::JoinHandle<()>; 2],
}

impl Progress {
    /// Count the successful tool results of the run under `root`, its own
    /// chat's and its agents'.
    fn follow(client: &haarness_tui::api::ApiClient, root: ThreadId) -> Self {
        use std::sync::atomic::Ordering;
        let succeeded = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let lost = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (mut events, follower) = client.subscribe(None);
        let reader = tokio::spawn({
            let (succeeded, lost) = (succeeded.clone(), lost.clone());
            async move {
                while let Some(event) = events.recv().await {
                    match event {
                        haarness_tui::api::SubscriptionEvent::Event(event) => {
                            let data = &event.payload["data"];
                            if event.event_type == "item.created"
                                && event.root_thread_id.is_none_or(|chat| chat == root)
                                && data["type"] == "tool_result"
                                && data["is_error"] == false
                            {
                                succeeded.fetch_add(1, Ordering::SeqCst);
                            }
                        }
                        haarness_tui::api::SubscriptionEvent::Reconnected => {}
                        _ => lost.store(true, Ordering::SeqCst),
                    }
                }
                lost.store(true, Ordering::SeqCst);
            }
        });
        Self {
            succeeded,
            lost,
            tasks: [follower, reader],
        }
    }

    /// Calls that succeeded so far, or `None` when the count may have
    /// missed some since it was last read.
    fn read(&self) -> Option<usize> {
        use std::sync::atomic::Ordering;
        (!self.lost.swap(false, Ordering::SeqCst)).then(|| self.succeeded.load(Ordering::SeqCst))
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

/// What a `--auto` run with nobody to ask refused.
struct Refusals {
    /// Refused since a call last succeeded anywhere in the run.
    in_a_row: u32,
    total: u32,
    /// Calls the event stream had seen succeed at the last refusal; it
    /// starts at none, and is dropped when the stream may have missed some.
    stream: Option<usize>,
    /// Calls the run's transcripts held at the last refusal read from them.
    transcripts: Option<usize>,
}

impl Default for Refusals {
    fn default() -> Self {
        Self {
            in_a_row: 0,
            total: 0,
            stream: Some(0),
            transcripts: None,
        }
    }
}

impl Refusals {
    /// Count a refusal, given the calls that succeeded in the whole run so
    /// far by the event stream, or (when the stream may have missed some) by
    /// the run's transcripts; true once [`REFUSALS_IN_A_ROW`] came with no
    /// call succeeding anywhere in between. A count with nothing to compare
    /// with never moves the run toward a stop, nor starts the streak over.
    fn count(&mut self, stream: Option<usize>, transcripts: Option<usize>) -> bool {
        self.total += 1;
        let mut confirm = |now: usize| self.transcripts.replace(now).map(|before| now > before);
        let progressed = match (stream, transcripts) {
            (Some(now), transcripts) => match self.stream.replace(now).map(|before| now > before) {
                Some(true) => Some(true),
                // The stream saw nothing: a stalled stream would say the
                // same, so the transcripts confirm it before the streak
                // grows.
                _ => transcripts.and_then(&mut confirm),
            },
            (None, Some(now)) => {
                self.stream = None;
                confirm(now)
            }
            (None, None) => {
                self.stream = None;
                None
            }
        };
        match progressed {
            Some(true) => self.in_a_row = 1,
            Some(false) => self.in_a_row += 1,
            None => {}
        }
        self.in_a_row >= REFUSALS_IN_A_ROW
    }
}

/// `root` and every chat under it (its agents, theirs, …).
fn run_tree(root: ThreadId, threads: &[haarness_protocol::Thread]) -> Vec<ThreadId> {
    let mut tree = vec![root];
    let mut index = 0;
    while let Some(&parent) = tree.get(index) {
        let children: Vec<ThreadId> = threads
            .iter()
            .filter(|thread| thread.parent_id == Some(parent) && !tree.contains(&thread.id))
            .map(|thread| thread.id)
            .collect();
        tree.extend(children);
        index += 1;
    }
    tree
}

/// Calls that succeeded in the run under `root`, read from its chats'
/// transcripts: what a refusal counts on when the event stream failed.
async fn transcript_successes(
    client: &haarness_tui::api::ApiClient,
    root: ThreadId,
) -> Option<usize> {
    let threads = client.threads_including_archived().await.ok()?;
    let mut count = 0;
    for thread in run_tree(root, &threads) {
        count += client
            .items(thread)
            .await
            .ok()?
            .iter()
            .filter(|item| {
                matches!(
                    item.data,
                    ItemData::ToolResult {
                        is_error: false,
                        ..
                    }
                )
            })
            .count();
    }
    Some(count)
}

/// A `--auto` run with nobody to ask stops after this many refusals with no
/// call succeeding in between: the agent is not getting anywhere.
const REFUSALS_IN_A_ROW: u32 = 5;

/// `haarness run` finished, but refused requests that needed a person.
#[derive(Debug)]
struct RunRefused(u32);

impl std::fmt::Display for RunRefused {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "the run refused {} request(s) that needed a person",
            self.0
        )
    }
}

impl std::error::Error for RunRefused {}

/// The exit status of a run that finished but refused requests that needed a
/// person (`--auto` with nobody to ask).
const EXIT_REFUSED: i32 = 3;

/// What the agent reads when `--auto` refuses a request with nobody to ask:
/// why, in Haarness's words, never as if a person had answered it.
fn refusal_feedback(review: Option<&haarness_protocol::PermissionReview>) -> String {
    let Some(review) = review else {
        return "A permission rule leaves this to a person and nobody can answer in this run"
            .into();
    };
    let lead = match review.status {
        haarness_protocol::PermissionReviewStatus::Failed => {
            "Auto review was unavailable, so this needs a person, and nobody can answer in this run"
        }
        haarness_protocol::PermissionReviewStatus::Paused => {
            "Auto review paused for this turn, so this needs a person, and nobody can answer in this run"
        }
        _ => "Auto review left this to a person and nobody can answer in this run",
    };
    let words = |value: Option<&str>| {
        value
            .map(|value| value.trim().trim_end_matches('.').trim())
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    match (
        words(review.rule.as_deref()),
        words(review.rationale.as_deref()),
    ) {
        (Some(rule), Some(reason)) => format!("{lead}: {rule}: {reason}"),
        (None, Some(reason)) | (Some(reason), None) => format!("{lead}: {reason}"),
        (None, None) => lead.into(),
    }
}

impl RunWatch {
    /// A `haarness run`. Someone at a terminal sees progress and is asked
    /// for approvals; a script's or CI job's prompts are refused.
    fn new(yolo: bool) -> Self {
        let terminal = io::stderr().is_terminal();
        Self {
            // Piped context (`git diff | haarness run …`) still leaves the
            // person at the terminal to ask.
            approver: if terminal && (io::stdin().is_terminal() || answer_terminal().is_ok()) {
                Approver::Terminal
            } else {
                Approver::Nobody
            },
            yolo,
            auto: false,
            json: false,
            refusals: std::sync::Mutex::default(),
            progress: std::sync::OnceLock::new(),
            activity: terminal.then(RunActivity::start),
        }
    }

    /// The run put its chat in Auto (`--auto`).
    fn auto(mut self, auto: bool) -> Self {
        self.auto = auto;
        self
    }

    /// The run writes JSON records (`--format json`).
    fn json(mut self, json: bool) -> Self {
        self.json = json;
        self
    }

    /// How many requests the run refused with nobody to ask.
    fn refused(&self) -> u32 {
        self.refusals
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .total
    }

    /// Count a refusal; true once [`REFUSALS_IN_A_ROW`] were refused with
    /// no call succeeding anywhere in the run in between, so agents working
    /// side by side never stop it.
    async fn tally_refusal(&self, client: &haarness_tui::api::ApiClient, root: ThreadId) -> bool {
        let stream = self.progress.get().and_then(Progress::read);
        // Progress the stream saw needs nothing more. Otherwise (the stream
        // failed, or saw nothing, as a stalled one would) the transcripts
        // say, so a stream can neither hold the streak off nor stop the run
        // wrongly.
        let progressed = {
            let refusals = self
                .refusals
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            stream
                .zip(refusals.stream)
                .is_some_and(|(now, before)| now > before)
        };
        let transcripts = if progressed {
            None
        } else {
            transcript_successes(client, root).await
        };
        self.refusals
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .count(stream, transcripts)
    }

    /// A scheduled run: nobody watches. Its turn approves its own requests
    /// and the server refuses those that need a person, so nothing waits;
    /// anything else is left to the apps.
    #[cfg(test)]
    fn scheduled() -> Self {
        Self {
            approver: Approver::OtherClients,
            yolo: false,
            auto: false,
            json: false,
            refusals: std::sync::Mutex::default(),
            progress: std::sync::OnceLock::new(),
            activity: None,
        }
    }

    /// Stop showing progress, before the run prints its output.
    fn finish(&mut self) {
        self.activity = None;
    }

    /// A line on stderr that does not tear the progress line.
    fn notice(&self, message: &str) {
        let _paused = self.activity.as_ref().map(RunActivity::pause);
        eprintln!("{message}");
    }

    /// Answer what the run's agents are waiting on. Questions get the
    /// non-interactive fallback. A permission is asked at the terminal; with
    /// nobody to ask, it is refused and the run stops, saying how to allow it.
    async fn answer(&self, client: &haarness_tui::api::ApiClient, root: ThreadId) -> Result<()> {
        resolve_noninteractive_questions_client(client, root, self).await?;
        if self.approver == Approver::OtherClients && !self.yolo {
            return Ok(());
        }
        // A run that refuses counts the calls that succeed in it from now on,
        // from its events and, to confirm, its transcripts.
        if self.auto && self.approver == Approver::Nobody && self.progress.get().is_none() {
            let transcripts = transcript_successes(client, root).await;
            self.refusals
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .transcripts = transcripts;
            self.progress.get_or_init(|| Progress::follow(client, root));
        }
        // One listing for both: a request that arrives after a separate
        // --yolo pass would otherwise reach the refusal below and stop a run
        // that was told to approve it.
        for pending in client
            .pending_permissions()
            .await?
            .into_iter()
            .filter(|pending| pending.thread_id == root || pending.root_thread_id == Some(root))
        {
            if self.yolo && yolo_answers(&pending) {
                approve_once(client, &pending).await?;
                continue;
            }
            if self.approver == Approver::OtherClients {
                continue;
            }
            // What the agent asked, safe to print: its command is its own.
            let request = printed_request(&pending);
            let reply = |decision| PermissionReply {
                decision,
                feedback: None,
            };
            if self.approver == Approver::Nobody && pending.explicit {
                // A site in the user's Chrome: neither a rule nor --yolo
                // answers it, only a person.
                let _ = client.interrupt_session(root, false).await;
                let _ = client
                    .reply_permission(
                        &pending.permission_id,
                        reply(PermissionReplyDecision::Reject),
                    )
                    .await;
                anyhow::bail!(
                    "Stopped: the agent asked to use {} in Chrome, which always needs a person. Answer in the TUI or Desktop, or allow the site under Settings → Browser → Chrome.",
                    terminal_safe(&chrome_sites(&pending).join(", "), false)
                );
            }
            if self.approver == Approver::Nobody && pending.allow_always == Some(false) {
                // Neither a rule nor --yolo answers this kind of request.
                let _ = client.interrupt_session(root, false).await;
                let _ = client
                    .reply_permission(
                        &pending.permission_id,
                        reply(PermissionReplyDecision::Reject),
                    )
                    .await;
                anyhow::bail!(
                    "Stopped: the agent asked to {request}, which always needs an answer, and nobody can give one in this run. Run it at a terminal, or from the terminal UI or Desktop."
                );
            }
            let rule = allow_rule_example(&pending).map_or_else(
                || "with a permission rule".to_owned(),
                |rule| {
                    format!(
                        "by adding {rule} to haarness.json in the project or ~/.config/haarness/haarness.json"
                    )
                },
            );
            if self.approver == Approver::Nobody && self.auto {
                // `--auto`: what still needs a person (the reviewer left it
                // to one, or a rule asks for one) is refused with its reason,
                // one line each, and the run goes on another way. A request
                // the reviewer is deciding is the reviewer's to answer.
                if pending.review.as_ref().is_some_and(|review| {
                    review.status == haarness_protocol::PermissionReviewStatus::Reviewing
                }) {
                    continue;
                }
                let why = pending.review.as_ref().map_or_else(
                    || "A permission rule asks a person for it.".to_owned(),
                    review_note,
                );
                // Nobody's answer: it refuses this request alone, and the
                // server frames the note as its own ("Haarness refused this
                // request for an unattended run: <note>"). A server older
                // than `refuse` takes a rejection, worded for the agent.
                if let Err(error) = client
                    .reply_permission(
                        &pending.permission_id,
                        PermissionReply {
                            decision: PermissionReplyDecision::Refuse,
                            feedback: Some(why.clone()),
                        },
                    )
                    .await
                {
                    if haarness_tui::api::refusal_code(&error) == Some("not_found") {
                        continue;
                    }
                    let _ = client
                        .reply_permission(
                            &pending.permission_id,
                            PermissionReply {
                                decision: PermissionReplyDecision::Reject,
                                feedback: Some(refusal_feedback(pending.review.as_ref())),
                            },
                        )
                        .await;
                }
                self.notice(&format!(
                    "Refused: the agent asked to {request}. {why} Nobody can approve that in this run; allow it {rule}."
                ));
                if self.json {
                    println!(
                        "{}",
                        json!({
                            "type": "refused",
                            "threadID": pending.thread_id,
                            "permissionID": pending.permission_id,
                            "request": request,
                            "reason": why,
                            "review": pending.review,
                        })
                    );
                }
                if self.tally_refusal(client, root).await {
                    let _ = client.interrupt_session(root, false).await;
                    anyhow::bail!(
                        "Stopped: {REFUSALS_IN_A_ROW} requests in a row needed a person, and nobody can answer in this run. Allow what the agent needs with permission rules, or run it at a terminal."
                    );
                }
                continue;
            }
            if self.approver == Approver::Nobody {
                // Stop first: refused, the agent would carry on another way,
                // and a script is better served by a clear stop.
                let _ = client.interrupt_session(root, false).await;
                let _ = client
                    .reply_permission(
                        &pending.permission_id,
                        reply(PermissionReplyDecision::Reject),
                    )
                    .await;
                anyhow::bail!(
                    "Stopped: the agent asked to {request}, and nobody can approve that in this run. Allow it {rule}, or run again with --yolo to approve every request."
                );
            }
            let decision = if pending.explicit {
                self.ask_explicit(&request, &permission_arguments(&pending))
                    .await?
            } else if self
                .ask(
                    &request,
                    pending.review.as_ref().map(review_note).as_deref(),
                    script_preview(pending.script.as_ref()).as_deref(),
                )
                .await?
            {
                PermissionReplyDecision::Once
            } else {
                PermissionReplyDecision::Reject
            };
            // While the terminal waited, the prompt may have been answered in
            // the terminal UI or Desktop, or its turn stopped: nothing is left
            // to answer, and the run goes on watching.
            if let Err(error) = client
                .reply_permission(&pending.permission_id, reply(decision))
                .await
                && haarness_tui::api::refusal_status(&error) != Some(reqwest::StatusCode::NOT_FOUND)
            {
                return Err(error);
            }
        }
        Ok(())
    }

    /// `note`: why Auto's reviewer left the request to a person; `script`:
    /// the first lines of the script the command runs.
    async fn ask(&self, request: &str, note: Option<&str>, script: Option<&str>) -> Result<bool> {
        let _paused = self.activity.as_ref().map(RunActivity::pause);
        eprint!(
            "The agent asks to {request}.\n{}{}Allow it once? [y/N] ",
            note.map(|note| format!("{note}\n")).unwrap_or_default(),
            script.unwrap_or_default()
        );
        let _ = io::stderr().flush();
        let answer = tokio::task::spawn_blocking(|| {
            let mut line = String::new();
            if io::stdin().is_terminal() {
                io::stdin().read_line(&mut line)?;
            } else {
                io::BufRead::read_line(&mut io::BufReader::new(answer_terminal()?), &mut line)?;
            }
            io::Result::Ok(line)
        })
        .await??;
        Ok(matches!(
            answer.trim().to_ascii_lowercase().as_str(),
            "y" | "yes"
        ))
    }

    /// A site in the user's Chrome: allow it for this chat, once, or not.
    /// The call's own arguments follow the request, so "once" approves a call
    /// the person has seen.
    async fn ask_explicit(
        &self,
        request: &str,
        arguments: &[String],
    ) -> Result<PermissionReplyDecision> {
        let _paused = self.activity.as_ref().map(RunActivity::pause);
        eprintln!("The agent asks to {request}.");
        for line in arguments {
            eprintln!("{line}");
        }
        eprint!("[y] allow in this chat / [o] once / [N] ");
        let _ = io::stderr().flush();
        let answer = tokio::task::spawn_blocking(|| {
            let mut line = String::new();
            if io::stdin().is_terminal() {
                io::stdin().read_line(&mut line)?;
            } else {
                io::BufRead::read_line(&mut io::BufReader::new(answer_terminal()?), &mut line)?;
            }
            io::Result::Ok(line)
        })
        .await??;
        Ok(explicit_answer(&answer))
    }
}

/// `[y] allow in this chat / [o] once / [N]`: anything else refuses.
fn explicit_answer(answer: &str) -> PermissionReplyDecision {
    match answer.trim().to_ascii_lowercase().as_str() {
        "y" | "yes" => PermissionReplyDecision::Always,
        "o" | "once" => PermissionReplyDecision::Once,
        _ => PermissionReplyDecision::Reject,
    }
}

/// `--yolo` for one run: approve, once, every request in the run's chat (its
/// agents, workflows and later turns included) that offers Always. Nothing is
/// remembered, and a request that must ask every time is left to the caller.
/// The workspace server is never a yolo server on the run's behalf: it serves
/// every chat in the folder and outlives the run.
async fn approve_run_requests_once(
    client: &haarness_tui::api::ApiClient,
    root: ThreadId,
) -> Result<()> {
    for pending in client
        .pending_permissions()
        .await?
        .into_iter()
        .filter(|pending| {
            (pending.thread_id == root || pending.root_thread_id == Some(root))
                && yolo_answers(pending)
        })
    {
        approve_once(client, &pending).await?;
    }
    Ok(())
}

/// Answer one request **Allow once** for `--yolo`.
async fn approve_once(
    client: &haarness_tui::api::ApiClient,
    pending: &haarness_protocol::PendingPermissionInfo,
) -> Result<()> {
    let reply = PermissionReply {
        decision: PermissionReplyDecision::Once,
        feedback: None,
    };
    // Already answered elsewhere, or its turn stopped: nothing to do.
    if let Err(error) = client.reply_permission(&pending.permission_id, reply).await
        && haarness_tui::api::refusal_status(&error) != Some(reqwest::StatusCode::NOT_FOUND)
    {
        return Err(error);
    }
    Ok(())
}

/// Whether `--yolo` may answer a request: not one that always asks (a Cloud
/// action that spends money, a tool that requires approval each time), and
/// never a site in the user's Chrome, which only a person answers. One a
/// hook asked about (`hookAsked`, which the server never sets on a request
/// that always asks) offers no Always, since the hook asks again, but it is
/// answered once like any ask a person configured.
fn yolo_answers(pending: &haarness_protocol::PendingPermissionInfo) -> bool {
    (pending.allow_always != Some(false) || pending.hook_asked) && !pending.explicit
}

/// What a Chrome approval asks, one phrase per site and kind of access:
/// patterns read `[browser_site:]chrome-<kind>:<chat>:<origin>`.
fn chrome_requests(pending: &haarness_protocol::PendingPermissionInfo) -> Vec<(String, String)> {
    let mut requests = Vec::new();
    for pattern in &pending.patterns {
        let pattern = pattern.strip_prefix("browser_site:").unwrap_or(pattern);
        let Some((kind, rest)) = pattern
            .strip_prefix("chrome-")
            .and_then(|rest| rest.split_once(':'))
        else {
            continue;
        };
        let Some((_, origin)) = rest.split_once(':') else {
            continue;
        };
        let request = (kind.to_owned(), origin.to_owned());
        if !requests.contains(&request) {
            requests.push(request);
        }
    }
    requests
}

/// The sites a Chrome approval names.
fn chrome_sites(pending: &haarness_protocol::PendingPermissionInfo) -> Vec<String> {
    let mut sites: Vec<String> = Vec::new();
    for (_, origin) in chrome_requests(pending) {
        if !sites.contains(&origin) {
            sites.push(origin);
        }
    }
    sites
}

/// The call behind a Chrome approval, one line per argument as Desktop shows
/// it (`url`, `script`, `text`, `paths`, …) without the server's own
/// preparation. Control and direction characters are escaped, so a page
/// cannot redraw the prompt, and a long value says how much is not shown.
/// What a run says the agent asked for, safe to print: the command or path
/// in it is the agent's, so its control and direction characters are
/// escaped and it stays on one line.
fn printed_request(pending: &haarness_protocol::PendingPermissionInfo) -> String {
    terminal_safe(&describe_permission(pending), false)
}

/// `text` safe to print: control and direction characters escaped
/// (`\u{202e}`), so nothing in it can redraw the terminal or turn a line
/// around; line breaks kept only where `lines` says so.
fn terminal_safe(text: &str, lines: bool) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if (c.is_control() && !(lines && c == '\n'))
            || matches!(
                c,
                '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
            )
        {
            out.extend(c.escape_unicode());
        } else {
            out.push(c);
        }
    }
    out
}

fn permission_arguments(pending: &haarness_protocol::PendingPermissionInfo) -> Vec<String> {
    use std::fmt::Write as _;
    const LIMIT: usize = 2_000;
    let shown = |text: &str| -> String {
        let out = terminal_safe(text, true);
        let total = out.chars().count();
        if total > LIMIT {
            let mut cut: String = out.chars().take(LIMIT).collect();
            let _ = write!(cut, "… ({} more characters not shown)", total - LIMIT);
            cut
        } else {
            out
        }
    };
    let Some(arguments) = pending.detail.as_object() else {
        return Vec::new();
    };
    let mut lines = Vec::new();
    // The server's own preparation (`__browser`, `__mac`) is plumbing.
    for (key, value) in arguments.iter().filter(|(key, _)| !key.starts_with("__")) {
        let text = match value {
            serde_json::Value::String(text) => shown(text),
            other => shown(&other.to_string()),
        };
        let key = shown(key);
        let mut parts = text.split('\n');
        lines.push(format!("  {key}: {}", parts.next().unwrap_or_default()));
        lines.extend(parts.map(|part| format!("    {part}")));
    }
    lines
}

/// The terminal a run's approvals are typed into when stdin carries piped
/// text. Scripts and CI jobs have none.
fn answer_terminal() -> io::Result<fs::File> {
    if cfg!(unix) {
        fs::File::open("/dev/tty")
    } else {
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// A permission prompt in a few words: the kind of access, then on what.
fn describe_permission(pending: &haarness_protocol::PendingPermissionInfo) -> String {
    // A computer use request says what the agent would do on this Mac, in
    // the server's words ("Click button "Save" in TextEdit").
    if pending.permission == "computer" {
        return pending.detail["__mac"]["summary"]
            .as_str()
            .filter(|summary| !summary.is_empty())
            .map_or_else(
                || "use this Mac".to_owned(),
                |summary| {
                    let mut chars = summary.chars();
                    chars.next().map_or_else(String::new, |first| {
                        first.to_lowercase().chain(chars).collect()
                    })
                },
            );
    }
    if pending.explicit {
        let phrases: Vec<String> = chrome_requests(pending)
            .into_iter()
            .map(|(kind, origin)| match kind.as_str() {
                "downloads" => format!("send downloads from {origin} in Chrome to the agent"),
                "uploads" => format!("upload files to {origin} in Chrome"),
                "scripts" => format!("run scripts on {origin} in Chrome"),
                _ => format!("use {origin} in Chrome"),
            })
            .collect();
        if !phrases.is_empty() {
            return phrases.join(" and ");
        }
    }
    let category = if pending.permission.is_empty() {
        pending
            .operation
            .split_once(':')
            .map_or("", |(kind, _)| kind)
    } else {
        &pending.permission
    };
    let kind = match category {
        "bash" => "run a command".to_owned(),
        "edit" => "edit a file".to_owned(),
        "read" => "read a file".to_owned(),
        "external_directory" => "reach outside the project".to_owned(),
        "webfetch" | "fetch" => "fetch a URL".to_owned(),
        "browser" | "browser_site" | "multiple" => "use the browser".to_owned(),
        "workflow" => "run a workflow".to_owned(),
        "agent_switch" => "switch agents".to_owned(),
        "media_generate" => "generate an image or video".to_owned(),
        "doom_loop" => "keep repeating the same action".to_owned(),
        "" => "use a tool".to_owned(),
        other => format!("use {other}"),
    };
    // An agent switch's pattern is an encoded chat id and agent name; its
    // arguments name the agent.
    let subject = ["command", "path", "url", "agent"]
        .into_iter()
        .find_map(|key| {
            pending
                .detail
                .get(key)
                .and_then(serde_json::Value::as_str)
                .filter(|value| !value.trim().is_empty())
                .map(str::to_owned)
        })
        .or_else(|| (!pending.patterns.is_empty()).then(|| pending.patterns.join(", ")));
    match subject {
        Some(subject) => format!("{kind} ({subject})"),
        None => kind,
    }
}

/// `line` with its tabs as spaces to the next stop of four.
fn expand_tabs(line: &str) -> String {
    const TAB_WIDTH: usize = 4;
    let mut text = String::with_capacity(line.len());
    let mut column = 0;
    for character in line.chars() {
        if character == '\t' {
            let pad = TAB_WIDTH - column % TAB_WIDTH;
            text.push_str(&" ".repeat(pad));
            column += pad;
        } else {
            text.push(character);
            column += unicode_width::UnicodeWidthChar::width(character).unwrap_or(0);
        }
    }
    text
}

/// What a shell request's script says, for the terminal prompt: its path
/// and first lines, indented and each cut to `PREVIEW_COLUMNS` cells, or why its
/// text is not shown. The server has already replaced what could act on a
/// terminal; tabs are expanded and anything left is escaped here too.
fn script_preview(script: Option<&haarness_protocol::PermissionScript>) -> Option<String> {
    use haarness_protocol::ScriptWithheld;
    const LINES: usize = 6;
    /// How much of a line the prompt shows.
    const PREVIEW_COLUMNS: usize = 200;
    let script = script?;
    match script.withheld {
        Some(ScriptWithheld::Written) => {
            return Some(format!(
                "It writes {} before running it, so its contents can't be shown.\n",
                terminal_safe(&script.path, false)
            ));
        }
        Some(ScriptWithheld::Changeable | ScriptWithheld::Unknown) => {
            return Some(format!(
                "An earlier step of it can change {}, so its contents aren't shown.\n",
                terminal_safe(&script.path, false)
            ));
        }
        None => {}
    }
    let lines: Vec<&str> = script.content.lines().collect();
    let mut text = format!("It runs {}:\n", terminal_safe(&script.path, false));
    for line in lines.iter().take(LINES) {
        text.push_str("    ");
        // What the file holds is printed, never run by the terminal: tabs
        // to the next stop of four, as the terminal UI's card shows them,
        // anything else that could act on the terminal escaped.
        let line = terminal_safe(&expand_tabs(line), false);
        // Cut by the cells a terminal draws, so wide characters count twice.
        let mut used = 0;
        let cut = line.char_indices().find_map(|(at, character)| {
            used += unicode_width::UnicodeWidthChar::width(character).unwrap_or(0);
            (used > PREVIEW_COLUMNS).then_some(at)
        });
        match cut {
            Some(cut) => {
                text.push_str(&line[..cut]);
                text.push('…');
            }
            None => text.push_str(&line),
        }
        text.push('\n');
    }
    if lines.len() > LINES || script.truncated {
        text.push_str("    …\n");
    }
    Some(text)
}

/// The configuration that would let a run without a person do what this
/// request asks, such as `{"permission":{"bash":{"git push *":"allow"}}}`,
/// built from the rules an **Always** answer would add. `None` for requests
/// no rule should settle: an agent switch names one chat, and allowing the
/// loop guard would turn it off.
fn allow_rule_example(pending: &haarness_protocol::PendingPermissionInfo) -> Option<String> {
    let rules: Vec<String> = if pending.always_patterns.is_empty() {
        pending
            .patterns
            .iter()
            .map(|pattern| format!("{}:{pattern}", pending.permission))
            .collect()
    } else {
        pending.always_patterns.clone()
    };
    let mut permission = serde_json::Map::new();
    for rule in &rules {
        let (kind, pattern) = rule.split_once(':')?;
        if matches!(kind, "agent_switch" | "doom_loop" | "browser_site" | "") {
            return None;
        }
        permission
            .entry(kind)
            .or_insert_with(|| serde_json::json!({}))
            .as_object_mut()?
            .insert(pattern.to_owned(), serde_json::json!("allow"));
    }
    (!permission.is_empty()).then(|| serde_json::json!({"permission": permission}).to_string())
}

/// "Working · 12s · Ctrl-C to stop" on stderr while a run waits, so a slow
/// turn does not look hung. Dropping it clears the line.
struct RunActivity {
    shown: Arc<std::sync::Mutex<bool>>,
    task: tokio::task::JoinHandle<()>,
}

/// Holds the progress line off stderr until dropped.
struct PausedActivity<'a>(&'a RunActivity);

impl Drop for PausedActivity<'_> {
    fn drop(&mut self) {
        *self
            .0
            .shown
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
    }
}

impl RunActivity {
    fn start() -> Self {
        const FRAMES: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
        let shown = Arc::new(std::sync::Mutex::new(true));
        let started = Instant::now();
        let styled = std::env::var_os("NO_COLOR").is_none();
        let task = tokio::spawn({
            let shown = shown.clone();
            async move {
                let mut ticks = tokio::time::interval(Duration::from_millis(120));
                for frame in FRAMES.iter().cycle() {
                    ticks.tick().await;
                    let shown = shown
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if *shown {
                        let line = format!(
                            "{frame} Working · {} · Ctrl-C to stop",
                            elapsed_words(started.elapsed())
                        );
                        let mut stderr = io::stderr().lock();
                        let _ = if styled {
                            write!(stderr, "\r\x1b[2K\x1b[2m{line}\x1b[0m")
                        } else {
                            write!(stderr, "\r\x1b[2K{line}")
                        };
                        let _ = stderr.flush();
                    }
                }
            }
        });
        Self { shown, task }
    }

    /// Clear the line until the returned guard drops.
    fn pause(&self) -> PausedActivity<'_> {
        let mut shown = self
            .shown
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *shown {
            let mut stderr = io::stderr().lock();
            let _ = write!(stderr, "\r\x1b[2K");
            let _ = stderr.flush();
        }
        *shown = false;
        PausedActivity(self)
    }
}

impl Drop for RunActivity {
    fn drop(&mut self) {
        self.task.abort();
        std::mem::forget(self.pause());
    }
}

/// `12s`, `3m 05s`.
fn elapsed_words(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    if seconds < 60 {
        format!("{seconds}s")
    } else {
        format!("{}m {:02}s", seconds / 60, seconds % 60)
    }
}

/// Wait for `work` unless Ctrl-C, SIGTERM (a cancelled CI job) or the run's
/// terminal closing comes first. Then the chat's turns, helpers and workflows
/// stop on the server — a run that exits must not leave them working, and
/// spending, unwatched — and the process exits as an interrupted one does. A
/// second Ctrl-C or SIGTERM exits at once; another SIGHUP does not, since a
/// closing terminal's shell sends its jobs a second one (zsh does) right after
/// the terminal's own, before the stop could reach the server.
async fn stop_on_signal<T>(
    client: &haarness_tui::api::ApiClient,
    thread_id: ThreadId,
    goal: bool,
    waited_from: Option<&std::sync::OnceLock<TurnId>>,
    work: impl Future<Output = Result<T>>,
) -> Result<T> {
    let status = tokio::select! {
        result = work => return result,
        status = run_stop_signal(true) => status,
    };
    // A closed terminal fails every write; the stop must still be sent.
    let say = |line: &str| {
        let _ = writeln!(io::stderr(), "{line}");
    };
    say("Stopping…");
    let stop = async {
        if goal {
            // Otherwise the goal would start its next turn on its own.
            let _ = client
                .goal_action(thread_id, &GoalActionRequest::Pause)
                .await;
        }
        let stopped = client.interrupt_session(thread_id, false).await;
        // A run that waited for its commands leaves none of them running.
        if let Some(turn) = waited_from.and_then(std::sync::OnceLock::get) {
            stop_background_commands_client(client, thread_id, *turn).await;
        }
        stopped
    };
    tokio::select! {
        stopped = tokio::time::timeout(Duration::from_secs(10), stop) => match stopped {
            Ok(Ok(())) => say("Stopped. The chat keeps what was done so far."),
            Ok(Err(error)) => say(&format!("Could not stop the chat on the server: {error:#}")),
            Err(_) => say("The server did not confirm the stop in time."),
        },
        _ = run_stop_signal(false) => {}
    }
    haarness_account::renewals::settle(Duration::from_secs(5)).await;
    std::process::exit(status)
}

/// The exit status once Ctrl-C (130), SIGTERM (143) or, with `hangup` for a
/// run at a terminal, SIGHUP (129: the terminal window closed) arrives. A run
/// without a terminal leaves SIGHUP alone, so one started with `nohup` (which
/// never leaves stderr on a terminal) keeps ignoring it.
async fn run_stop_signal(hangup: bool) -> i32 {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let Ok(mut terminate) = signal(SignalKind::terminate()) else {
            let _ = tokio::signal::ctrl_c().await;
            return 130;
        };
        let mut hangup = if hangup && io::stderr().is_terminal() {
            signal(SignalKind::hangup()).ok()
        } else {
            None
        };
        let hung_up = async {
            match &mut hangup {
                Some(hangup) => hangup.recv().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => 130,
            _ = terminate.recv() => 143,
            _ = hung_up => 129,
        }
    }
    #[cfg(not(unix))]
    {
        let _ = hangup;
        let _ = tokio::signal::ctrl_c().await;
        130
    }
}

/// A question's answer when nobody can answer it: its Cancel choice, or a
/// refusal the agent reads.
fn noninteractive_answer(question: &haarness_protocol::PendingQuestionInfo) -> String {
    if question.multiple && question.custom {
        "[]".into()
    } else {
        question
            .choices
            .iter()
            .find(|choice| choice.trim().eq_ignore_ascii_case("cancel"))
            .cloned()
            .unwrap_or_else(|| {
                "Question rejected: this non-interactive run cannot answer questions.".into()
            })
    }
}

async fn resolve_noninteractive_questions_client(
    client: &haarness_tui::api::ApiClient,
    root_thread_id: ThreadId,
    watch: &RunWatch,
) -> Result<()> {
    for question in client
        .pending_questions()
        .await?
        .into_iter()
        .filter(|question| {
            question.thread_id == root_thread_id || question.root_thread_id == Some(root_thread_id)
        })
    {
        let answer = noninteractive_answer(&question);
        watch.notice(
            "The agent asked a question that nobody can answer in this run; it was declined.",
        );
        client
            .reply_question(&question.question_id, QuestionReply { answer })
            .await?;
    }
    Ok(())
}

async fn wait_for_turn_client(
    client: &haarness_tui::api::ApiClient,
    turn_id: TurnId,
    watch: &RunWatch,
) -> Result<()> {
    loop {
        let current = client.turn(turn_id).await?;
        watch.answer(client, current.thread_id).await?;
        if !matches!(current.status, TurnStatus::Queued | TurnStatus::Running) {
            if current.status != TurnStatus::Completed {
                anyhow::bail!(current.error.unwrap_or_else(|| "turn failed".into()));
            }
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn wait_for_goal_client(
    client: &haarness_tui::api::ApiClient,
    thread_id: ThreadId,
    timeout: Duration,
    watch: &RunWatch,
) -> Result<()> {
    let mut idle_since = None;
    let mut last_updated = None;
    loop {
        watch.answer(client, thread_id).await?;
        let state = client
            .goal(thread_id)
            .await?
            .context("goal was cleared before completion")?;
        if !state.status.is_active() {
            return finish_goal_run(&state);
        }
        if last_updated != Some(state.updated_at) {
            last_updated = Some(state.updated_at);
            idle_since = None;
        }
        if client.active_turn(thread_id).await?.is_some() {
            idle_since = None;
        } else {
            let since = idle_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= timeout {
                anyhow::bail!(
                    "goal watcher detached after {}s without a goal update; the server still owns the goal and it can be resumed from this session",
                    timeout.as_secs_f64()
                );
            }
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Reasoning in plain-text output: under a `thinking:` line, dimmed on a
/// terminal, and followed by a blank line so it does not run into the reply.
fn print_reasoning(text: &str) {
    if io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none() {
        println!("\x1b[2mthinking:\n{text}\x1b[0m\n");
    } else {
        println!("thinking:\n{text}\n");
    }
}

async fn print_run_output_client(
    client: &haarness_tui::api::ApiClient,
    thread_id: ThreadId,
    turn_id: TurnId,
    format: RunFormat,
    thinking: bool,
) -> Result<u64> {
    let items = client.items(thread_id).await?;
    let printed_through = items
        .iter()
        .filter(|item| item.turn_id == Some(turn_id))
        .map(|item| item.sequence)
        .max()
        .unwrap_or(0);
    if format == RunFormat::Default && !thinking {
        for output in output_for_turn(items, turn_id) {
            match output {
                TurnOutput::Reply(text) => println!("{text}"),
                TurnOutput::Hook(line) => eprintln!("{line}"),
            }
        }
        return Ok(printed_through);
    }
    for item in items
        .into_iter()
        .filter(|item| item.turn_id == Some(turn_id))
    {
        if format != RunFormat::Json
            && let Some(line) = hook_line(&item.data)
        {
            eprintln!("{line}");
            continue;
        }
        let (kind, text, note) = match item.data {
            ItemData::AssistantMessage { text, note } => ("assistant", text, note),
            ItemData::Reasoning { text, .. } if thinking => ("reasoning", text, false),
            _ => continue,
        };
        if format == RunFormat::Json {
            let mut line = json!({
                "type": kind,
                "threadID": thread_id,
                "turnID": turn_id,
                "text": text,
            });
            if note {
                line["note"] = json!(true);
            }
            println!("{line}");
        } else if kind == "reasoning" {
            print_reasoning(&text);
        } else {
            println!("{text}");
        }
    }
    Ok(printed_through)
}

#[allow(clippy::too_many_arguments)]
async fn settle_cli_subagents_client(
    client: &haarness_tui::api::ApiClient,
    thread_id: ThreadId,
    run_turn: TurnId,
    wait: bool,
    timeout_ms: Option<u64>,
    format: RunFormat,
    thinking: bool,
    printed_through: u64,
    watch: &RunWatch,
) -> Result<()> {
    let active = client.background_tasks(thread_id).await?;
    let parent_turn = client.active_turn(thread_id).await?;
    let commands = background_commands_client(client, thread_id, run_turn).await?;
    if !wait && active.is_empty() && parent_turn.is_none() && commands.running == 0 {
        return Ok(());
    }
    if !wait {
        if !active.is_empty() || parent_turn.is_some() {
            // Completion delivery removes the child from the task registry as
            // soon as its synthetic parent turn is admitted. That follow-up is
            // still background work from a one-shot client's point of view.
            let count = active.len().max(usize::from(parent_turn.is_some()));
            if format == RunFormat::Json {
                println!(
                    "{}",
                    json!({"type":"background_subagent", "status":"detached", "count":count})
                );
            } else {
                eprintln!(
                    "{} background subagent{} continue{} on the Haarness server.",
                    count,
                    if count == 1 { "" } else { "s" },
                    if count == 1 { "s" } else { "" }
                );
            }
        }
        if commands.running > 0 {
            let count = commands.running;
            if format == RunFormat::Json {
                println!(
                    "{}",
                    json!({"type":"background_command", "status":"detached", "count":count})
                );
            } else {
                eprintln!(
                    "{} background command{} keep{} running on the Haarness server.",
                    count,
                    if count == 1 { "" } else { "s" },
                    if count == 1 { "s" } else { "" }
                );
            }
        }
        return Ok(());
    }

    let deadline = timeout_ms.map(|timeout| Instant::now() + Duration::from_millis(timeout));
    loop {
        watch.answer(client, thread_id).await?;
        let tasks = client.background_tasks(thread_id).await?;
        let parent_turn = client.active_turn(thread_id).await?;
        let commands = background_commands_client(client, thread_id, run_turn).await?;
        if tasks.is_empty() && parent_turn.is_none() && commands.settled() {
            break;
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            // A run that stops waiting leaves no command it waited for.
            let stopped = stop_background_commands_client(client, thread_id, run_turn).await;
            let mut parts = Vec::new();
            if !tasks.is_empty() {
                parts.push(format!(
                    "{} subagent{} continue{} on the Haarness server",
                    tasks.len(),
                    if tasks.len() == 1 { "" } else { "s" },
                    if tasks.len() == 1 { "s" } else { "" }
                ));
            }
            if stopped > 0 {
                parts.push(format!(
                    "{stopped} background command{} {} stopped",
                    if stopped == 1 { "" } else { "s" },
                    if stopped == 1 { "was" } else { "were" }
                ));
            }
            if parts.is_empty() {
                anyhow::bail!("background wait timed out");
            }
            anyhow::bail!("background wait timed out; {}", parts.join(", and "));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let mut failures = Vec::new();
    for item in client
        .items(thread_id)
        .await?
        .into_iter()
        .filter(|item| item.sequence > printed_through)
    {
        if format != RunFormat::Json
            && let Some(line) = hook_line(&item.data)
        {
            eprintln!("{line}");
            continue;
        }
        let turn_id = item.turn_id;
        match item.data {
            ItemData::AssistantMessage { text, note } => {
                if format == RunFormat::Json {
                    let mut line = json!({
                        "type":"assistant",
                        "threadID":thread_id,
                        "turnID":turn_id,
                        "text":text,
                    });
                    if note {
                        line["note"] = json!(true);
                    }
                    println!("{line}");
                } else {
                    println!("{text}");
                }
            }
            ItemData::Reasoning { text, .. } if thinking => {
                if format == RunFormat::Json {
                    println!(
                        "{}",
                        json!({
                            "type":"reasoning",
                            "threadID":thread_id,
                            "turnID":turn_id,
                            "text":text,
                        })
                    );
                } else {
                    print_reasoning(&text);
                }
            }
            ItemData::TaskState {
                child_thread_id,
                state,
                ..
            } if state == "failed" => {
                failures.push(format!("subagent {child_thread_id} ended as {state}"));
            }
            _ => {}
        }
    }
    if !failures.is_empty() {
        anyhow::bail!("background subagent failed: {}", failures.join("; "));
    }
    Ok(())
}

/// The agents' commands of a chat a run waits for: those running in the
/// background, and those that ended there and whose end has not reached the
/// chat yet.
struct BackgroundCommands {
    running: usize,
    untold: usize,
}

impl BackgroundCommands {
    fn settled(&self) -> bool {
        self.running == 0 && self.untold == 0
    }
}

/// Stop the chat's commands still running that the turn `since` or a
/// later one started; answers how many it stopped.
async fn stop_background_commands_client(
    client: &haarness_tui::api::ApiClient,
    thread_id: ThreadId,
    since: TurnId,
) -> usize {
    let Ok(commands) = client.shell_commands(thread_id).await else {
        return 0;
    };
    let mut stopped = 0;
    for command in commands
        .iter()
        .filter(|command| command.state.is_live() && command.turn_id.0 >= since.0)
    {
        if client
            .stop_shell_command(thread_id, &command.id)
            .await
            .is_ok()
        {
            stopped += 1;
        }
    }
    stopped
}

/// Turn ids grow with time, so `since` and the turns after it are those a
/// run started, and those its commands' ends started.
async fn background_commands_client(
    client: &haarness_tui::api::ApiClient,
    thread_id: ThreadId,
    since: TurnId,
) -> Result<BackgroundCommands> {
    let commands = client
        .shell_commands(thread_id)
        .await?
        .into_iter()
        .filter(|command| command.turn_id.0 >= since.0)
        .collect::<Vec<_>>();
    let running = commands
        .iter()
        .filter(|command| command.background && command.state.is_live())
        .count();
    let ended = commands
        .iter()
        .filter(|command| !command.state.is_live() && command.delivers_notice)
        .map(|command| format!("<command id=\"{}\"", command.id))
        .collect::<Vec<_>>();
    let untold = if ended.is_empty() {
        0
    } else {
        let items = client.items(thread_id).await?;
        ended
            .iter()
            .filter(|tag| {
                !items.iter().any(|item| {
                    matches!(&item.data, ItemData::UserMessage { text, .. } if text.starts_with(tag.as_str()))
                })
            })
            .count()
    };
    Ok(BackgroundCommands { running, untold })
}

async fn settle_cli_workflows_client(
    client: &haarness_tui::api::ApiClient,
    thread_id: ThreadId,
    wait: bool,
    timeout_ms: Option<u64>,
    format: RunFormat,
    watch: &RunWatch,
) -> Result<()> {
    let active = client
        .workflow_runs(500)
        .await?
        .into_iter()
        .filter(|run| {
            run.definition.launch_thread_id == Some(thread_id)
                && run.status == haarness_protocol::WorkflowRunStatus::Running
        })
        .collect::<Vec<_>>();
    if active.is_empty() {
        return Ok(());
    }
    if !wait {
        if format == RunFormat::Json {
            println!(
                "{}",
                json!({"type":"background", "status":"detached", "count":active.len()})
            );
        } else {
            eprintln!(
                "{} background workflow{} continue{} on the Haarness server.",
                active.len(),
                if active.len() == 1 { "" } else { "s" },
                if active.len() == 1 { "s" } else { "" }
            );
        }
        return Ok(());
    }

    let deadline = timeout_ms.map(|timeout| Instant::now() + Duration::from_millis(timeout));
    let mut failures = Vec::new();
    for run in active {
        let current = loop {
            watch.answer(client, thread_id).await?;
            let current = client.workflow_run(run.id, None).await?;
            if current.status != haarness_protocol::WorkflowRunStatus::Running {
                break current;
            }
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                anyhow::bail!(
                    "background wait timed out; workflow {} continues on the Haarness server (run {})",
                    current.workflow_name,
                    current.id
                );
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        if format == RunFormat::Json {
            println!(
                "{}",
                json!({
                    "type":"workflow",
                    "runID":current.id,
                    "name":&current.workflow_name,
                    "status":current.status,
                    "result":&current.result,
                    "error":&current.error,
                })
            );
        } else {
            eprintln!(
                "Workflow {} finished as {:?}.",
                current.workflow_name, current.status
            );
            if let Some(result) = &current.result {
                match result {
                    serde_json::Value::String(text) if !text.trim().is_empty() => {
                        println!("{text}")
                    }
                    serde_json::Value::Null => {}
                    value => println!("{}", serde_json::to_string_pretty(value)?),
                }
            }
        }
        if current.status != haarness_protocol::WorkflowRunStatus::Completed {
            failures.push(
                current.error.unwrap_or_else(|| {
                    format!("workflow {} did not complete", current.workflow_name)
                }),
            );
        }
    }
    if !failures.is_empty() {
        anyhow::bail!("background workflow failed: {}", failures.join("; "));
    }
    Ok(())
}

const DEFAULT_GOAL_IDLE_TIMEOUT_MS: u64 = 45_000;

fn goal_idle_timeout_from(value: Option<&str>) -> Duration {
    let milliseconds = value
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_GOAL_IDLE_TIMEOUT_MS);
    Duration::from_millis(milliseconds)
}

fn goal_idle_timeout() -> Duration {
    let configured = [
        "HAARNESS_RUN_GOAL_IDLE_TIMEOUT_MS",
        "OPENCODE_RUN_GOAL_IDLE_TIMEOUT_MS",
    ]
    .into_iter()
    .find_map(|name| std::env::var(name).ok());
    goal_idle_timeout_from(configured.as_deref())
}

fn finish_goal_run(state: &GoalState) -> Result<()> {
    let reason = state
        .paused_reason
        .as_deref()
        .or(state.last_reason.as_deref());
    match state.status {
        GoalStatus::Complete => {
            eprintln!(
                "Goal complete ({} tokens, {} turns, {}s): {}",
                state.tokens_used, state.turns_used, state.time_used_seconds, state.goal
            );
            Ok(())
        }
        GoalStatus::Paused => anyhow::bail!(
            "goal paused before completion{}",
            reason
                .map(|reason| format!(": {reason}"))
                .unwrap_or_default()
        ),
        GoalStatus::Blocked => anyhow::bail!(
            "goal blocked{}",
            reason
                .map(|reason| format!(": {reason}"))
                .unwrap_or_default()
        ),
        GoalStatus::UsageLimited => anyhow::bail!("goal stopped at the provider usage limit"),
        GoalStatus::BudgetLimited => anyhow::bail!(
            "goal stopped at its token budget ({} / {} tokens)",
            state.tokens_used,
            state.token_budget.unwrap_or_default()
        ),
        GoalStatus::Cleared => anyhow::bail!("goal was cleared before completion"),
        GoalStatus::Active => anyhow::bail!("goal watcher stopped while the goal was active"),
    }
}

/// What a run prints of its turn, in order: the agent's replies, and a line
/// for each time a hook sent the agent back to work.
#[derive(Debug, PartialEq)]
enum TurnOutput {
    Reply(String),
    Hook(String),
}

fn output_for_turn(items: Vec<haarness_protocol::Item>, turn_id: TurnId) -> Vec<TurnOutput> {
    items
        .into_iter()
        .filter(|item| item.turn_id == Some(turn_id))
        .filter_map(|item| match hook_line(&item.data) {
            Some(line) => Some(TurnOutput::Hook(line)),
            None => match item.data {
                // A note before a call prints in its place, as the
                // transcript shows it.
                ItemData::AssistantMessage { text, .. } => Some(TurnOutput::Reply(text)),
                _ => None,
            },
        })
        .collect()
}

/// The line a run writes to stderr for a hook's message that sent the agent
/// back to work: the event and its feedback on one line, cut at 200
/// characters, without the escape sequences a coloured hook output carries
/// and with any other control or direction character spelled out.
fn hook_line(data: &ItemData) -> Option<String> {
    let ItemData::UserMessage {
        text,
        hook: Some(event),
        ..
    } = data
    else {
        return None;
    };
    let feedback = haarness_protocol::without_escapes(haarness_protocol::hook_feedback(text))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let shown: String = feedback.chars().take(200).collect();
    let cut = if shown.len() < feedback.len() {
        "…"
    } else {
        ""
    };
    Some(terminal_safe(&format!("{event} hook: {shown}{cut}"), false))
}

struct ComposedRuntimeSources {
    file_config: FileConfig,
    json_layers: jsonconfig::JsonLayers,
    skill_roots: Vec<(PathBuf, bool, Option<PathBuf>)>,
    workflow_catalog: WorkflowCatalog,
    project_context: String,
    runtime_config: haarness_core::RuntimeConfig,
}

/// Fills in the text of the skills each agent starts with (`skills`) from
/// `skills`, leaving out any that `rules(agent)`, the rules the agent's
/// calls meet, refuse by name (see
/// [`haarness_core::definitions::preload_skills`]). Every place that hands
/// agents to the runtime does this, so an agent reads the same however its
/// definitions were last loaded.
pub(crate) fn preload_agent_skills(
    agents: &mut [haarness_core::CustomAgent],
    skills: &dyn SkillRegistry,
    rules: &dyn Fn(&haarness_core::CustomAgent) -> haarness_core::PermissionEngine,
) {
    for agent in agents {
        let rules = rules(agent);
        // A fault reading one agent's skills (a bug, not a bad file) leaves
        // that agent without them, never the server without its agents.
        let read = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            haarness_core::definitions::preload_skills(agent, skills, &rules);
        }));
        if read.is_err() {
            agent.preloaded.clear();
            tracing::error!(agent = %agent.id, "the skills this agent lists could not be read; it starts without them");
        }
    }
}

/// [`preload_agent_skills`] for the agents of `config`, judged by its rules
/// as its turns are.
fn preload_configured_agents(
    config: &mut haarness_core::RuntimeConfig,
    skills: &dyn SkillRegistry,
) {
    let mut agents = std::mem::take(&mut config.custom_agents);
    preload_agent_skills(&mut agents, skills, &|agent| config.agent_rules(agent));
    config.custom_agents = agents;
}

fn compose_runtime_sources(
    paths: &Paths,
    workspace: &Path,
    trust: bool,
    yolo: bool,
    persisted_rules: Vec<haarness_core::PermissionRule>,
    reject_json_errors: bool,
) -> Result<ComposedRuntimeSources> {
    let _profile = haarness_profiles::configuration_lock(&paths.data)?;
    let mut file_config = load_config(paths, workspace, trust)?;
    let config_dir = paths
        .config
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let home = haarness_protocol::home_dir();
    let plugin_roots =
        plugins::all_enabled_roots(&paths.data, paths.config_dir(), workspace, trust);
    let mut json_layers = jsonconfig::load_layers(
        &config_dir,
        home.as_deref(),
        workspace,
        trust,
        &plugin_roots,
    );
    if reject_json_errors && !json_layers.errors.is_empty() {
        anyhow::bail!(json_layers.errors.join("; "));
    }
    file_config.mcp.extend(json_layers.mcp.clone());
    file_config.base_mcp.clone_from(&json_layers.base_mcp);
    if let Some(overrides) = capability_state::load(paths, workspace, trust)?.get("mcp") {
        for (name, enabled) in overrides {
            if let Some(entry) = file_config.mcp.get_mut(name) {
                entry.enabled = *enabled;
            }
        }
    }

    let skill_roots = skill_roots(paths, workspace, trust, &file_config);
    // Remote skill caches are runtime data, so their slash commands are
    // discovered here rather than by the configuration layer.
    let remote_cache = remote_skill_cache(paths);
    for (root, _, _) in skill_roots
        .iter()
        .filter(|(root, _, _)| root.starts_with(&remote_cache))
    {
        jsonconfig::discover_skill_commands(
            &mut json_layers.commands,
            &mut json_layers.notices,
            root,
            None,
        );
    }

    let mut workflow_catalog =
        WorkflowCatalog::for_workspace_with_config_dir(workspace, Some(paths.config_dir()))
            .with_project_config(trust);
    for root in &plugin_roots {
        let fallback = root
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("plugin");
        workflow_catalog = workflow_catalog.with_plugin_mount(root, fallback);
    }
    let project_context = json_layers.instructions.clone().unwrap_or_default();
    let mut runtime_config = runtime_config(
        &file_config,
        json_layers.rules.clone(),
        persisted_rules,
        yolo,
    )?;
    runtime_config.auto_review = json_layers.auto_review.clone();
    runtime_config.global_rules = json_layers.global_rules().to_vec();
    runtime_config.disabled_agents = capability_state::disabled(paths, workspace, trust, "agent")?;
    runtime_config
        .disabled_agents
        .extend(json_layers.disabled_agents.clone());
    runtime_config.prompts = prompt_files::load(&config_dir, workspace);
    runtime_config.output_style = load_output_style(
        &config_dir,
        workspace,
        trust,
        file_config
            .defaults
            .as_ref()
            .and_then(|defaults| defaults.output_style.as_deref()),
    )?;
    runtime_config.base_rules.insert(
        0,
        haarness_core::PermissionRule {
            pattern: format!(
                "external_directory:{}/tool-output/*",
                haarness_core::literal_path(
                    &dunce::canonicalize(&paths.data)
                        .unwrap_or_else(|_| paths.data.clone())
                        .to_string_lossy()
                )
            ),
            decision: haarness_core::PermissionDecision::Allow,
        },
    );
    runtime_config.read_roots = skill_roots
        .iter()
        .filter_map(|(path, _, _)| dunce::canonicalize(path).ok())
        .collect();
    runtime_config.read_roots.extend(
        plugins::all_enabled_roots(&paths.data, paths.config_dir(), workspace, trust)
            .into_iter()
            .filter_map(|path| dunce::canonicalize(&path).ok()),
    );
    runtime_config.read_roots.sort();
    runtime_config.read_roots.dedup();
    runtime_config.commands.clone_from(&json_layers.commands);
    let disabled_skills = capability_state::disabled(paths, workspace, trust, "skill")?;
    runtime_config
        .commands
        .retain(|command| !disabled_skills.contains(&command.name));
    memory_settings::load(&management::memory_root_for(paths, workspace))
        .apply(&mut runtime_config);
    runtime_config.custom_agents.clone_from(&json_layers.agents);
    Ok(ComposedRuntimeSources {
        file_config,
        json_layers,
        skill_roots,
        workflow_catalog,
        project_context,
        runtime_config,
    })
}

fn load_output_style(
    config_dir: &Path,
    workspace: &Path,
    trust: bool,
    selected: Option<&str>,
) -> Result<Option<haarness_core::OutputStyle>> {
    let Some(id) = selected.map(str::trim).filter(|id| !id.is_empty()) else {
        return Ok(None);
    };
    if id == "none" {
        return Ok(None);
    }
    if !id
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
    {
        anyhow::bail!("defaults.output_style must be a simple style name");
    }
    // The system folder's style is the lowest candidate: a global or project
    // style of the same name replaces it.
    let mut candidates = layout::SystemFolder::for_workspace(workspace)
        .and_then(|base| base.entry(&format!("output-styles/{id}.md")))
        .into_iter()
        .collect::<Vec<_>>();
    candidates.push(config_dir.join("output-styles").join(format!("{id}.md")));
    if trust {
        candidates.push(
            workspace
                .join(".haarness/output-styles")
                .join(format!("{id}.md")),
        );
    }
    let instructions = candidates
        .into_iter()
        .rev()
        .find_map(|path| fs::read_to_string(path).ok())
        .or_else(|| {
            Some(match id {
                "concise" => "Lead with the outcome. Be concise and use only the formatting needed for clarity.",
                "explanatory" => "Explain the result in plain language, include the important reasoning, and define unfamiliar technical terms.",
                "formal" => "Use precise, professional prose with explicit assumptions, evidence, and remaining limitations.",
                "minimal" => "Return only the requested result and essential caveats. Avoid preamble, repetition, and optional detail.",
                _ => return None,
            }.to_owned())
        })
        .ok_or_else(|| anyhow::anyhow!(
            "unknown output style '{id}'; add {id}.md under output-styles or choose concise, explanatory, formal, or minimal"
        ))?;
    if instructions.trim().is_empty() {
        anyhow::bail!("output style '{id}' is empty");
    }
    Ok(Some(haarness_core::OutputStyle {
        id: id.to_owned(),
        instructions,
    }))
}

struct HotReloadCandidate {
    disabled_skills: Vec<String>,
    providers: Arc<dyn ProviderRegistry>,
    provider_definitions: HashMap<String, String>,
    tools: Arc<dyn ToolRegistry>,
    project_context: String,
    runtime_config: haarness_core::RuntimeConfig,
    hooks: Option<Arc<dyn haarness_core::HookPort>>,
    skill_roots: Vec<(PathBuf, bool, Option<PathBuf>)>,
    workflow_catalog: Arc<WorkflowCatalog>,
    mcp: Arc<NativeMcpRegistry>,
    lsp: haarness_language::LspConfig,
    formatter: haarness_language::FormatterConfig,
    memory_context: String,
    notices: Vec<String>,
    /// Logged as warnings (see `jsonconfig::JsonLayers::warnings`).
    warnings: Vec<String>,
    watch: ReloadWatch,
}

/// Configuration-dependent sources the hot-reload fingerprint must watch in
/// addition to the fixed set: Claude Code roots once a compatibility toggle
/// is on, and files named by `instructions` entries.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct ReloadWatch {
    claude: ClaudeCompat,
    instruction_files: Vec<PathBuf>,
    /// Folders that hold only agent definitions (`…/agents`, `…/agent`), so
    /// the scan can tell an edit to them apart from every other source.
    agent_directories: Vec<PathBuf>,
}

impl ReloadWatch {
    fn from_layers(layers: &jsonconfig::JsonLayers) -> Self {
        Self {
            claude: claude_compat(&layers.native),
            instruction_files: layers.instruction_files.clone(),
            // A plugin may name any folder for its agents; only a folder
            // called `agents` or `agent` is known to hold nothing else.
            agent_directories: layers
                .agent_directories
                .iter()
                .filter(|directory| {
                    directory
                        .file_name()
                        .is_some_and(|name| name == "agents" || name == "agent")
                })
                .cloned()
                .collect(),
        }
    }
}

/// What a hot-reload source scan saw: a digest of every runtime source, and
/// one of every source except what lies in agent definition folders. Two
/// scans that differ only in `all` differ only in agent definitions.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct SourceFingerprint {
    all: String,
    without_agents: String,
}

struct HotReloadController {
    browser: Arc<haarness_server::browser::BrowserBroker>,
    initial_fingerprint: SourceFingerprint,
    digests: parking_lot::Mutex<SourceDigests>,
    watch: parking_lot::RwLock<ReloadWatch>,
    paths: Paths,
    workspace: PathBuf,
    trust: bool,
    yolo: bool,
    store: Arc<SqliteStore>,
    runtime: Arc<AgentRuntime>,
    skills: Arc<FilesystemSkillRegistry>,
    mcp: Arc<NativeMcpRegistry>,
    workflows: Arc<WorkflowCoordinator>,
    management: Arc<management::ManagementService>,
    language: Arc<haarness_language::LanguageService>,
    scheduler: Scheduler,
    /// The live generation's providers, by id, as [`provider_fingerprints`]
    /// tells them apart.
    provider_definitions: parking_lot::Mutex<HashMap<String, String>>,
}

impl HotReloadController {
    async fn candidate(&self) -> Result<HotReloadCandidate> {
        let persisted_rules = haarness_core::ThreadRepository::load_permission_rules(
            self.store.as_ref(),
            &self.workspace.display().to_string(),
        )
        .await
        .unwrap_or_default();
        let mut sources = compose_runtime_sources(
            &self.paths,
            &self.workspace,
            self.trust,
            self.yolo,
            persisted_rules,
            true,
        )?;
        let (auth, fence) =
            key_addresses::current(&self.paths, &self.workspace, &sources.file_config)?;
        let credentials = resolved_credentials(&auth);
        validate_provider_definitions(&sources.file_config)?;
        let (instances, disabled_providers) =
            provider_instances(&sources.file_config, &credentials, &fence);
        // Its model lists load once it is live, as at start (see below). A
        // provider defined as before is the live one, lists and all: a
        // reload (an instructions edit, a hook added) no longer forgets every
        // list, which left Haarness Cloud with none until it was fetched again.
        let mut registry = NativeProviderRegistry::with_providers_and_store(
            instances,
            &disabled_providers,
            Arc::new(CredentialStore::new(self.paths.auth.clone())),
            &fence.providers(),
        )
        .await
        .with_stream_limits(&stream_limits(&sources.file_config));
        let provider_definitions =
            provider_fingerprints(&sources.file_config, &auth, &registry, &fence);
        let live = self.runtime.providers();
        {
            let known = self.provider_definitions.lock();
            for (id, definition) in &provider_definitions {
                if known.get(id) == Some(definition)
                    && let Some(provider) = live.get(id)
                {
                    registry.insert(provider);
                }
            }
        }
        let providers: Arc<dyn ProviderRegistry> = Arc::new(registry);
        let (candidate_mcp, mcp_starts) = compose_mcp(
            &self.paths,
            &self.workspace,
            &sources.file_config,
            Some(&self.mcp),
        );
        let candidate_skills = FilesystemSkillRegistry::new_scoped(sources.skill_roots.clone());
        let disabled_skills =
            capability_state::disabled(&self.paths, &self.workspace, self.trust, "skill")?;
        candidate_skills.set_disabled(disabled_skills.clone());
        preload_configured_agents(&mut sources.runtime_config, &candidate_skills);
        let skill_infos = candidate_skills.discover().await.unwrap_or_default();
        let tools: Arc<dyn ToolRegistry> = Arc::new(
            NativeToolRegistry::with_workflows_and_scheduler(
                self.workspace.clone(),
                Some(self.mcp.clone()),
                Some(self.skills.clone()),
                skill_infos,
                self.workflows.clone(),
                self.scheduler.clone(),
                self.trust,
            )
            .with_browser(self.browser.clone())
            .with_management(self.management.clone())
            .with_language(self.language.clone())
            .with_tools(computer_use(&self.paths).tools())
            .with_claude_instructions(claude_compat(&sources.file_config).project.instructions()),
        );
        let hooks = (!sources.json_layers.hooks.is_empty()).then(|| {
            Arc::new(haarness_server::ConfiguredHooks::new(
                sources.json_layers.hooks.clone(),
                self.workspace.clone(),
            )) as Arc<dyn haarness_core::HookPort>
        });
        let extensions = extensions::load(&self.paths, &self.workspace, self.trust).await?;
        let tools = extensions.wrap_tools(tools).await?;
        let hooks = if extensions.names().is_empty() {
            hooks
        } else {
            Some(extensions.wrap_hooks(hooks))
        };
        extensions
            .notify_config(&extensions::config_summary(
                &self.workspace,
                &sources.json_layers,
                &sources.runtime_config,
                &extensions,
            ))
            .await;
        let mut notices = sources.json_layers.notices.clone();
        notices.extend(config_specs::startup_notices(
            &self.paths,
            &self.workspace,
            self.trust,
        ));
        let memory_context = self.management.memory_index()?;
        report_mcp_starts(mcp_starts);
        Ok(HotReloadCandidate {
            disabled_skills,
            providers,
            provider_definitions,
            tools,
            project_context: sources.project_context,
            runtime_config: sources.runtime_config,
            hooks,
            skill_roots: sources.skill_roots,
            workflow_catalog: Arc::new(sources.workflow_catalog),
            mcp: candidate_mcp,
            lsp: sources.file_config.lsp.unwrap_or_default(),
            formatter: sources.file_config.formatter.unwrap_or_default(),
            memory_context,
            watch: ReloadWatch::from_layers(&sources.json_layers),
            notices,
            warnings: sources.json_layers.warnings.clone(),
        })
    }

    fn apply(&self, candidate: &HotReloadCandidate) -> bool {
        let applied = self.apply_components(candidate);
        if applied {
            *self.watch.write() = candidate.watch.clone();
            self.provider_definitions
                .lock()
                .clone_from(&candidate.provider_definitions);
        }
        applied
    }

    fn apply_components(&self, candidate: &HotReloadCandidate) -> bool {
        let skills = self.skills.clone();
        let disabled_skills = candidate.disabled_skills.clone();
        let skill_roots = candidate.skill_roots.clone();
        let mcp = self.mcp.clone();
        let candidate_mcp = candidate.mcp.clone();
        let workflows = self.workflows.clone();
        let workflow_catalog = candidate.workflow_catalog.clone();
        let language = self.language.clone();
        let lsp = candidate.lsp.clone();
        let formatter = candidate.formatter.clone();
        let runtime = self.runtime.clone();
        let memory_context = candidate.memory_context.clone();
        self.runtime.replace_components_when_idle(
            candidate.providers.clone(),
            candidate.tools.clone(),
            candidate.project_context.clone(),
            candidate.runtime_config.clone(),
            candidate.hooks.clone(),
            move || {
                skills.replace_scoped_roots(skill_roots);
                skills.set_disabled(disabled_skills);
                mcp.replace_from(&candidate_mcp);
                workflows.replace_catalog(workflow_catalog);
                language.replace_config(lsp, formatter);
                runtime.set_memory_context(memory_context);
            },
        )
    }

    /// Only agent definition files changed while work is running. Running
    /// turns keep the definitions they were admitted with, so the new ones
    /// can apply to the next turn without waiting for every chat to go idle.
    /// A candidate that skipped an agent file (frontmatter that does not
    /// parse) waits for idle like any other change.
    fn apply_agents_in_place(&self, candidate: &HotReloadCandidate) -> bool {
        if candidate
            .notices
            .iter()
            .any(|notice| notice.starts_with("skipped agent "))
        {
            return false;
        }
        self.runtime
            .replace_custom_agents(candidate.runtime_config.custom_agents.clone());
        *self.watch.write() = candidate.watch.clone();
        tracing::info!(
            "config: agent definitions changed; new turns use them, running turns keep theirs"
        );
        if let Some(hooks) = candidate.hooks.clone() {
            let detail = json!({"source": "reload", "cwd": self.workspace});
            tokio::spawn(async move {
                hooks.config_change(&detail).await;
            });
        }
        self.runtime.events().publish(
            "assets.updated",
            None,
            None,
            None,
            json!({"resource":"agent","action":"reload"}),
        );
        true
    }

    async fn run(self, shutdown: tokio_util::sync::CancellationToken) {
        let mut observed = self.initial_fingerprint.clone();
        // The sources the live generation was composed from.
        let mut applied = self.initial_fingerprint.clone();
        let mut settle_since = None;
        let mut pending: Option<HotReloadCandidate> = None;
        let mut queued = false;
        let mut scan_error: Option<String> = None;
        let mut interval = tokio::time::interval(Duration::from_millis(250));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                _ = interval.tick() => {}
            }
            let fingerprint = match runtime_source_fingerprint(&self) {
                Ok(fingerprint) => {
                    if scan_error.take().is_some() {
                        tracing::info!("hot reload source scan recovered");
                    }
                    fingerprint
                }
                Err(error) => {
                    // An unreadable source fails every poll until it is
                    // fixed. Warn when the failure changes, not 4 times a second.
                    let message = format!("{error:#}");
                    if scan_error.as_deref() == Some(message.as_str()) {
                        tracing::debug!(%error, "hot reload source scan failed");
                    } else {
                        tracing::warn!(%error, "hot reload source scan failed; repeats are logged at debug level");
                        scan_error = Some(message);
                    }
                    continue;
                }
            };
            if fingerprint != observed {
                observed = fingerprint;
                settle_since = Some(Instant::now());
                pending = None;
                queued = false;
                continue;
            }
            if pending.is_none()
                && settle_since.is_some_and(|since| since.elapsed() >= Duration::from_millis(200))
            {
                if observed == applied {
                    // The sources settled back on the live generation (an
                    // edit undone, a scratch file come and gone): no reload.
                    settle_since = None;
                    continue;
                }
                // A fault while composing (a bug, not a bad file) rejects the
                // generation as an invalid one would: the live one stays and
                // the next edit is read again. The panic hook logged where.
                let composed = futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(
                    self.candidate(),
                ))
                .await
                .unwrap_or_else(|panic| {
                    let message = panic
                        .downcast_ref::<String>()
                        .map(String::as_str)
                        .or_else(|| panic.downcast_ref::<&str>().copied())
                        .unwrap_or("no message");
                    Err(anyhow::anyhow!(
                        "composing the configuration stopped on an internal error ({message})"
                    ))
                });
                match composed {
                    Ok(candidate) => pending = Some(candidate),
                    Err(error) => {
                        tracing::warn!(%error, "configuration hot reload rejected; retaining last-known-good generation");
                        self.runtime.events().publish(
                            "configuration.reload_failed",
                            None,
                            None,
                            None,
                            json!({"error": concise_reload_error(&error)}),
                        );
                        settle_since = None;
                    }
                }
            }
            let Some(candidate) = pending.as_ref() else {
                continue;
            };
            if runtime_source_fingerprint(&self).is_ok_and(|current| current != observed) {
                pending = None;
                settle_since = Some(Instant::now());
                continue;
            }
            let agents_only = observed.without_agents == applied.without_agents;
            if self.apply(candidate) {
                applied = observed.clone();
                // The new providers' lists start loading now; a read waits
                // for one with nothing to show, and the rest announce
                // themselves when they come.
                let runtime = self.runtime.clone();
                tokio::spawn(async move {
                    haarness_server::models::catalog(
                        &runtime,
                        haarness_server::models::Wait::Start(Duration::ZERO),
                    )
                    .await;
                });
                for notice in &candidate.notices {
                    tracing::info!("config: {notice}");
                }
                for warning in &candidate.warnings {
                    tracing::warn!("config: {warning}");
                }
                if let Some(hooks) = candidate.hooks.clone() {
                    let detail = json!({"source": "reload", "cwd": self.workspace});
                    tokio::spawn(async move {
                        hooks.config_change(&detail).await;
                    });
                }
                self.runtime.events().publish(
                    "configuration.reloaded",
                    None,
                    None,
                    None,
                    json!({"status":"applied"}),
                );
                self.runtime.events().publish(
                    "assets.updated",
                    None,
                    None,
                    None,
                    json!({"resource":"configuration","action":"reload"}),
                );
                pending = None;
                settle_since = None;
                queued = false;
            } else if agents_only && self.apply_agents_in_place(candidate) {
                applied = observed.clone();
                pending = None;
                settle_since = None;
                queued = false;
            } else if !queued {
                self.runtime.events().publish(
                    "configuration.reload_queued",
                    None,
                    None,
                    None,
                    json!({"status":"waiting_for_idle"}),
                );
                queued = true;
            }
        }
    }
}

fn concise_reload_error(error: &anyhow::Error) -> String {
    let text = format!("{error:#}");
    text.chars().take(1_000).collect()
}

fn runtime_source_fingerprint(controller: &HotReloadController) -> Result<SourceFingerprint> {
    let watch = controller.watch.read().clone();
    runtime_source_fingerprint_for(
        &controller.paths,
        &controller.workspace,
        controller.trust,
        &controller.management.memory_root(),
        &watch,
        &mut controller.digests.lock(),
    )
}

/// What Haarness reads from the system folder, which hot reload watches as it
/// does the global folder's.
const SYSTEM_CONFIG_ENTRIES: [&str; 14] = [
    "haarness.json",
    "haarness.jsonc",
    "opencode.json",
    "opencode.jsonc",
    "AGENTS.md",
    "commands",
    "command",
    "agents",
    "agent",
    "skills",
    "skill",
    "output-styles",
    "prompts",
    "plugins/local",
];

/// The Claude Code files and folders a reload watches, each where the
/// toggles that cover it say to: the person's in `~/.claude` itself, and a
/// project's in each project folder and its `.claude`.
fn claude_watch_roots(
    claude: &ClaudeCompat,
    home: Option<&Path>,
    workspace: &Path,
) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let mut add = |toggles: &ClaudeCodeCompatibility, folder: &Path, instructions: &[&str]| {
        if toggles.instructions() {
            roots.extend(instructions.iter().map(|name| folder.join(name)));
        }
        for (on, name) in [
            (toggles.agents(), ".claude/agents"),
            (toggles.commands(), ".claude/commands"),
            (toggles.skills(), ".claude/skills"),
        ] {
            if on {
                roots.push(folder.join(name));
            }
        }
    };
    if let Some(home) = home {
        add(&claude.person, home, &[".claude/CLAUDE.md"]);
    }
    for directory in layout::project_directories(workspace) {
        add(
            &claude.project,
            &directory,
            &[
                "CLAUDE.md",
                "AGENTS.local.md",
                "CLAUDE.local.md",
                "CONTEXT.md",
                "CONTEXT.local.md",
                ".claude/CLAUDE.md",
                ".claude/CLAUDE.local.md",
            ],
        );
    }
    roots
}

/// A digest of the content of every runtime source. It changes only when a
/// source's content does: timestamps, folder metadata, editor scratch files
/// and OAuth token refreshes leave it alone.
fn runtime_source_fingerprint_for(
    paths: &Paths,
    workspace: &Path,
    trust: bool,
    memory_root: &Path,
    watch: &ReloadWatch,
    digests: &mut SourceDigests,
) -> Result<SourceFingerprint> {
    let config_dir = paths
        .config
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let mut roots = vec![
        paths.config.clone(),
        paths.auth.clone(),
        paths.skills.clone(),
        memory_root.to_path_buf(),
        paths.data.join("plugins/installed.json"),
        paths.data.join("plugins/local"),
        config_dir.join("haarness.json"),
        config_dir.join("haarness.jsonc"),
        config_dir.join("opencode.json"),
        config_dir.join("opencode.jsonc"),
        config_dir.join("AGENTS.md"),
        config_dir.join("commands"),
        config_dir.join("command"),
        config_dir.join("agents"),
        config_dir.join("output-styles"),
        config_dir.join("prompts"),
        config_dir.join("extensions.json"),
        config_dir.join("extensions"),
    ];
    if let Some(base) = crate::layout::system_config_dir() {
        roots.extend(SYSTEM_CONFIG_ENTRIES.iter().map(|name| base.join(name)));
    }
    roots.extend(capability_state::sources(paths, workspace, trust));
    for name in [
        "haarness.json",
        "haarness.jsonc",
        "opencode.json",
        "opencode.jsonc",
        "AGENTS.md",
    ] {
        roots.push(workspace.join(name));
    }
    for name in [".haarness", ".opencode", ".agents"] {
        roots.push(workspace.join(name));
    }
    if let Some(home) = haarness_protocol::home_dir() {
        roots.extend([
            home.join(".agents/skills"),
            home.join(".opencode/commands"),
            home.join(".opencode/agents"),
            home.join(".opencode/skills"),
        ]);
    }
    roots.extend(plugins::all_enabled_roots(
        &paths.data,
        paths.config_dir(),
        workspace,
        trust,
    ));
    let extensions = extensions::sources(paths, workspace, trust)?;
    if extensions.enabled {
        for entry in extensions.entries.iter().filter(|entry| entry.enabled) {
            extensions::watch_sources(&entry.source, &mut roots)?;
        }
    }
    roots.push(config_dir.join("plugins/local"));
    roots.push(config_dir.join("agent"));
    roots.extend(watch.instruction_files.iter().cloned());
    roots.extend(claude_watch_roots(
        &watch.claude,
        haarness_protocol::home_dir().as_deref(),
        workspace,
    ));
    for directory in layout::project_directories(workspace) {
        for name in [
            "haarness.json",
            "haarness.jsonc",
            "opencode.json",
            "opencode.jsonc",
            ".haarness",
            ".opencode",
            ".agents",
            "AGENTS.md",
        ] {
            roots.push(directory.join(name));
        }
    }
    roots.sort();
    roots.dedup();
    let mut scan = SourceScan {
        auth: &paths.auth,
        previous: &digests.files,
        next: HashMap::new(),
        hasher: Sha256::new(),
        without_agents: Sha256::new(),
        agent_directories: &watch.agent_directories,
    };
    for root in roots {
        fingerprint_path(&root, 0, &mut scan)?;
    }
    let SourceScan {
        next,
        mut hasher,
        mut without_agents,
        ..
    } = scan;
    // A local runtime started or quit after this server began (LM Studio's
    // server is usually started by hand) changes the providers on offer.
    let listening = local_runtimes_listening();
    hasher.update(listening.as_bytes());
    without_agents.update(listening.as_bytes());
    digests.files = next;
    Ok(SourceFingerprint {
        all: format!("{:x}", hasher.finalize()),
        without_agents: format!("{:x}", without_agents.finalize()),
    })
}

/// Which local model runtimes accept connections where they listen (Ollama
/// on 11434 or where `OLLAMA_HOST` says, LM Studio on 1234), checked at
/// most every few seconds: a refused connection on this computer answers at
/// once and sends nothing to a runtime that is up.
fn local_runtimes_listening() -> String {
    static LAST: parking_lot::Mutex<Option<(Instant, String)>> = parking_lot::Mutex::new(None);
    let mut last = LAST.lock();
    if let Some((at, listening)) = last.as_ref()
        && at.elapsed() < Duration::from_secs(3)
    {
        return listening.clone();
    }
    let listening = [
        ("ollama", haarness_providers::ollama_url()),
        ("lmstudio", "http://127.0.0.1:1234".to_owned()),
    ]
    .into_iter()
    .filter(|(_, url)| accepts_connections(url, Duration::from_millis(100)))
    .map(|(name, _)| name)
    .collect::<Vec<_>>()
    .join(",");
    *last = Some((Instant::now(), listening.clone()));
    listening
}

/// Files larger than this stand in by size and timestamp instead of being
/// reread on each change.
const SOURCE_DIGEST_LIMIT: u64 = 1024 * 1024;

/// Content digests from the previous source scan, so the 250 ms poll rereads
/// only files whose metadata changed.
#[derive(Default)]
struct SourceDigests {
    files: HashMap<PathBuf, (FileStamp, [u8; 32])>,
}

/// Metadata that changes whenever a file's content may have.
#[derive(Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
    /// Device, inode and status-change time: an atomic replace or a rewrite
    /// within the timestamp's resolution still differs.
    #[cfg(unix)]
    node: (u64, u64, i64, i64),
}

impl FileStamp {
    fn of(metadata: &fs::Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt as _;
        Self {
            len: metadata.len(),
            modified: metadata.modified().ok(),
            #[cfg(unix)]
            node: (
                metadata.dev(),
                metadata.ino(),
                metadata.ctime(),
                metadata.ctime_nsec(),
            ),
        }
    }
}

struct SourceScan<'a> {
    auth: &'a Path,
    previous: &'a HashMap<PathBuf, (FileStamp, [u8; 32])>,
    next: HashMap<PathBuf, (FileStamp, [u8; 32])>,
    hasher: Sha256,
    /// The same digest without anything inside an agent definition folder.
    without_agents: Sha256,
    agent_directories: &'a [PathBuf],
}

impl SourceScan<'_> {
    /// Adds `bytes` for `path` to the digests it belongs to.
    fn update(&mut self, path: &Path, bytes: impl AsRef<[u8]>) {
        self.hasher.update(bytes.as_ref());
        if !self
            .agent_directories
            .iter()
            .any(|directory| path != directory && path.starts_with(directory))
        {
            self.without_agents.update(bytes.as_ref());
        }
    }

    fn digest(&mut self, path: &Path, metadata: &fs::Metadata) -> Result<[u8; 32]> {
        let stamp = FileStamp::of(metadata);
        let digest = match self.previous.get(path) {
            Some((previous, digest)) if *previous == stamp => *digest,
            _ if metadata.len() > SOURCE_DIGEST_LIMIT => {
                let mut hasher = Sha256::new();
                hasher.update(metadata.len().to_le_bytes());
                if let Some(modified) = stamp
                    .modified
                    .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
                {
                    hasher.update(modified.as_nanos().to_le_bytes());
                }
                hasher.finalize().into()
            }
            _ => match fs::read(path) {
                Ok(bytes) if path == self.auth => Sha256::digest(auth_reload_inputs(&bytes)).into(),
                Ok(bytes) => Sha256::digest(&bytes).into(),
                // Removed after it was listed; the next scan sees it gone.
                Err(error) if error.kind() == io::ErrorKind::NotFound => [0; 32],
                Err(error) => {
                    return Err(error).with_context(|| format!("reading {}", path.display()));
                }
            },
        };
        self.next.insert(path.to_path_buf(), (stamp, digest));
        Ok(digest)
    }
}

fn fingerprint_path(path: &Path, depth: usize, scan: &mut SourceScan<'_>) -> Result<()> {
    scan.update(path, path.as_os_str().to_string_lossy().as_bytes());
    if depth > 24 {
        return Ok(());
    }
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            scan.update(path, [0]);
            return Ok(());
        }
        Err(error) => return Err(error).with_context(|| format!("inspecting {}", path.display())),
    };
    if metadata.file_type().is_symlink() {
        scan.update(path, [1]);
        if let Ok(target) = fs::read_link(path) {
            scan.update(path, target.as_os_str().to_string_lossy().as_bytes());
        }
        return Ok(());
    }
    if metadata.is_file() {
        scan.update(path, [2]);
        let digest = scan.digest(path, &metadata)?;
        scan.update(path, digest);
        return Ok(());
    }
    if !metadata.is_dir() {
        return Ok(());
    }
    // A folder contributes its entries, not its own metadata, which changes
    // whenever any entry comes or goes.
    scan.update(path, [3]);
    let mut children = fs::read_dir(path)
        .with_context(|| format!("listing {}", path.display()))?
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .filter(|path| !ignored_source(path))
        .collect::<Vec<_>>();
    children.sort();
    for child in children {
        fingerprint_path(&child, depth + 1, scan)?;
    }
    Ok(())
}

/// Entries the source scan skips: tool caches, and the scratch and backup
/// files editors write around a save (Vim swap files and its `4913` write
/// probe, Emacs lock and autosave files, `~` backups, JetBrains safe-write
/// temporaries, Finder metadata), and the stamp of automatic update rounds.
/// None of them configures anything.
fn ignored_source(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    matches!(
        name,
        ".git" | "node_modules" | "target" | "__pycache__" | ".DS_Store" | "4913"
    ) || name.starts_with(auto_update::STAMP)
        || [".swp", ".swo", ".swx", "~", "___jb_tmp___", "___jb_old___"]
            .iter()
            .any(|suffix| name.ends_with(suffix))
        || name.starts_with(".#")
        || (name.len() > 1 && name.starts_with('#') && name.ends_with('#'))
}

/// What a reload reads from auth.json: which providers have credentials, of
/// what kind and for which account, and their API keys, which are built into
/// provider instances. Providers read OAuth tokens from the credential store
/// per request, so a refresh rewriting only `access`, `refresh` and
/// `expires` has nothing to reload.
fn auth_reload_inputs(bytes: &[u8]) -> Vec<u8> {
    let Ok(mut entries) = serde_json::from_slice::<BTreeMap<String, serde_json::Value>>(bytes)
    else {
        return bytes.to_vec();
    };
    for entry in entries.values_mut() {
        if let Some(fields) = entry.as_object_mut()
            && fields.get("type").and_then(serde_json::Value::as_str) == Some("oauth")
        {
            fields.retain(|key, _| !matches!(key.as_str(), "access" | "refresh" | "expires"));
        }
    }
    serde_json::to_vec(&entries).unwrap_or_else(|_| bytes.to_vec())
}

/// The listener `serve` asked for: `--port`, which must be free, else the
/// default port, else any free port when another program holds that one
/// (the second value is then `true`).
async fn bind_serve_listener(
    host: IpAddr,
    port: Option<u16>,
    default: u16,
) -> Result<(TcpListener, bool)> {
    let address = SocketAddr::new(host, port.unwrap_or(default));
    match TcpListener::bind(address).await {
        Ok(listener) => Ok((listener, false)),
        Err(error) if error.kind() == io::ErrorKind::AddrInUse && port.is_none() => {
            let listener = TcpListener::bind(SocketAddr::new(host, 0))
                .await
                .with_context(|| format!("cannot listen on {host}"))?;
            Ok((listener, true))
        }
        Err(error) if error.kind() == io::ErrorKind::AddrInUse => anyhow::bail!(
            "Port {} on {} is already in use. Choose another with --port, or leave it out to take a free one.",
            address.port(),
            address.ip()
        ),
        Err(error) => Err(anyhow::Error::new(error).context(format!("cannot listen on {address}"))),
    }
}

async fn application_at(
    paths: &Paths,
    workspace: &Path,
    trust: bool,
    yolo: bool,
    listener: TcpListener,
    recover: bool,
) -> Result<(TcpListener, ServerState, HotReloadController)> {
    let workspace_manager = Arc::new(paths.workspace_manager()?);
    let registered_workspace = workspace_manager
        .register_local(workspace)
        .map_err(anyhow::Error::new)?;
    if paths
        .workspace_id
        .as_deref()
        .is_some_and(|id| id != registered_workspace.id)
    {
        anyhow::bail!("workspace registry identity changed while composing the server");
    }
    let store = Arc::new(SqliteStore::open(&paths.database)?);
    let mut migration_notices = Vec::new();
    if let Err(error) = jsonconfig::migrate_toml(&paths.config, &mut migration_notices) {
        tracing::warn!(error = %error, "config.toml migration failed; keeping TOML");
    }
    let persisted_rules = haarness_core::ThreadRepository::load_permission_rules(
        store.as_ref(),
        &workspace.display().to_string(),
    )
    .await
    .unwrap_or_default();
    // Anchor the watcher before composing the first generation. A source edit
    // during provider/MCP discovery must differ from this baseline and queue a
    // follow-up reload instead of being mistaken for the initial state.
    let initial_watch = ReloadWatch::from_layers(&asset_layers(paths, workspace, trust));
    let mut digests = SourceDigests::default();
    let initial_fingerprint = runtime_source_fingerprint_for(
        paths,
        workspace,
        trust,
        &management::memory_root_for(paths, workspace),
        &initial_watch,
        &mut digests,
    )
    .unwrap_or_default();
    let sources = compose_runtime_sources(paths, workspace, trust, yolo, persisted_rules, false)?;
    let ComposedRuntimeSources {
        file_config,
        json_layers,
        skill_roots,
        workflow_catalog,
        project_context,
        mut runtime_config,
    } = sources;
    for notice in migration_notices.iter().chain(&json_layers.notices) {
        tracing::info!("config: {notice}");
    }
    for warning in &json_layers.warnings {
        tracing::warn!("config: {warning}");
    }
    for error in &json_layers.errors {
        tracing::warn!("config: {error}");
    }
    for notice in config_specs::startup_notices(paths, workspace, trust) {
        tracing::warn!("config: {notice}");
    }
    let (auth, fence) = key_addresses::current_or_none(paths, workspace, &file_config);
    let credentials = resolved_credentials(&auth);
    let (instances, disabled_providers) = provider_instances(&file_config, &credentials, &fence);
    // Their live model lists load below, once the runtime can announce them.
    let providers = Arc::new(
        NativeProviderRegistry::with_providers_and_store(
            instances,
            &disabled_providers,
            Arc::new(CredentialStore::new(paths.auth.clone())),
            &fence.providers(),
        )
        .await
        .with_stream_limits(&stream_limits(&file_config)),
    );
    let provider_definitions =
        provider_fingerprints(&file_config, &auth, providers.as_ref(), &fence);
    // Its servers start in the background: one slow to start (a first
    // `npx -y` download) must not keep this server from answering.
    let (mcp, mcp_starts) = compose_mcp(paths, workspace, &file_config, None);
    let skills = Arc::new(FilesystemSkillRegistry::new_scoped(skill_roots));
    skills.set_disabled(capability_state::disabled(
        paths, workspace, trust, "skill",
    )?);
    preload_configured_agents(&mut runtime_config, skills.as_ref());
    let events = EventBus::new(2048);
    let workflow_host = WorkflowRuntimeAdapter::new();
    let workflows = Arc::new(WorkflowCoordinator::new(
        store.clone(),
        Arc::new(workflow_catalog),
        WorkflowExecutor::new(ExecutorConfig::default()),
        workflow_host.clone(),
        events.clone(),
        workspace.to_path_buf(),
        trust,
    ));
    let skill_infos = skills.discover().await.unwrap_or_default();
    let management = Arc::new(management::ManagementService::new(
        paths.clone(),
        workspace.to_path_buf(),
        trust,
        skills.clone(),
        mcp.clone(),
    ));
    let language = Arc::new(haarness_language::LanguageService::new(
        workspace.to_path_buf(),
        file_config.lsp.clone().unwrap_or_default(),
        file_config.formatter.clone().unwrap_or_default(),
    ));
    let scheduler = Scheduler::discover(std::env::current_exe()?, paths.root.clone())?;
    // A run this server starts on request ("Run now") approves its own
    // requests as the person who asked: note it while it runs.
    haarness_scheduler::watch_runs(
        haarness_core::process_tree::mark_helper,
        haarness_core::process_tree::forget_helper,
    );
    let browser_global = paths.config_dir().to_path_buf();
    let browser_workspace = workspace.to_path_buf();
    // Both browsers' settings, read live: `browser.policy` for the Haarness
    // browser and the global `browser.chrome` for the user's Chrome. Chrome's
    // settings are read leniently, so they never break the Haarness browser.
    let browser = haarness_server::browser::BrowserBroker::with_policy(Arc::new(move || {
        browser_settings::load(trust, &browser_global, &browser_workspace).map_err(|error| {
            haarness_core::CoreError::Tool(format!("Cannot read browser settings: {error}"))
        })
    }));
    browser.set_chrome_wrapper(browser_settings::chrome_wrapper(&paths.data));
    // One computer use service per process; its screen lease ends when the
    // turn holding it does, whichever runtime that turn ran in.
    let computer = computer_use(paths);
    computer.watch(&events);
    let tools: Arc<dyn ToolRegistry> = Arc::new(
        NativeToolRegistry::with_workflows_and_scheduler(
            workspace.to_path_buf(),
            Some(mcp.clone()),
            Some(skills.clone()),
            skill_infos,
            workflows.clone(),
            scheduler.clone(),
            trust,
        )
        .with_browser(browser.clone())
        .with_management(management.clone())
        .with_language(language.clone())
        .with_tools(computer.tools())
        .with_claude_instructions(claude_compat(&file_config).project.instructions()),
    );
    let extensions = extensions::load(paths, workspace, trust).await?;
    let tools = extensions.wrap_tools(tools).await?;
    let extension_config =
        extensions::config_summary(workspace, &json_layers, &runtime_config, &extensions);
    let mut runtime = AgentRuntime::with_config(
        store.clone(),
        providers,
        tools,
        events,
        workspace.to_path_buf(),
        project_context,
        runtime_config,
    );
    if registered_workspace.chat_home {
        // Every chat there works in a folder of its own, whoever creates it.
        runtime = runtime.as_chat_home();
    }
    let hooks = (!json_layers.hooks.is_empty()).then(|| {
        Arc::new(haarness_server::ConfiguredHooks::new(
            json_layers.hooks.clone(),
            workspace.to_path_buf(),
        )) as Arc<dyn haarness_core::HookPort>
    });
    let hooks = if extensions.names().is_empty() {
        hooks
    } else {
        Some(extensions.wrap_hooks(hooks))
    };
    if let Some(hooks) = hooks {
        runtime = runtime.with_hooks(hooks);
    }
    extensions.notify_config(&extension_config).await;
    let snapshot_config = file_config.snapshots.clone().unwrap_or_default();
    let project_is_git = workspace_manager
        .project_for_workspace(&registered_workspace.id)?
        .git;
    let mut folders = None;
    // In the chat home nothing works in the root itself: only chats' folders
    // are checkpointed there.
    if !registered_workspace.chat_home
        && automatic_snapshots_enabled(file_config.snapshots.as_ref(), project_is_git)
    {
        match haarness_store::SqliteSnapshotStore::open(&paths.database, workspace.to_path_buf()) {
            Ok(snapshots) => {
                let snapshots = Arc::new(snapshots);
                folders = Some(snapshots.folders());
                runtime = runtime.with_snapshots(snapshots);
            }
            Err(error) => eprintln!("Snapshots disabled: {error}"),
        }
    }
    if folder_snapshots_enabled(file_config.snapshots.as_ref()) {
        // Opened when a chat's folder first is: a server none of whose chats
        // has a folder opens nothing more.
        let folders = folders.get_or_insert_with(|| {
            if registered_workspace.chat_home {
                haarness_store::SqliteSnapshotFolders::open_in_chat_home(&paths.database)
            } else {
                haarness_store::SqliteSnapshotFolders::open(&paths.database)
            }
        });
        runtime = runtime.with_folder_snapshots(Arc::new(folders.clone()));
    }
    if let Some(folders) = folders {
        spawn_snapshot_retention(folders, &snapshot_config);
    }
    let common = std::process::Command::new("git")
        .arg("-C")
        .arg(workspace)
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .output();
    if let Ok(common) = common
        && common.status.success()
    {
        let identity =
            dunce::canonicalize(PathBuf::from(String::from_utf8(common.stdout)?.trim()))?;
        runtime = runtime.with_repository_approvals(Arc::new(
            haarness_store::RepositoryApprovals::open(
                &paths.data.join("repository-approvals.sqlite3"),
                &identity,
            )?,
        ))?;
    }
    let runtime = Arc::new(runtime);
    // Each start that comes to an answer, whoever began it (startup, a
    // reload, a Reconnect, configuring), tells clients to read the server's
    // status and tools again.
    let events = runtime.events().clone();
    mcp.announce_starts(move |name| {
        events.publish(
            "assets.updated",
            None,
            None,
            None,
            json!({"resource": "mcp", "action": "start", "name": name}),
        );
    });
    report_mcp_starts(mcp_starts);
    // A list still loading after a few seconds keeps loading while the server
    // starts answering; clients hear when it is in (`assets.updated`).
    haarness_server::models::catalog(
        &runtime,
        haarness_server::models::Wait::Start(haarness_server::models::WAIT),
    )
    .await;
    management.attach_runtime(&runtime);
    workflow_host.attach(&runtime);
    // Chrome groups a conversation's tabs under its title and keeps
    // scheduled runs, and everything they start, out of the user's Chrome.
    browser.set_thread_lookup(haarness_server::browser::runtime_threads(&runtime));
    if recover {
        let recovered = runtime.recover().await?;
        if recovered > 0 {
            eprintln!(
                "Recovered {recovered} interrupted turn(s); prior work is preserved and tools were not replayed."
            );
        }
        let recovered_workflows = workflows.recover().await?;
        if recovered_workflows > 0 {
            eprintln!(
                "Recovered {recovered_workflows} interrupted workflow(s); use /workflow to inspect or resume them."
            );
        }
    }
    // Only the long-lived server owns timers and recovery. One-shot CLI
    // compositions may share the same database while a server is alive; they
    // must never arm duplicate loop timers or "recover" work owned by it.
    if recover {
        spawn_loop_driver(runtime.clone());
        usage_stats::spawn_uploader(paths.data.clone(), paths.config_dir().to_path_buf());
    }
    let hot_reload = HotReloadController {
        browser: browser.clone(),
        initial_fingerprint,
        digests: parking_lot::Mutex::new(digests),
        watch: parking_lot::RwLock::new(initial_watch),
        paths: paths.clone(),
        workspace: workspace.to_path_buf(),
        trust,
        yolo,
        store,
        runtime: runtime.clone(),
        skills: skills.clone(),
        mcp: mcp.clone(),
        workflows: workflows.clone(),
        management: management.clone(),
        language: language.clone(),
        scheduler,
        provider_definitions: parking_lot::Mutex::new(provider_definitions),
    };
    Ok((
        listener,
        ServerState {
            browser: Some(browser),
            management: Some(management),
            runtime,
            mcp,
            skills,
            plugins: Some(Arc::new(plugins::PluginService::new(
                paths.data.clone(),
                paths.config_dir().to_path_buf(),
                workspace.to_path_buf(),
                trust,
            ))),
            workflows: Some(workflows),
            workspaces: Some(workspace_manager),
            workspace_id: Some(registered_workspace.id),
            workspace: workspace.to_path_buf(),
            project_trusted: trust,
            language: Some(language),
        },
        hot_reload,
    ))
}

/// Test helper proving trusted MCP configuration composes identically to the
/// registry owned by the persistent server.
#[cfg(test)]
async fn configured_mcp(
    paths: &Paths,
    workspace: &Path,
    trust: bool,
) -> Result<Arc<NativeMcpRegistry>> {
    Ok(mcp_from_config(paths, workspace, &load_config(paths, workspace, trust)?).await)
}

/// The MCP registry of a one-shot composition (a marketplace command), its
/// servers started before it is used.
async fn mcp_from_config(
    paths: &Paths,
    workspace: &Path,
    config: &FileConfig,
) -> Arc<NativeMcpRegistry> {
    let (registry, starts) = compose_mcp(paths, workspace, config, None);
    for_each_mcp_start(starts, |_| {}).await;
    registry
}

/// Compose an MCP generation from configuration. Its new and changed
/// servers start in the background, reading `connecting` until they have
/// (see `NativeMcpRegistry::prepare`); their starts' ends come back with the
/// registry. A hot reload passes the `live` registry so servers whose
/// configuration is unchanged keep their connection, or the start they are
/// on, instead of respawning.
fn compose_mcp(
    paths: &Paths,
    workspace: &Path,
    config: &FileConfig,
    live: Option<&NativeMcpRegistry>,
) -> (Arc<NativeMcpRegistry>, Vec<(String, StartEnd)>) {
    let mut registry =
        NativeMcpRegistry::with_auth_dir(paths.data.join("mcp-oauth")).in_folder(workspace);
    if let Some(live) = live {
        // It stops when the live registry does, and announces as it does.
        registry = registry.following(live);
    }
    let registry = Arc::new(registry);
    let mut starts = Vec::new();
    for (name, server) in &config.mcp {
        let prepared = match live {
            Some(live) => registry.prepare_reusing(live, name, server.clone()),
            None => registry.prepare(name, server.clone()),
        };
        match prepared {
            Ok((_, Some(ended))) => starts.push((name.clone(), ended)),
            Ok((_, None)) => {}
            Err(error) => eprintln!("MCP {name}: {error}"),
        }
    }
    // Clients tag the system folder's servers, which Haarness never changes.
    for name in &config.base_mcp {
        registry.set_scope(name, Some("system".into()));
    }
    (registry, starts)
}

/// Wait for `starts` to end, calling `ended` with the name of each server
/// whose start came to an answer, connected or not.
async fn for_each_mcp_start(starts: Vec<(String, StartEnd)>, ended: impl Fn(&str)) {
    use futures::StreamExt as _;
    let mut starts = starts
        .into_iter()
        .map(|(name, end)| async move { (name, end.await) })
        .collect::<futures::stream::FuturesUnordered<_>>();
    while let Some((name, end)) = starts.next().await {
        // A start stopped or overtaken (a reconnect, a disconnect, newer
        // settings) leaves reporting to what replaced it.
        let Some(result) = end else {
            continue;
        };
        if let Err(error) = result
            && !matches!(error, haarness_core::CoreError::Conflict(_))
        {
            eprintln!("MCP {name}: {error}");
        }
        ended(&name);
    }
}

/// Say why each of `starts` that fails did, as composing the server always
/// has. Turns begun before they end wait for them (see
/// `McpRegistry::starting`).
fn report_mcp_starts(starts: Vec<(String, StartEnd)>) {
    if starts.is_empty() {
        return;
    }
    tokio::spawn(for_each_mcp_start(starts, |_| {}));
}

async fn auth_command(
    paths: &Paths,
    workspace: &Path,
    trust: bool,
    command: AuthCommand,
) -> Result<()> {
    let store = CredentialStore::new(paths.auth.clone());
    match command {
        AuthCommand::Set { provider, key } => {
            let provider = known_auth_provider(paths, workspace, trust, &provider)?;
            let key = read_api_key(&provider, key)?;
            key_addresses::save_key(paths, workspace, trust, &provider, &key)?;
            println!("Stored {provider} credential in owner-only auth.json");
        }
        AuthCommand::Login { provider, method } => {
            let provider = provider.trim_end_matches('/').to_ascii_lowercase();
            if haarness_protocol::provider_storage_id(&provider) == "haarness" {
                return account::login(
                    &account::LoginArgs {
                        device: method == Some(AuthLoginMethod::Headless),
                        no_browser: false,
                        json: false,
                    },
                    (&paths.data, paths.config_dir()),
                )
                .await;
            }
            // Stored under the provider's own id, as `auth set` stores it.
            let provider = known_auth_provider(paths, workspace, trust, &provider)?;
            let method = method.unwrap_or(
                if matches!(provider.as_str(), "openai" | "xai" | "github-copilot") {
                    AuthLoginMethod::Browser
                } else {
                    AuthLoginMethod::Api
                },
            );
            let credential = match method {
                AuthLoginMethod::Api => {
                    let key = read_api_key(&provider, None)?;
                    key_addresses::save_key(paths, workspace, trust, &provider, &key)?;
                    println!("Connected {provider} (api)");
                    return Ok(());
                }
                AuthLoginMethod::Browser if provider == "openai" => {
                    let login = OpenAiOAuthClient::default().start_browser_login().await?;
                    println!("Open this URL to connect ChatGPT:\n{}", login.url);
                    if let Err(error) = open_browser(login.url.as_str()) {
                        eprintln!("Could not open a browser automatically: {error}");
                    }
                    login.finish().await?
                }
                AuthLoginMethod::Headless if provider == "openai" => {
                    let login = OpenAiOAuthClient::default().start_device_login().await?;
                    println!(
                        "Open {} and enter code {}",
                        login.verification_url, login.user_code
                    );
                    login.finish().await?
                }
                AuthLoginMethod::Browser if provider == "xai" => {
                    let login = XaiOAuthClient::default().start_device_login().await?;
                    println!(
                        "Open {} and enter code {}",
                        login.instructions_url, login.user_code
                    );
                    if let Err(error) = open_browser(&login.verification_url) {
                        eprintln!("Could not open a browser automatically: {error}");
                    }
                    login.finish().await?
                }
                AuthLoginMethod::Headless if provider == "xai" => {
                    let login = XaiOAuthClient::default().start_device_login().await?;
                    println!(
                        "Open {} and enter code {}",
                        login.instructions_url, login.user_code
                    );
                    login.finish().await?
                }
                AuthLoginMethod::Browser if provider == "github-copilot" => {
                    let login = CopilotOAuthClient::default().start_device_login().await?;
                    println!(
                        "Open {} and enter code {}",
                        login.verification_url, login.user_code
                    );
                    if let Err(error) = open_browser(&login.verification_url) {
                        eprintln!("Could not open a browser automatically: {error}");
                    }
                    login.finish().await?
                }
                AuthLoginMethod::Headless if provider == "github-copilot" => {
                    let login = CopilotOAuthClient::default().start_device_login().await?;
                    println!(
                        "Open {} and enter code {}",
                        login.verification_url, login.user_code
                    );
                    login.finish().await?
                }
                AuthLoginMethod::Browser | AuthLoginMethod::Headless => {
                    anyhow::bail!(
                        "{provider} has no built-in subscription OAuth method; use --method api"
                    );
                }
            };
            store.set(&provider, &credential)?;
            println!("Connected {provider} ({})", credential.kind());
        }
        AuthCommand::Logout { provider } => {
            if matches!(
                provider.to_ascii_lowercase().as_str(),
                "haarness" | "haarness-cloud"
            ) {
                return account::logout(paths).await;
            }
            if store.remove(&provider)? {
                println!("Removed {provider} credential");
            } else {
                println!("No stored {provider} credential");
            }
        }
        AuthCommand::List => {
            for (provider, credential) in store.all()? {
                println!("{provider}\t{}", credential.kind());
            }
        }
    }
    Ok(())
}

/// The provider a credential is stored for: one Haarness ships (a preset's
/// alias becomes its id) or one the configuration adds. A key stored under
/// any other name would sit unused while the provider stays disconnected.
fn known_auth_provider(paths: &Paths, workspace: &Path, trust: bool, id: &str) -> Result<String> {
    let id = id.trim();
    if let Some(preset) = haarness_providers::compatible_preset(id) {
        return Ok(preset.id.to_owned());
    }
    if haarness_providers::builtin_provider(id)
        || load_config(paths, workspace, trust)
            .is_ok_and(|config| config.providers.contains_key(id))
    {
        return Ok(id.to_owned());
    }
    anyhow::bail!(
        "Unknown provider {id}. `haarness providers` lists them; add your own endpoint with `haarness provider add`."
    )
}

/// An API key from `--key`, from piped stdin (CI, containers), or typed at a
/// hidden prompt. An empty key is refused: stored, it would show the
/// provider as connected while every request fails.
fn read_api_key(provider: &str, key: Option<String>) -> Result<String> {
    let key = match key {
        Some(key) => key,
        None if !io::stdin().is_terminal() => {
            let mut key = String::new();
            io::stdin().read_to_string(&mut key)?;
            key
        }
        None => rpassword::prompt_password(format!("{provider} API key: ")).context(
            "Cannot ask for the key without a terminal; pass --key, or pipe the key on stdin",
        )?,
    };
    let key = key.trim();
    if key.is_empty() {
        anyhow::bail!("No key entered; nothing was stored.");
    }
    Ok(key.to_owned())
}

/// Opens a link in the browser, but only an http or https one: a sign-in
/// link comes from a server, and any other scheme would make the system open
/// a local file or start an app. The parsed address is what opens.
fn open_browser(url: &str) -> Result<()> {
    let Some(url) = haarness_core::links::http_url(url) else {
        anyhow::bail!("only http and https links open in the browser");
    };
    let url = url.as_str();
    #[cfg(target_os = "macos")]
    let status = ProcessCommand::new("open").arg(url).status()?;
    #[cfg(target_os = "linux")]
    let status = ProcessCommand::new("xdg-open").arg(url).status()?;
    // Not `cmd /C start`: cmd ends the command at the first `&`, which cut
    // every sign-in URL short. The URL protocol handler takes it whole.
    #[cfg(target_os = "windows")]
    let status = ProcessCommand::new("rundll32.exe")
        .args(["url.dll,FileProtocolHandler", url])
        .status()?;
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    anyhow::bail!("automatic browser opening is not supported on this platform");
    if !status.success() {
        anyhow::bail!("browser command exited with {status}");
    }
    Ok(())
}
async fn mcp_command(
    paths: &Paths,
    workspace: &Path,
    trust: bool,
    command: McpCommand,
) -> Result<()> {
    // Secrets live in the system's store, not with any server.
    if let McpCommand::Secret { command } = command {
        return mcp_secret_command(command).await;
    }
    // Inspecting one saved MCP entry reads only config files, never a server.
    if let McpCommand::Get {
        name,
        project,
        show_secrets,
    } = command
    {
        let (target, entry) = mcp_entry_or_system(paths, workspace, project, &name)?;
        let config = mcp_config_for_display(&entry, show_secrets)?;
        let from_system =
            system_mcp_entry(workspace, &name).is_some_and(|(path, _)| path == target);
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "name": name,
                "scope": if from_system { "system" } else if project { "project" } else { "global" },
                "file": target,
                "config": config,
            }))?
        );
        return Ok(());
    }
    let discovery = ensure_workspace_server(paths, workspace, trust).await?;
    let client = haarness_tui::api::ApiClient::new(&discovery.url, &discovery.token)?;
    match command {
        McpCommand::List => {
            let servers = client.mcp().await?;
            if servers.is_empty() {
                println!("No MCP servers configured.");
            }
            for server in servers {
                println!(
                    "{}\t{}\t{}\t{}",
                    server.name,
                    server.transport,
                    server.status,
                    server.detail.as_deref().unwrap_or("")
                );
            }
        }
        McpCommand::Reconnect { name } => {
            let server = client.reconnect_mcp(&name).await?;
            println!("{}: {}", server.name, server.status);
        }
        McpCommand::Disconnect { name } => {
            let server = client.disconnect_mcp(&name).await?;
            println!("{}: {}", server.name, server.status);
        }
        McpCommand::Tools { name } => {
            let tools = client.mcp_tools(&name).await?;
            if tools.is_empty() {
                // A server that never connected has no tools to list either.
                match client
                    .mcp()
                    .await?
                    .into_iter()
                    .find(|server| server.name == name)
                {
                    Some(server) if server.status != "connected" => println!(
                        "'{name}' is not connected ({}{}).",
                        server.status,
                        server
                            .detail
                            .map(|detail| format!(": {detail}"))
                            .unwrap_or_default()
                    ),
                    _ => println!("No tools advertised by '{name}'."),
                }
            }
            for tool in tools {
                println!(
                    "{}\t{}",
                    tool["name"].as_str().unwrap_or("<unnamed>"),
                    tool["description"].as_str().unwrap_or("")
                );
            }
        }
        McpCommand::Call {
            name,
            tool,
            arguments,
        } => {
            let arguments = mcp_arguments(&arguments)?;
            let output = client.call_mcp_tool(&name, &tool, &arguments).await?;
            println!("{}", serde_json::to_string_pretty(&output)?);
        }
        McpCommand::Resources { name } => {
            println!(
                "{}",
                serde_json::to_string_pretty(&client.mcp_resources(&name).await?)?
            );
        }
        McpCommand::ResourceTemplates { name } => {
            println!(
                "{}",
                serde_json::to_string_pretty(&client.mcp_resource_templates(&name).await?)?
            );
        }
        McpCommand::Read { name, uri } => {
            println!(
                "{}",
                serde_json::to_string_pretty(&client.read_mcp_resource(&name, &uri).await?)?
            );
        }
        McpCommand::Prompts { name } => {
            println!(
                "{}",
                serde_json::to_string_pretty(&client.mcp_prompts(&name).await?)?
            );
        }
        McpCommand::Prompt {
            name,
            prompt,
            arguments,
        } => {
            let arguments = mcp_arguments(&arguments)?;
            println!(
                "{}",
                serde_json::to_string_pretty(
                    &client.get_mcp_prompt(&name, &prompt, &arguments).await?
                )?
            );
        }
        McpCommand::Auth {
            name,
            project,
            no_browser,
            callback_port,
        } => {
            let (target, entry) = mcp_entry_or_system(paths, workspace, project, &name)?;
            let entry = loaded_mcp_entry(&target, entry);
            let registry = oauth_registry(paths, workspace, &name, &entry, true).await?;
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, callback_port))
                .await
                .context("cannot bind the MCP OAuth loopback callback")?;
            let address = listener.local_addr()?;
            let redirect_uri = format!("http://{address}/mcp/oauth/callback");
            // The refusal and rmcp's own errors read as sentences, without
            // the `tool error:` category.
            let session = registry
                .begin_oauth(&name, &redirect_uri)
                .await
                .map_err(management::plain_error)?;
            println!("Authorize MCP server '{name}' in your browser:");
            println!("{}", session.authorization_url);
            if !no_browser && let Err(error) = open_browser(&session.authorization_url) {
                eprintln!("Could not open a browser automatically: {error}");
            }
            let callback_url =
                receive_oauth_callback(&listener, &redirect_uri, &session.authorization_url)
                    .await?;
            session
                .complete(&callback_url)
                .await
                .map_err(management::plain_error)?;
            let entry = composed_mcp_entry(paths, workspace, trust, &name).unwrap_or(entry);
            let server = client.configure_mcp(&name, &entry).await?;
            println!("{}: {}", server.name, server.status);
        }
        McpCommand::Logout { name, project } => {
            let (target, entry) = mcp_entry_or_system(paths, workspace, project, &name)?;
            let entry = loaded_mcp_entry(&target, entry);
            let registry = oauth_registry(paths, workspace, &name, &entry, false).await?;
            registry.clear_oauth(&name).await?;
            let entry = composed_mcp_entry(paths, workspace, trust, &name).unwrap_or(entry);
            let server = client.configure_mcp(&name, &entry).await?;
            println!(
                "Cleared OAuth credentials for '{}': {}",
                server.name, server.status
            );
        }
        McpCommand::Get { .. } | McpCommand::Secret { .. } => {
            unreachable!("handled before the server starts")
        }
        McpCommand::Add {
            name,
            command,
            args,
            env,
            url,
            headers,
            oauth,
            no_oauth,
            oauth_client_id,
            oauth_scopes,
            disabled,
            project,
        } => {
            validate_mcp_name(&name)?;
            let env = parse_mcp_key_values(&env, "environment variable")?;
            let headers = parse_mcp_key_values(&headers, "header")?;
            let entry = match (&command, &url) {
                (Some(command), None) => {
                    if !headers.is_empty()
                        || oauth
                        || no_oauth
                        || oauth_client_id.is_some()
                        || !oauth_scopes.is_empty()
                    {
                        anyhow::bail!("remote headers and OAuth options are only valid with --url");
                    }
                    McpConfigureRequest {
                        transport: "stdio".into(),
                        command: Some(command.clone()),
                        args: args.clone(),
                        env,
                        cwd: None,
                        url: None,
                        headers: BTreeMap::new(),
                        headers_helper: None,
                        timeout_ms: None,
                        oauth: None,
                        oauth_client_id: None,
                        oauth_scopes: Vec::new(),
                        enabled: !disabled,
                        apps: None,
                        owner: None,
                    }
                }
                (None, Some(url)) => {
                    if !args.is_empty() || !env.is_empty() {
                        anyhow::bail!("--arg and --env are only valid with --command");
                    }
                    McpConfigureRequest {
                        transport: "streamable_http".into(),
                        command: None,
                        args: Vec::new(),
                        env: BTreeMap::new(),
                        cwd: None,
                        url: Some(url.clone()),
                        headers,
                        headers_helper: None,
                        timeout_ms: None,
                        oauth: if oauth {
                            Some(true)
                        } else if no_oauth {
                            Some(false)
                        } else {
                            None
                        },
                        oauth_client_id: oauth_client_id.clone(),
                        oauth_scopes: oauth_scopes.clone(),
                        enabled: !disabled,
                        apps: None,
                        owner: None,
                    }
                }
                _ => anyhow::bail!("provide exactly one of --command or --url"),
            };
            let target = mcp_entry_target(paths, workspace, project, &name);
            let scope = jsonconfig::SaveScope::of(project, workspace);
            write_mcp_entry(&target, &scope, &name, Some(&entry))?;
            // The entry stays saved when the server cannot start: fixing the
            // program or the URL and reconnecting is the usual next step.
            let entry = composed_mcp_entry(paths, workspace, trust, &name)
                .unwrap_or_else(|| loaded_mcp_entry(&target, entry));
            match client.configure_mcp(&name, &entry).await {
                Ok(server) => println!(
                    "Added MCP server '{name}' to {} ({}).",
                    target.display(),
                    server.status
                ),
                Err(error) => {
                    println!(
                        "Added MCP server '{name}' to {} (failed: {error}).",
                        target.display()
                    );
                    eprintln!(
                        "Fix it and run `haarness mcp reconnect {name}`, or remove it with `haarness mcp remove {name}`."
                    );
                }
            }
            if project && !trust {
                println!("Note: project configuration is turned off for this invocation.");
            }
        }
        McpCommand::Enable { name, project } => {
            let entry = set_mcp_enabled(paths, workspace, &name, project, true)?;
            let entry = composed_mcp_entry(paths, workspace, trust, &name).unwrap_or(entry);
            let server = client.configure_mcp(&name, &entry).await?;
            println!("{}: {}", server.name, server.status);
        }
        McpCommand::Disable { name, project } => {
            let entry = set_mcp_enabled(paths, workspace, &name, project, false)?;
            let entry = composed_mcp_entry(paths, workspace, trust, &name).unwrap_or(entry);
            let server = client.configure_mcp(&name, &entry).await?;
            println!("{}: {}", server.name, server.status);
        }
        McpCommand::Remove { name, project } => {
            refuse_base_mcp_removal(paths, workspace, &name, project)?;
            let target = mcp_entry_target(paths, workspace, project, &name);
            let mut entry = loaded_mcp_entry(&target, read_mcp_entry(&target, &name)?);
            entry.enabled = false;
            client.configure_mcp(&name, &entry).await?;
            write_mcp_entry(
                &target,
                &jsonconfig::SaveScope::of(project, workspace),
                &name,
                None,
            )?;
            // Another file (the project's, the system folder's) still
            // defines it: that entry is in force now.
            if let Some(remaining) = composed_mcp_entry(paths, workspace, trust, &name) {
                client.configure_mcp(&name, &remaining).await?;
            }
            println!("Removed MCP server '{name}' from {}.", target.display());
        }
    }
    Ok(())
}

/// MCP server `name` as the project's server composes it on a reload: from
/// every configuration file, a project's entry over the global one, and with
/// a server turned off as a capability off. Configured with one file's entry
/// instead, the running server would keep that entry over the one in force.
fn composed_mcp_entry(
    paths: &Paths,
    workspace: &Path,
    trust: bool,
    name: &str,
) -> Option<McpConfigureRequest> {
    compose_runtime_sources(paths, workspace, trust, false, Vec::new(), false)
        .ok()
        .and_then(|mut sources| sources.file_config.mcp.remove(name))
}

async fn mcp_secret_command(command: McpSecretCommand) -> Result<()> {
    use haarness_mcp::keychain;
    let store = keychain::store_name();
    let fail = |error: keychain::Error| match error {
        keychain::Error::Missing => anyhow::anyhow!("There is no such entry in the {store}."),
        keychain::Error::Unavailable(reason) => anyhow::anyhow!("{reason}"),
    };
    match command {
        McpSecretCommand::Set { name } => {
            if !keychain::valid_name(&name) {
                anyhow::bail!(
                    "\"{name}\" is not a usable name: start with a letter or digit, then use letters, digits, '.', '_' and '-'"
                );
            }
            let secret = read_mcp_secret(&name)?;
            keychain::set(&name, &secret).await.map_err(fail)?;
            println!(
                "Stored {name} in the {store}. Name it as ${{keychain:{name}}} in an MCP server's env or headers."
            );
        }
        McpSecretCommand::Remove { name } => {
            if keychain::delete(&name).await.map_err(fail)? {
                println!("Removed {name} from the {store}.");
            } else {
                println!("There was no {name} in the {store}.");
            }
        }
    }
    Ok(())
}

/// A secret typed at a hidden prompt, or piped on standard input (one line;
/// the line break that ends it is not part of it). An empty one is refused.
fn read_mcp_secret(name: &str) -> Result<String> {
    let secret = if io::stdin().is_terminal() {
        rpassword::prompt_password(format!("Secret for {name}: "))
            .context("Cannot ask for the secret without a terminal; pipe it on standard input")?
    } else {
        let mut secret = String::new();
        io::stdin().read_to_string(&mut secret)?;
        secret
            .strip_suffix('\n')
            .map(|line| line.strip_suffix('\r').unwrap_or(line))
            .unwrap_or(&secret)
            .to_owned()
    };
    if secret.is_empty() {
        anyhow::bail!("No secret entered; nothing was stored.");
    }
    Ok(secret)
}

async fn oauth_registry(
    paths: &Paths,
    workspace: &Path,
    name: &str,
    entry: &McpConfigureRequest,
    probe: bool,
) -> Result<NativeMcpRegistry> {
    let registry =
        NativeMcpRegistry::with_auth_dir(paths.data.join("mcp-oauth")).in_folder(workspace);
    let mut staged = entry.clone();
    staged.enabled = probe;
    if probe {
        registry.configure(name, staged).await?;
    } else {
        // Recorded as the configuration records it: configured off as a
        // client configures it, a server no file names is removed at once,
        // and signing out needs it there.
        registry.prepare(name, staged)?;
    }
    Ok(registry)
}

fn mcp_arguments(arguments: &str) -> Result<serde_json::Value> {
    let arguments: serde_json::Value =
        serde_json::from_str(arguments).context("--arguments must be valid JSON")?;
    if !arguments.is_object() {
        anyhow::bail!("--arguments must be a JSON object");
    }
    Ok(arguments)
}

/// Waits for the browser's return from `authorization_url` (the page Haarness
/// opened) to `redirect_uri`, and hands back the callback URL. Any web page
/// can reach the port too: only a request to the callback path carrying the
/// `state` of that authorization URL ends the wait, with a code or an error
/// for the session to read. Anything else is answered and the wait goes on,
/// for five minutes in all.
async fn receive_oauth_callback(
    listener: &TcpListener,
    redirect_uri: &str,
    authorization_url: &str,
) -> Result<String> {
    receive_oauth_callback_from(
        move || listener.accept(),
        redirect_uri,
        authorization_url,
        Duration::from_secs(300),
    )
    .await
}

async fn receive_oauth_callback_from<F, A>(
    mut accept: F,
    redirect_uri: &str,
    authorization_url: &str,
    patience: Duration,
) -> Result<String>
where
    F: FnMut() -> A,
    A: Future<Output = std::io::Result<(tokio::net::TcpStream, SocketAddr)>>,
{
    use haarness_account::loopback::{AcceptFailures, next_connection};
    let state = reqwest::Url::parse(authorization_url)
        .ok()
        .and_then(|url| {
            url.query_pairs()
                .find_map(|(name, value)| (name == "state").then(|| value.into_owned()))
        })
        .context("the MCP authorization URL carries no state")?;
    // Each connection is read in a task of its own while the listener keeps
    // accepting, so idle ones (a browser's spare socket, a page's preconnect)
    // never hold up the real return. A connection that failed before it was
    // accepted ends only itself.
    let mut connections = tokio::task::JoinSet::new();
    let failures = AcceptFailures::default();
    let query = tokio::time::timeout(patience, async {
        loop {
            tokio::select! {
                (stream, peer) = next_connection(&mut accept, &failures) => {
                    if peer.ip().is_loopback() {
                        connections.spawn(answer_mcp_oauth_callback(stream, state.clone()));
                    }
                }
                // Every finished connection is taken, so the callback is never left
                // behind a connection that ended without one (a pattern that fails
                // disables its branch for the rest of the `select!`).
                Some(joined) = connections.join_next(), if !connections.is_empty() => {
                    if let Ok(Some(query)) = joined {
                        return Ok::<_, anyhow::Error>(query);
                    }
                }
            }
        }
    })
    .await
    .map_err(|_| {
        anyhow::anyhow!(failures.explain("timed out waiting for the MCP OAuth callback"))
    })??;
    Ok(format!("{redirect_uri}{query}"))
}

/// Reads one connection to the MCP OAuth callback port and answers it: the
/// callback's `?query` when it is the authorization Haarness opened.
async fn answer_mcp_oauth_callback(
    mut stream: tokio::net::TcpStream,
    state: String,
) -> Option<String> {
    let Ok(Ok(target)) =
        tokio::time::timeout(Duration::from_secs(10), read_request_target(&mut stream)).await
    else {
        return None;
    };
    let (status, body, query) = match mcp_oauth_callback(&target, &state) {
        McpOAuthCallback::Elsewhere => ("404 Not Found", "Not found.\n".to_owned(), None),
        McpOAuthCallback::Foreign => (
            "400 Bad Request",
            "This is not the authorization Haarness started.\n".to_owned(),
            None,
        ),
        McpOAuthCallback::Ours(query) => {
            let (status, body) = mcp_oauth_callback_page(&query);
            (status, body, Some(query))
        }
    };
    let _ = stream
        .write_all(
            format!(
                "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nX-Content-Type-Options: nosniff\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .await;
    query
}

/// The request target of one HTTP request head, read up to 32 KiB.
async fn read_request_target(stream: &mut tokio::net::TcpStream) -> Result<String> {
    const MAX_REQUEST_BYTES: usize = 32 * 1024;
    let mut request = Vec::new();
    let mut chunk = [0_u8; 2048];
    loop {
        let count = stream.read(&mut chunk).await?;
        anyhow::ensure!(count > 0, "the connection closed before sending a request");
        request.extend_from_slice(&chunk[..count]);
        if request.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
        anyhow::ensure!(
            request.len() <= MAX_REQUEST_BYTES,
            "the request exceeded 32 KiB"
        );
    }
    String::from_utf8_lossy(&request)
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .map(str::to_owned)
        .context("the request line was invalid")
}

/// What one request to the MCP OAuth callback port is.
#[derive(Debug, PartialEq, Eq)]
enum McpOAuthCallback {
    /// Not the callback path.
    Elsewhere,
    /// The callback path without the authorization's state.
    Foreign,
    /// The callback for the authorization Haarness opened: its `?query`.
    Ours(String),
}

/// The page the browser shows on its return from the provider: whether the
/// provider let the sign-in through, worded for whichever Haarness app
/// started it. How the token exchange that follows went, that app reports.
/// The provider's own description of a refusal is shown as plain text, on
/// one line and cut short.
fn mcp_oauth_callback_page(query: &str) -> (&'static str, String) {
    const MAX_REASON_CHARS: usize = 300;
    let pairs: HashMap<String, String> =
        url::form_urlencoded::parse(query.strip_prefix('?').unwrap_or(query).as_bytes())
            .into_owned()
            .collect();
    let given = |name: &str| {
        pairs
            .get(name)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
    };
    if given("error").is_none() && given("code").is_some() {
        return (
            "200 OK",
            "Authorization received. Haarness is finishing the sign-in; you can close this page.\n"
                .to_owned(),
        );
    }
    let reason = given("error_description")
        .or_else(|| given("error"))
        .unwrap_or("the provider sent no authorization code.");
    let mut reason = reason
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect::<String>();
    if let Some((cut, _)) = reason.char_indices().nth(MAX_REASON_CHARS) {
        reason.truncate(cut);
        reason.push('…');
    }
    (
        "400 Bad Request",
        format!(
            "The sign-in did not finish: {reason}\nYou can close this page and try again from Haarness.\n"
        ),
    )
}

fn mcp_oauth_callback(target: &str, state: &str) -> McpOAuthCallback {
    let Ok(url) = reqwest::Url::parse(&format!("http://127.0.0.1{target}")) else {
        return McpOAuthCallback::Elsewhere;
    };
    if url.path() != "/mcp/oauth/callback" {
        return McpOAuthCallback::Elsewhere;
    }
    if !url
        .query_pairs()
        .any(|(name, value)| name == "state" && value == state)
    {
        return McpOAuthCallback::Foreign;
    }
    // The query as the browser sent it, for the session to read.
    McpOAuthCallback::Ours(
        target
            .find('?')
            .map_or("", |start| &target[start..])
            .to_owned(),
    )
}

fn validate_mcp_name(name: &str) -> Result<()> {
    if name.trim().is_empty() || name.chars().any(char::is_control) {
        anyhow::bail!("MCP server name must be non-empty and contain no control characters");
    }
    Ok(())
}

fn parse_mcp_key_values(values: &[String], label: &str) -> Result<BTreeMap<String, String>> {
    let mut parsed = BTreeMap::new();
    for value in values {
        let (key, value) = value
            .split_once('=')
            .with_context(|| format!("invalid {label} '{value}'; expected KEY=VALUE"))?;
        if key.trim().is_empty() || key.chars().any(char::is_control) {
            anyhow::bail!("invalid {label} name '{key}'");
        }
        if parsed.insert(key.to_owned(), value.to_owned()).is_some() {
            anyhow::bail!("duplicate {label} '{key}'");
        }
    }
    Ok(parsed)
}

fn set_mcp_enabled(
    paths: &Paths,
    workspace: &Path,
    name: &str,
    project: bool,
    enabled: bool,
) -> Result<McpConfigureRequest> {
    adopt_system_mcp_entry(paths, workspace, name, project)?;
    let target = mcp_entry_target(paths, workspace, project, name);
    let before = read_mcp_entry(&target, name)?;
    let mut entry = before.clone();
    entry.enabled = enabled;
    write_mcp_changes(
        &target,
        &jsonconfig::SaveScope::of(project, workspace),
        name,
        &before,
        &entry,
    )?;
    if enabled && let Some(source) = release_base_mcp_copy(paths, workspace, name, project)? {
        println!(
            "Enabled MCP server '{name}' from the system folder ({}).",
            source.display()
        );
        return Ok(loaded_mcp_entry(&source, entry));
    }
    println!(
        "{} MCP server '{name}' in {}.",
        if enabled { "Enabled" } else { "Disabled" },
        target.display()
    );
    Ok(loaded_mcp_entry(&target, entry))
}

/// An MCP entry as written in its file, `${VAR}` references included: what
/// is shown, edited and written back.
fn read_mcp_entry(path: &Path, name: &str) -> Result<McpConfigureRequest> {
    if path.extension().is_some_and(|value| value != "toml") {
        return jsonconfig::read_json(path)
            .map_err(anyhow::Error::msg)?
            .and_then(|root| root.get("mcp")?.get(name).and_then(jsonconfig::mcp_entry))
            .with_context(|| format!("no MCP server named '{name}' in {}", path.display()));
    }
    let root: toml::Value = toml::from_str(
        &fs::read_to_string(path).with_context(|| format!("read MCP config {}", path.display()))?,
    )?;
    let value = root
        .get("mcp")
        .and_then(toml::Value::as_table)
        .and_then(|mcp| mcp.get(name))
        .cloned()
        .with_context(|| format!("no MCP server named '{name}' in {}", path.display()))?;
    value
        .try_into()
        .with_context(|| format!("invalid MCP server '{name}' in {}", path.display()))
}

/// What a configuration load registers for an entry [`read_mcp_entry`] found
/// in `path`, for configuring the running server: a JSON file's references
/// are resolved as at load. The file always gets the entry as read.
fn loaded_mcp_entry(path: &Path, entry: McpConfigureRequest) -> McpConfigureRequest {
    if path.extension().is_some_and(|value| value != "toml") {
        jsonconfig::resolve_mcp_entry(entry)
    } else {
        entry
    }
}

fn mcp_config_for_display(
    entry: &McpConfigureRequest,
    show_secrets: bool,
) -> Result<serde_json::Value> {
    use haarness_core::redact;
    let mut value = serde_json::to_value(entry)?;
    if !show_secrets {
        for field in ["env", "headers"] {
            if let Some(values) = value
                .get_mut(field)
                .and_then(serde_json::Value::as_object_mut)
            {
                for value in values.values_mut() {
                    *value = serde_json::Value::String(redact::REDACTED.into());
                }
            }
        }
        if value.get("headersHelper").is_some() {
            value["headersHelper"] = serde_json::Value::String(redact::REDACTED.into());
        }
        // A server URL may carry a key in its user name or query, and a
        // local server's arguments a `--api-key` value; the rest of each
        // stays readable.
        if let Some(url) = &entry.url {
            value["url"] = serde_json::Value::String(redact::url(url).into_owned());
        }
        if !entry.args.is_empty() {
            value["args"] =
                serde_json::json!(redact::command_args(entry.command.as_deref(), &entry.args));
        }
    }
    Ok(value)
}

fn scoped_config_files(paths: &Paths, workspace: &Path, project: bool) -> Vec<PathBuf> {
    let mut files = Vec::new();
    if project {
        for directory in layout::project_directories(workspace) {
            files.push(directory.join(".haarness/cloud/haarness.json"));
            files.push(directory.join(".haarness/config.toml"));
            for root in [
                directory.clone(),
                directory.join(".opencode"),
                directory.join(".haarness"),
            ] {
                for name in [
                    "opencode.jsonc",
                    "opencode.json",
                    "haarness.jsonc",
                    "haarness.json",
                ] {
                    files.push(root.join(name));
                }
            }
        }
    } else {
        files.push(paths.config.clone());
        for name in [
            "opencode.jsonc",
            "opencode.json",
            "haarness.jsonc",
            "haarness.json",
        ] {
            files.push(paths.config_dir().join(name));
        }
    }
    files
}
fn scoped_config_target(paths: &Paths, workspace: &Path, project: bool) -> PathBuf {
    scoped_config_files(paths, workspace, project)
        .into_iter()
        .rev()
        .find(|path| {
            path.exists()
                && path
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with("haarness."))
        })
        .or_else(|| {
            let path = if project {
                workspace.join(".haarness/config.toml")
            } else {
                paths.config.clone()
            };
            path.exists().then_some(path)
        })
        .unwrap_or_else(|| {
            if project {
                workspace.join("haarness.json")
            } else {
                paths.config_dir().join("haarness.json")
            }
        })
}
fn mcp_entry_target(paths: &Paths, workspace: &Path, project: bool, name: &str) -> PathBuf {
    scoped_config_files(paths, workspace, project)
        .into_iter()
        .rev()
        .find(|path| read_mcp_entry(path, name).is_ok())
        .unwrap_or_else(|| scoped_config_target(paths, workspace, project))
}

fn mcp_config_target(paths: &Paths, workspace: &Path, project: bool) -> PathBuf {
    scoped_config_target(paths, workspace, project)
}

/// MCP server `name` as written in the global (or project) configuration,
/// else in the system folder, for a command that only reads it.
fn mcp_entry_or_system(
    paths: &Paths,
    workspace: &Path,
    project: bool,
    name: &str,
) -> Result<(PathBuf, McpConfigureRequest)> {
    let target = mcp_entry_target(paths, workspace, project, name);
    match read_mcp_entry(&target, name) {
        Ok(entry) => Ok((target, entry)),
        Err(error) => system_mcp_entry(workspace, name).ok_or(error),
    }
}

/// A server only the system folder defines cannot be removed: say how to stop
/// using it instead.
fn refuse_base_mcp_removal(
    paths: &Paths,
    workspace: &Path,
    name: &str,
    project: bool,
) -> Result<()> {
    let defined = scoped_config_files(paths, workspace, project)
        .iter()
        .any(|path| read_mcp_entry(path, name).is_ok());
    if let Some((source, _)) = system_mcp_entry(workspace, name).filter(|_| !defined) {
        anyhow::bail!(
            "MCP server '{name}' comes from the system folder ({}), which Haarness does not change. Turn it off instead: haarness mcp disable {name}",
            source.display()
        );
    }
    Ok(())
}

/// The system folder's file that defines MCP server `name`, the one loading
/// reads last, and the entry as written there.
fn system_mcp_entry(workspace: &Path, name: &str) -> Option<(PathBuf, McpConfigureRequest)> {
    let base = layout::SystemFolder::for_workspace(workspace)?;
    [
        "haarness.json",
        "haarness.jsonc",
        "opencode.json",
        "opencode.jsonc",
    ]
    .into_iter()
    .filter_map(|file| base.entry(file))
    .find_map(|path| {
        read_mcp_entry(&path, name)
            .ok()
            .map(|entry| (path.clone(), entry))
    })
}

/// Whether a layer above the system folder (global or project) defines MCP
/// server `name`: then that entry is the one in effect and the one to edit.
fn mcp_defined_above_system(paths: &Paths, workspace: &Path, name: &str) -> bool {
    [false, true].into_iter().any(|project| {
        scoped_config_files(paths, workspace, project)
            .iter()
            .any(|path| read_mcp_entry(path, name).is_ok())
    })
}

/// Before an edit of MCP server `name` in the global (or, with `project`,
/// the project) configuration: when only the system folder defines it, copy
/// the system folder's entry in effect, as written, into the layer's file,
/// which then overrides it. Haarness never changes the system folder, so an
/// edit of its server is the person's own version.
fn adopt_system_mcp_entry(
    paths: &Paths,
    workspace: &Path,
    name: &str,
    project: bool,
) -> Result<()> {
    if mcp_defined_above_system(paths, workspace, name) {
        return Ok(());
    }
    let Some((source, entry)) = system_mcp_entry(workspace, name) else {
        return Ok(());
    };
    let target = scoped_config_target(paths, workspace, project);
    let scope = jsonconfig::SaveScope::of(project, workspace);
    if target.extension().is_some_and(|value| value != "toml") {
        jsonconfig::write_entry(
            &target,
            &scope,
            "mcp",
            name,
            Some(raw_config_entry(&source, "mcp", name)?),
        )
    } else {
        write_mcp_entry(&target, &scope, name, Some(&entry))
    }
}

/// After MCP server `name` is turned back on: when the person's copy in the
/// global (or project) file is the system folder's entry apart from `enabled`,
/// remove it, so the system folder's applies again and its later changes reach
/// the person. Returns the system folder's file when it does.
fn release_base_mcp_copy(
    paths: &Paths,
    workspace: &Path,
    name: &str,
    project: bool,
) -> Result<Option<PathBuf>> {
    let Some((source, base)) = system_mcp_entry(workspace, name) else {
        return Ok(None);
    };
    let target = mcp_entry_target(paths, workspace, project, name);
    let Ok(mine) = read_mcp_entry(&target, name) else {
        return Ok(None);
    };
    let comparable = |entry: &McpConfigureRequest| {
        let mut entry = entry.clone();
        entry.enabled = true;
        serde_json::to_value(entry).ok()
    };
    if !mine.enabled || !base.enabled || comparable(&mine) != comparable(&base) {
        return Ok(None);
    }
    write_mcp_entry(
        &target,
        &jsonconfig::SaveScope::of(project, workspace),
        name,
        None,
    )?;
    Ok(Some(source))
}

/// The `section.name` entry of a configuration file as written, as JSON.
fn raw_config_entry(path: &Path, section: &str, name: &str) -> Result<serde_json::Value> {
    let root = if path.extension().is_some_and(|value| value != "toml") {
        jsonconfig::read_json(path)
            .map_err(anyhow::Error::msg)?
            .unwrap_or_default()
    } else {
        serde_json::to_value(toml::from_str::<toml::Value>(&fs::read_to_string(path)?)?)?
    };
    root.get(section)
        .and_then(|entries| entries.get(name))
        .filter(|entry| entry.is_object())
        .cloned()
        .with_context(|| format!("no {section} entry named '{name}' in {}", path.display()))
}

/// Sets only `fields` of the `section.name` entry (`None` removes a key),
/// leaving its other keys as written. JSON keeps the file's comments and
/// formatting; TOML round-trips its values and loses its comments.
fn write_entry_fields(
    path: &Path,
    scope: &jsonconfig::SaveScope,
    section: &str,
    name: &str,
    fields: Vec<(String, Option<serde_json::Value>)>,
) -> Result<()> {
    if fields.is_empty() {
        return Ok(());
    }
    if path.extension().is_some_and(|value| value != "toml") {
        return jsonconfig::write_entry_fields(path, scope, section, name, fields);
    }
    let missing = || format!("no {section} entry named '{name}' in {}", path.display());
    jsonconfig::replace_config_file(path, jsonconfig::ConfigMode::Kept, scope, |text| {
        let mut root: toml::Value = toml::from_str(text.with_context(missing)?)?;
        let entry = root
            .get_mut(section)
            .and_then(|entries| entries.get_mut(name))
            .and_then(toml::Value::as_table_mut)
            .with_context(missing)?;
        for (key, value) in fields {
            match value {
                Some(value) => {
                    entry.insert(key, toml::Value::try_from(value)?);
                }
                None => {
                    entry.remove(&key);
                }
            }
        }
        Ok(toml::to_string_pretty(&root)?)
    })
}

/// Saves `after`, an edit of the MCP entry `before` read from `path`: only
/// what changed is written, under the entry's own keys and in its own
/// shape, so an entry another tool reads (an `opencode.json` one with
/// `type`, a `command` list and `environment`) stays one it can read, and
/// keys Haarness does not know stay.
fn write_mcp_changes(
    path: &Path,
    scope: &jsonconfig::SaveScope,
    name: &str,
    before: &McpConfigureRequest,
    after: &McpConfigureRequest,
) -> Result<()> {
    let raw = raw_config_entry(path, "mcp", name)?;
    write_entry_fields(path, scope, "mcp", name, mcp_changes(&raw, before, after))
}

/// The keys to write into the entry `raw` (as written) for the edit from
/// `before` to `after`.
fn mcp_changes(
    raw: &serde_json::Value,
    before: &McpConfigureRequest,
    after: &McpConfigureRequest,
) -> Vec<(String, Option<serde_json::Value>)> {
    use serde_json::{Value, json};
    let has = |key: &str| raw.get(key).is_some();
    let mut fields: Vec<(String, Option<Value>)> = Vec::new();
    if before.command != after.command || before.args != after.args {
        if raw.get("command").is_some_and(Value::is_array) {
            // `command` names the program and its arguments together.
            let parts: Vec<&str> = after
                .command
                .iter()
                .chain(&after.args)
                .map(String::as_str)
                .collect();
            fields.push(("command".into(), Some(json!(parts))));
            if has("args") {
                fields.push(("args".into(), None));
            }
        } else {
            if before.command != after.command {
                fields.push(("command".into(), after.command.clone().map(Value::String)));
            }
            if before.args != after.args {
                fields.push(("args".into(), Some(json!(after.args))));
            }
        }
    }
    if before.env != after.env {
        let opencode = matches!(
            raw.get("type").and_then(Value::as_str),
            Some("local" | "remote")
        );
        let key = if has("environment") || (opencode && !has("env")) {
            "environment"
        } else {
            "env"
        };
        fields.push((key.into(), Some(json!(after.env))));
    }
    if before.url != after.url {
        fields.push(("url".into(), after.url.clone().map(Value::String)));
    }
    if before.headers != after.headers {
        fields.push(("headers".into(), Some(json!(after.headers))));
    }
    if before.apps != after.apps {
        // On is the default, so turning apps back on drops the key.
        fields.push(("apps".into(), after.apps.filter(|on| !on).map(Value::Bool)));
    }
    let opencode = matches!(
        raw.get("type").and_then(Value::as_str),
        Some("local" | "remote")
    );
    if opencode {
        // opencode takes `oauth` as `false` or an object holding `clientId`
        // and a space-separated `scope`, never `true` or the other keys.
        if before.oauth != after.oauth
            || before.oauth_client_id != after.oauth_client_id
            || before.oauth_scopes != after.oauth_scopes
        {
            let value = if after.oauth == Some(false) {
                Some(Value::Bool(false))
            } else {
                let had_object = raw.get("oauth").is_some_and(Value::is_object);
                let mut object = raw
                    .get("oauth")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                match &after.oauth_client_id {
                    Some(client) => object.insert("clientId".into(), json!(client)),
                    None => object.remove("clientId"),
                };
                if after.oauth_scopes.is_empty() {
                    object.remove("scope");
                } else {
                    object.insert("scope".into(), json!(after.oauth_scopes.join(" ")));
                }
                (after.oauth == Some(true) || had_object || !object.is_empty())
                    .then_some(Value::Object(object))
            };
            fields.push(("oauth".into(), value));
        }
        if before.enabled != after.enabled {
            fields.push(("enabled".into(), Some(Value::Bool(after.enabled))));
        }
        return fields;
    }
    if before.oauth != after.oauth {
        fields.push(("oauth".into(), after.oauth.map(Value::Bool)));
    }
    // A Claude-style entry keeps its client and scopes under `auth`.
    let mut auth = raw.get("auth").filter(|auth| auth.is_object()).cloned();
    let mut auth_changed = false;
    for (key, nested, value) in [
        (
            "oauthClientId",
            "clientId",
            (before.oauth_client_id != after.oauth_client_id)
                .then(|| after.oauth_client_id.clone().map(Value::String)),
        ),
        (
            "oauthScopes",
            "scopes",
            (before.oauth_scopes != after.oauth_scopes)
                .then(|| (!after.oauth_scopes.is_empty()).then(|| json!(after.oauth_scopes))),
        ),
    ] {
        let Some(value) = value else {
            continue;
        };
        match auth.as_mut().and_then(Value::as_object_mut) {
            Some(auth) if auth.contains_key(nested) => {
                match value {
                    Some(value) => auth.insert(nested.into(), value),
                    None => auth.remove(nested),
                };
                auth_changed = true;
            }
            _ => fields.push((key.into(), value)),
        }
    }
    if auth_changed {
        fields.push(("auth".into(), auth));
    }
    if before.enabled != after.enabled {
        if has("disabled") && !has("enabled") {
            fields.push(("disabled".into(), Some(Value::Bool(!after.enabled))));
        } else {
            fields.push(("enabled".into(), Some(Value::Bool(after.enabled))));
        }
    }
    fields
}

/// Upsert or delete `[mcp.<name>]` in a TOML config file. TOML round-trips
/// through `toml::Value`, so comments in the file are not preserved — noted
/// in the CLI docs; JSON configs remain untouched.
fn write_mcp_entry(
    path: &Path,
    scope: &jsonconfig::SaveScope,
    name: &str,
    entry: Option<&McpConfigureRequest>,
) -> Result<()> {
    if path.extension().is_some_and(|value| value != "toml") {
        return jsonconfig::write_entry(
            path,
            scope,
            "mcp",
            name,
            entry.map(serde_json::to_value).transpose()?,
        );
    }
    jsonconfig::replace_config_file(path, jsonconfig::ConfigMode::Kept, scope, |text| {
        let mut root: toml::Value = match text {
            Some(text) => toml::from_str(text)?,
            None => toml::Value::Table(toml::map::Map::new()),
        };
        let table = root.as_table_mut().context("config root must be a table")?;
        let mcp = table
            .entry("mcp")
            .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
            .as_table_mut()
            .context("[mcp] must be a table")?;
        match entry {
            Some(entry) => {
                let mut server = toml::map::Map::new();
                server.insert(
                    "transport".into(),
                    toml::Value::String(entry.transport.clone()),
                );
                if let Some(command) = &entry.command {
                    server.insert("command".into(), toml::Value::String(command.clone()));
                }
                if !entry.args.is_empty() {
                    server.insert(
                        "args".into(),
                        toml::Value::Array(
                            entry
                                .args
                                .iter()
                                .map(|arg| toml::Value::String(arg.clone()))
                                .collect(),
                        ),
                    );
                }
                if !entry.env.is_empty() {
                    server.insert(
                        "env".into(),
                        toml::Value::Table(
                            entry
                                .env
                                .iter()
                                .map(|(key, value)| {
                                    (key.clone(), toml::Value::String(value.clone()))
                                })
                                .collect(),
                        ),
                    );
                }
                if let Some(cwd) = &entry.cwd {
                    server.insert("cwd".into(), toml::Value::String(cwd.clone()));
                }
                if let Some(url) = &entry.url {
                    server.insert("url".into(), toml::Value::String(url.clone()));
                }
                if !entry.headers.is_empty() {
                    server.insert(
                        "headers".into(),
                        toml::Value::Table(
                            entry
                                .headers
                                .iter()
                                .map(|(key, value)| {
                                    (key.clone(), toml::Value::String(value.clone()))
                                })
                                .collect(),
                        ),
                    );
                }
                if let Some(helper) = &entry.headers_helper {
                    server.insert("headersHelper".into(), toml::Value::String(helper.clone()));
                }
                if let Some(timeout) = entry.timeout_ms {
                    server.insert(
                        "timeoutMs".into(),
                        toml::Value::Integer(i64::try_from(timeout).unwrap_or(i64::MAX)),
                    );
                }
                if let Some(oauth) = entry.oauth {
                    server.insert("oauth".into(), toml::Value::Boolean(oauth));
                }
                if let Some(client_id) = &entry.oauth_client_id {
                    server.insert(
                        "oauthClientId".into(),
                        toml::Value::String(client_id.clone()),
                    );
                }
                if !entry.oauth_scopes.is_empty() {
                    server.insert(
                        "oauthScopes".into(),
                        toml::Value::Array(
                            entry
                                .oauth_scopes
                                .iter()
                                .map(|scope| toml::Value::String(scope.clone()))
                                .collect(),
                        ),
                    );
                }
                if let Some(apps) = entry.apps {
                    server.insert("apps".into(), toml::Value::Boolean(apps));
                }
                server.insert("enabled".into(), toml::Value::Boolean(entry.enabled));
                mcp.insert(name.to_owned(), toml::Value::Table(server));
            }
            None => {
                if mcp.remove(name).is_none() {
                    anyhow::bail!("no MCP server named '{name}' in {}", path.display());
                }
            }
        }
        if mcp.is_empty() {
            table.remove("mcp");
        }
        Ok(toml::to_string_pretty(&root)?)
    })
}

fn provider_config_target(paths: &Paths, workspace: &Path, project: bool) -> PathBuf {
    scoped_config_target(paths, workspace, project)
}

/// Upsert or delete `[providers.<id>]`. Like MCP management, this intentionally
/// round-trips TOML values and therefore does not preserve comments.
fn write_provider_entry(
    path: &Path,
    scope: &jsonconfig::SaveScope,
    id: &str,
    entry: Option<&ProviderSection>,
) -> Result<()> {
    if path.extension().is_some_and(|value| value != "toml") {
        return jsonconfig::write_entry(
            path,
            scope,
            "providers",
            id,
            entry.map(serde_json::to_value).transpose()?,
        );
    }
    jsonconfig::replace_config_file(path, jsonconfig::ConfigMode::Kept, scope, |text| {
        let mut root: toml::Value = match text {
            Some(text) => toml::from_str(text)?,
            None => toml::Value::Table(toml::map::Map::new()),
        };
        let table = root.as_table_mut().context("config root must be a table")?;
        let providers = table
            .entry("providers")
            .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
            .as_table_mut()
            .context("[providers] must be a table")?;
        match entry {
            Some(entry) => {
                let mut provider = toml::map::Map::new();
                provider.insert(
                    "protocol".into(),
                    toml::Value::String(entry.protocol.clone()),
                );
                if let Some(name) = &entry.name {
                    provider.insert("name".into(), toml::Value::String(name.clone()));
                }
                if let Some(url) = &entry.base_url {
                    provider.insert("base_url".into(), toml::Value::String(url.clone()));
                }
                if let Some(variable) = &entry.api_key_env {
                    provider.insert("api_key_env".into(), toml::Value::String(variable.clone()));
                }
                if !entry.headers.is_empty() {
                    provider.insert(
                        "headers".into(),
                        toml::Value::Table(
                            entry
                                .headers
                                .iter()
                                .map(|(name, value)| {
                                    (name.clone(), toml::Value::String(value.clone()))
                                })
                                .collect(),
                        ),
                    );
                }
                if !entry.models.is_empty() {
                    provider.insert(
                        "models".into(),
                        toml::Value::Array(
                            entry
                                .models
                                .iter()
                                .map(|model| toml::Value::String(model.clone()))
                                .collect(),
                        ),
                    );
                }
                provider.insert(
                    "requires_auth".into(),
                    toml::Value::Boolean(entry.requires_auth),
                );
                for (key, seconds) in [
                    ("stream_idle_timeout", entry.stream_idle_timeout),
                    ("request_timeout", entry.request_timeout),
                ] {
                    if let Some(seconds) = seconds {
                        provider.insert(
                            key.into(),
                            toml::Value::Integer(i64::try_from(seconds).unwrap_or(i64::MAX)),
                        );
                    }
                }
                if let Some(integration) = &entry.integration {
                    provider.insert("integration".into(), toml::Value::try_from(integration)?);
                }
                providers.insert(id.to_owned(), toml::Value::Table(provider));
            }
            None => {
                if providers.remove(id).is_none() {
                    anyhow::bail!("no custom provider named '{id}' in {}", path.display());
                }
            }
        }
        if providers.is_empty() {
            table.remove("providers");
        }
        Ok(toml::to_string_pretty(&root)?)
    })
}

/// Linux keeps its trusted roots in a package (ca-certificates) that minimal
/// systems and container images leave out. Every HTTPS client then fails to
/// build, which surfaced only as a server that exited during startup.
#[cfg(all(unix, not(target_vendor = "apple")))]
fn system_certificate_count() -> usize {
    rustls_native_certs::load_native_certs().certs.len()
}

#[cfg(all(unix, not(target_vendor = "apple")))]
fn require_system_certificates() -> Result<()> {
    if system_certificate_count() == 0 {
        anyhow::bail!(
            "No trusted CA certificates were found on this system, so Haarness cannot make HTTPS connections. \
             Install your distribution's ca-certificates package (for example `sudo apt install ca-certificates`), \
             or point SSL_CERT_FILE at a certificate bundle."
        );
    }
    Ok(())
}

fn doctor(paths: &Paths, workspace: &Path, project_config: bool) -> Result<()> {
    let report = haarness_opentui::doctor()?;
    println!("Haarness {}", env!("CARGO_PKG_VERSION"));
    println!("OpenTUI {} ({})", report.version, report.target);
    println!("native: {}", report.path.display());
    println!("sha256: {}", report.sha256);
    println!("symbols: {}", report.symbols.join(", "));
    let ripgrep = haarness_ripgrep::binary_path()?;
    let output = std::process::Command::new(&ripgrep)
        .arg("--version")
        .output()?;
    anyhow::ensure!(output.status.success(), "bundled ripgrep failed to execute");
    println!(
        "ripgrep: {} ({})",
        haarness_ripgrep::VERSION,
        haarness_ripgrep::TARGET
    );
    println!("rg: {}", ripgrep.display());
    println!("rg sha256: {}", haarness_ripgrep::SHA256);
    println!("data: {}", paths.data.display());
    println!("config: {}", paths.config_dir().display());
    if let Some(base) = crate::layout::system_config_dir() {
        // Read below the global folder, never written: see
        // docs/CONFIGURATION-SCOPES.md#system-folder.
        if base.is_dir() {
            println!("system config: {}", base.display());
        } else {
            println!("system config: {} (not found)", base.display());
        }
    }
    #[cfg(all(unix, not(target_vendor = "apple")))]
    match system_certificate_count() {
        0 => println!("certificates: none found (install ca-certificates or set SSL_CERT_FILE)"),
        count => println!("certificates: {count} trusted roots"),
    }
    println!("{}", browser::doctor_line(&paths.data));
    println!("permissions: application-level policy (not an operating-system sandbox)");
    let layers = jsonconfig::load_layers(
        paths.config_dir(),
        haarness_protocol::home_dir().as_deref(),
        workspace,
        project_config,
        &[],
    );
    println!("{}", auto_review_line(&layers));
    // What a load of this configuration leaves out or cannot read, which
    // the log also records: a project's instruction entry outside it, say.
    for warning in &layers.warnings {
        println!("config warning: {warning}");
    }
    for error in &layers.errors {
        println!("config error: {error}");
    }
    Ok(())
}

/// Which model Auto's reviewer asks, as `haarness doctor` names it.
fn auto_review_line(layers: &jsonconfig::JsonLayers) -> String {
    let review = &layers.auto_review;
    if !review.enabled {
        return "auto review: off (Auto approves eligible requests once)".into();
    }
    let model = review.model.clone().map_or_else(
        || {
            review.small_model.as_ref().map_or_else(
                || "each chat's own model".to_owned(),
                |small| {
                    format!(
                        "{small} (small_model) for chats on its provider, then each chat's own model"
                    )
                },
            )
        },
        |model| format!("{model} (auto_review.model)"),
    );
    format!(
        "auto review: {model}, timeout {}s",
        review.timeout.as_secs()
    )
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct FileConfig {
    execution: BTreeMap<String, serde_json::Value>,
    defaults: Option<DefaultsSection>,
    experimental: Option<ExperimentalSection>,
    /// `[permissions]`, in the order written: later rules override earlier ones.
    permissions: Option<toml::Table>,
    compaction: Option<CompactionSection>,
    snapshots: Option<SnapshotsSection>,
    tools: Option<ToolsSection>,
    #[serde(alias = "toolAvailability")]
    tool_availability: BTreeMap<String, bool>,
    #[serde(alias = "lazyTools")]
    lazy_tools: Option<LazyToolsSection>,
    lsp: Option<haarness_language::LspConfig>,
    formatter: Option<haarness_language::FormatterConfig>,
    providers: BTreeMap<String, ProviderSection>,
    /// Project provider entries the configuration loader ignored, and why.
    #[serde(skip)]
    provider_notices: Vec<String>,
    /// The ids of `providers` only a project's configuration defines (see
    /// [`key_addresses`]).
    #[serde(skip)]
    project_providers: std::collections::BTreeSet<String>,
    mcp: BTreeMap<String, McpConfigureRequest>,
    /// The servers of `mcp` the system folder defines and no layer above it.
    #[serde(skip)]
    base_mcp: std::collections::BTreeSet<String>,
    /// Opt-in discovery of Claude Code home/project files.
    compatibility: Option<CompatibilitySection>,
    /// `compatibility.claude_code` as the person's own configuration set it,
    /// before any project layer: what decides their `~/.claude` files. The
    /// configuration loader sets it; `None` reads `compatibility` instead.
    #[serde(skip)]
    person_claude_code: Option<ClaudeCodeCompatibility>,
    /// Extra skill folders and remote skill indexes (`skills`).
    skills: Option<SkillsSection>,
    /// How Auto's reviewer works. The configuration loader merges it layer
    /// by layer, keeping a project to stricter settings
    /// (`JsonLayers::auto_review`).
    #[serde(alias = "autoReview")]
    auto_review: Option<AutoReviewSection>,
}

/// `auto_review` / `[auto_review]` of one configuration file.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
struct AutoReviewSection {
    enabled: Option<bool>,
    model: Option<String>,
    environment: Vec<String>,
    allow: Vec<String>,
    block: Vec<String>,
    /// Seconds.
    timeout: Option<u64>,
}

/// `[compatibility]` / `{"compatibility": …}`: ecosystem file discovery that
/// is off unless explicitly enabled.
#[derive(Default, Clone, Deserialize)]
#[serde(default)]
struct CompatibilitySection {
    #[serde(alias = "claudeCode")]
    claude_code: Option<ClaudeCodeCompatibility>,
}

/// `compatibility.claude_code`: every category defaults to off, and
/// `enabled = false` switches all of them off regardless of the individual
/// toggles (the application master switch). A project's configuration
/// decides only the project's own files; see [`ClaudeCompat`].
#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize)]
#[serde(default)]
struct ClaudeCodeCompatibility {
    enabled: Option<bool>,
    /// `CLAUDE.md`, `.claude/CLAUDE.md`, `CONTEXT.md`, `*.local.md` and
    /// `~/.claude/CLAUDE.md` join the instruction set.
    instructions: Option<bool>,
    /// `.claude/agents/*.md` (project walk-up and `~/.claude/agents`).
    agents: Option<bool>,
    /// `.claude/skills` and `~/.claude/skills`.
    skills: Option<bool>,
    /// `.claude/commands` and `~/.claude/commands`.
    commands: Option<bool>,
}
impl ClaudeCodeCompatibility {
    fn category(&self, toggle: Option<bool>) -> bool {
        self.enabled != Some(false) && toggle == Some(true)
    }
    fn instructions(&self) -> bool {
        self.category(self.instructions)
    }
    fn agents(&self) -> bool {
        self.category(self.agents)
    }
    fn skills(&self) -> bool {
        self.category(self.skills)
    }
    fn commands(&self) -> bool {
        self.category(self.commands)
    }
    fn any(&self) -> bool {
        self.instructions() || self.agents() || self.skills() || self.commands()
    }
}

/// The Claude Code compatibility toggles in effect, by whose files they
/// decide. The person's `~/.claude` files follow the person's configuration
/// alone, so a repository's configuration can neither switch them off nor on;
/// a project's own files (its `CLAUDE.md` family and `.claude` folders) follow
/// the project's configuration over the person's.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct ClaudeCompat {
    person: ClaudeCodeCompatibility,
    project: ClaudeCodeCompatibility,
}
impl ClaudeCompat {
    /// The toggles for a project's files, or for the person's.
    fn files(&self, project: bool) -> &ClaudeCodeCompatibility {
        if project { &self.project } else { &self.person }
    }
    fn any(&self) -> bool {
        self.person.any() || self.project.any()
    }
}

/// The effective Claude Code compatibility toggles of a merged configuration.
fn claude_compat(config: &FileConfig) -> ClaudeCompat {
    let project = config
        .compatibility
        .as_ref()
        .and_then(|section| section.claude_code.clone())
        .unwrap_or_default();
    ClaudeCompat {
        person: config
            .person_claude_code
            .clone()
            .unwrap_or_else(|| project.clone()),
        project,
    }
}

/// `skills`: `paths` are additional skill roots (`~/` and workspace-relative
/// paths allowed); `urls` name remote skill indexes whose `index.json` lists
/// skills to cache under the data directory.
#[derive(Default, Clone, Deserialize)]
#[serde(default)]
struct SkillsSection {
    paths: Vec<String>,
    urls: Vec<String>,
}

/// `[providers.<id>]`: a supported custom wire protocol, a preset override,
/// or `enabled = false` to suppress a preset/auto-detected provider.
#[derive(Clone, Deserialize, Serialize)]
#[serde(default)]
struct ProviderSection {
    #[serde(skip_serializing_if = "Option::is_none")]
    integration: Option<router_connection::Integration>,
    /// Wire protocol. `kind` remains a deserialization alias for configs made
    /// before the protocol boundary was named explicitly.
    #[serde(alias = "kind")]
    protocol: String,
    name: Option<String>,
    base_url: Option<String>,
    api_key_env: Option<String>,
    api_key_envs: Vec<String>,
    /// Additional request headers. A value exactly matching `${NAME}` is read
    /// from that environment variable without storing the secret in TOML.
    headers: BTreeMap<String, String>,
    models: Vec<String>,
    reasoning: Option<bool>,
    images: Option<bool>,
    video: Option<bool>,
    tools: Option<bool>,
    context_window: Option<u64>,
    max_output_tokens: Option<u64>,
    /// Let managed Chat Completions gateways choose a budget-aware output allowance.
    server_output_limit: bool,
    /// Set false only for an endpoint that intentionally accepts unauthenticated calls.
    requires_auth: bool,
    enabled: bool,
    /// Seconds a streamed response may send nothing before it is given up and
    /// retried; 0 never gives up. Default 300, or 0 on a loopback address.
    #[serde(skip_serializing_if = "Option::is_none")]
    stream_idle_timeout: Option<u64>,
    /// Seconds a response that is not streamed (Amazon Bedrock) may take in
    /// all; 0 waits for as long as it takes. Default 900.
    #[serde(skip_serializing_if = "Option::is_none")]
    request_timeout: Option<u64>,
}
impl ProviderSection {
    /// Whether the section sets timeouts and no endpoint: in a later
    /// configuration layer it tunes the earlier definition of its id.
    fn tunes(&self) -> bool {
        self.enabled
            && self.base_url.is_none()
            && (self.stream_idle_timeout.is_some() || self.request_timeout.is_some())
    }

    /// Whether it tunes a provider Haarness has without a definition (a
    /// built-in one, or a local runtime it detects) instead of defining one.
    fn tunes_builtin(&self, id: &str) -> bool {
        self.tunes()
            && haarness_providers::compatible_preset(id).is_none()
            && haarness_providers::builtin_provider(id)
    }
}
impl Default for ProviderSection {
    fn default() -> Self {
        Self {
            protocol: "openai-chat-completions".into(),
            integration: None,
            name: None,
            base_url: None,
            api_key_env: None,
            api_key_envs: Vec::new(),
            headers: BTreeMap::new(),
            models: Vec::new(),
            reasoning: None,
            images: None,
            video: None,
            tools: None,
            context_window: None,
            max_output_tokens: None,
            server_output_limit: false,
            requires_auth: true,
            enabled: true,
            stream_idle_timeout: None,
            request_timeout: None,
        }
    }
}

/// A project's configuration may add providers and tune the ones Haarness
/// ships or the user configured globally, but not move them to another
/// address: requests to a provider id carry the credential stored for that
/// id. Such an entry falls back to the global definition (or to none), and
/// the returned notice says so.
fn guard_project_providers(
    global: &BTreeMap<String, ProviderSection>,
    merged: &mut BTreeMap<String, ProviderSection>,
) -> Vec<String> {
    let redirected: Vec<(String, String)> = merged
        .iter()
        .filter_map(|(id, section)| {
            let url = section.base_url.as_deref().filter(|_| section.enabled)?;
            let trusted = match global.get(id) {
                Some(global) => global.base_url.as_deref(),
                None if haarness_providers::builtin_provider(id) => None,
                None => return None,
            }
            .or_else(|| haarness_providers::compatible_preset(id).map(|preset| preset.base_url));
            trusted
                .is_none_or(|trusted| trusted.trim_end_matches('/') != url.trim_end_matches('/'))
                .then(|| (id.clone(), url.to_owned()))
        })
        .collect();
    redirected
        .into_iter()
        .map(|(id, url)| {
            match global.get(&id) {
                Some(section) => merged.insert(id.clone(), section.clone()),
                None => merged.remove(&id),
            };
            format!(
                "Provider {id}: ignored the project's base_url {url}. A project cannot send a built-in or globally configured provider to another address, because its requests carry the credentials stored for {id}. Give the project's endpoint its own provider id."
            )
        })
        .collect()
}

/// The providers of `merged` that only a project's configuration defines:
/// none Haarness ships and none the person's own configuration (`global`,
/// the system folder's included) names.
fn project_defined_providers(
    global: &BTreeMap<String, ProviderSection>,
    merged: &BTreeMap<String, ProviderSection>,
) -> std::collections::BTreeSet<String> {
    merged
        .keys()
        .filter(|id| !global.contains_key(*id) && !haarness_providers::builtin_provider(id))
        .cloned()
        .collect()
}

/// Compile `[providers.*]` into protocol-specific instances plus the set of
/// suppressed provider ids.
fn provider_instances(
    config: &FileConfig,
    credentials: &HashMap<String, String>,
    fence: &key_addresses::KeyFence,
) -> (
    Vec<haarness_providers::ProviderInstance>,
    std::collections::HashSet<String>,
) {
    let mut instances = Vec::new();
    let mut disabled = std::collections::HashSet::new();
    for notice in &config.provider_notices {
        eprintln!("{notice}");
        tracing::warn!("config: {notice}");
    }
    for line in fence.log_lines() {
        eprintln!("{line}");
        tracing::warn!("config: {line}");
    }
    for (id, section) in &config.providers {
        if !section.enabled {
            disabled.insert(id.clone());
            continue;
        }
        if section.tunes_builtin(id) {
            continue;
        }
        let Ok(protocol) = haarness_providers::CompatibleProtocol::parse(&section.protocol) else {
            eprintln!(
                "Provider {id}: unsupported protocol {}; skipped.",
                section.protocol
            );
            continue;
        };
        if section.video == Some(true)
            && !matches!(
                protocol,
                haarness_providers::CompatibleProtocol::GeminiGenerateContent
                    | haarness_providers::CompatibleProtocol::GoogleVertex
            )
        {
            eprintln!(
                "Provider {id}: video=true is supported only by gemini-generate-content; skipped."
            );
            continue;
        }
        let headers = match provider_headers(&section.headers) {
            Ok(headers) => headers,
            Err(error) => {
                eprintln!("Provider {id}: {error}; skipped.");
                continue;
            }
        };
        let preset = haarness_providers::compatible_preset(id);
        if preset.is_some()
            && protocol != haarness_providers::CompatibleProtocol::OpenAiChatCompletions
        {
            eprintln!("Provider {id}: preset protocol mismatch; skipped.");
            continue;
        }
        if preset.is_some_and(|preset| preset.protocol != protocol) {
            eprintln!("Provider {id}: preset protocol mismatch; skipped.");
            continue;
        }
        let Some(base_url) = section
            .base_url
            .clone()
            .or_else(|| preset.map(|preset| preset.base_url.to_owned()))
        else {
            eprintln!("Provider {id}: base_url is required; skipped.");
            continue;
        };
        if let Some(problem) = provider_url_problem(&base_url) {
            eprintln!("Provider {id}: base_url {base_url} can't be used; skipped. {problem}");
            continue;
        }
        let api_key = section
            .api_key_env
            .iter()
            .chain(section.api_key_envs.iter())
            .find_map(|variable| std::env::var(variable).ok())
            .or_else(|| {
                preset.and_then(|preset| {
                    preset
                        .api_key_envs
                        .iter()
                        .find_map(|variable| std::env::var(variable).ok())
                })
            });
        let stored = !fence.withholds(id)
            && (credentials.contains_key(id)
                || preset.is_some_and(|preset| {
                    credentials.contains_key(preset.id)
                        || preset
                            .aliases
                            .iter()
                            .any(|alias| credentials.contains_key(*alias))
                }));
        let authenticated =
            api_key.is_some() || stored || !section.requires_auth || !headers.is_empty();
        let discover_models = section.models.is_empty()
            && authenticated
            && preset.is_none_or(|preset| preset.discover_models);
        let defaults = haarness_providers::CompatibleModelDefaults {
            reasoning: section.reasoning,
            images: section.images,
            video: section.video,
            tools: section.tools,
            // A window of 0 says nothing: the model's own one applies, and no
            // app shows "0 context". An output limit of 0 asks a Chat
            // Completions wire to send none (some gateways refuse
            // `max_tokens`); the other wires always send one, so there it
            // says nothing and thinking keeps its usual room for the answer.
            context_window: section.context_window.filter(|window| *window > 0),
            max_output_tokens: section.max_output_tokens.filter(|limit| {
                *limit > 0
                    || matches!(
                        protocol,
                        haarness_providers::CompatibleProtocol::OpenAiChatCompletions
                            | haarness_providers::CompatibleProtocol::AzureOpenAi
                            | haarness_providers::CompatibleProtocol::GithubCopilot
                    )
            }),
        };
        let instance = haarness_providers::NativeInstance {
            id: id.clone(),
            name: section.name.clone().unwrap_or_else(|| {
                preset.map_or_else(|| id.clone(), |preset| preset.name.to_owned())
            }),
            base_url,
            api_key,
            models: if section.models.is_empty() {
                preset.map_or_else(Vec::new, |preset| {
                    preset
                        .models
                        .iter()
                        .map(|model| (*model).to_owned())
                        .collect()
                })
            } else {
                section.models.clone()
            },
            discover_models,
            model_defaults: defaults,
            assume_authenticated: !section.requires_auth,
            headers,
        };
        // A server the user set up gets the model's reasoning back with its
        // tool calls; a built-in preset defined again here keeps its own rules.
        let replay_observed_reasoning =
            haarness_providers::compatible_preset(&instance.id).is_none();
        instances.push(match protocol {
            haarness_providers::CompatibleProtocol::OpenAiChatCompletions => {
                haarness_providers::ProviderInstance::OpenAiChatCompletions(
                    haarness_providers::CompatibleInstance {
                        id: instance.id,
                        name: instance.name,
                        base_url: instance.base_url,
                        api_key: instance.api_key,
                        models: instance.models,
                        discover_models: instance.discover_models,
                        server_output_limit: section.server_output_limit,
                        replay_observed_reasoning,
                        model_defaults: instance.model_defaults,
                        assume_authenticated: instance.assume_authenticated,
                        headers: instance.headers,
                    },
                )
            }
            haarness_providers::CompatibleProtocol::AnthropicMessages => {
                haarness_providers::ProviderInstance::AnthropicMessages(instance)
            }
            haarness_providers::CompatibleProtocol::GeminiGenerateContent => {
                haarness_providers::ProviderInstance::GeminiGenerateContent(instance)
            }
            haarness_providers::CompatibleProtocol::AzureOpenAi => {
                haarness_providers::ProviderInstance::AzureOpenAi(instance)
            }
            haarness_providers::CompatibleProtocol::GoogleVertex => {
                haarness_providers::ProviderInstance::GoogleVertex(instance)
            }
            haarness_providers::CompatibleProtocol::GithubCopilot => {
                haarness_providers::ProviderInstance::GithubCopilot(instance)
            }
            haarness_providers::CompatibleProtocol::AmazonBedrock => {
                haarness_providers::ProviderInstance::AmazonBedrock(instance)
            }
        });
    }
    (instances, disabled)
}

/// The configured stream limits by provider id (`stream_idle_timeout`,
/// `request_timeout`); providers without either keep the defaults.
/// What makes each of `registry`'s providers the one it is: its section of
/// the configuration (its definition, or the tuning of a built-in one), the
/// stored API keys, and whether it is signed in by any credential (OAuth
/// included), as a digest. A reload keeps a provider whose digest is the
/// same, and its loaded model list with it.
fn provider_fingerprints(
    config: &FileConfig,
    auth: &BTreeMap<String, serde_json::Value>,
    registry: &NativeProviderRegistry,
    fence: &key_addresses::KeyFence,
) -> HashMap<String, String> {
    let credentials = resolved_credentials(auth);
    let mut stored: Vec<_> = credentials.iter().collect();
    stored.sort();
    let stored = serde_json::to_vec(&stored).unwrap_or_default();
    // Signed in with a credential of any kind, OAuth included, under its id
    // or a preset alias: xAI decides when it is built whether to list its
    // models. Whether, not which: a refreshed token changes nothing.
    let signed_in: std::collections::HashSet<&str> = auth
        .iter()
        .filter(|(_, raw)| serde_json::from_value::<Credential>((*raw).clone()).is_ok())
        .flat_map(|(id, _)| {
            std::iter::once(id.as_str())
                .chain(haarness_providers::compatible_preset(id).map(|preset| preset.id))
        })
        .collect();
    haarness_core::ProviderRegistry::list(registry)
        .into_iter()
        .map(|info| {
            let section = config
                .providers
                .get(&info.id)
                .and_then(|section| serde_json::to_vec(section).ok())
                .unwrap_or_default();
            let mut digest = Sha256::new();
            digest.update(&section);
            digest.update([0]);
            digest.update(&stored);
            digest.update([u8::from(signed_in.contains(info.id.as_str()))]);
            // A key saved again for this provider's address, or no longer,
            // changes what it may send.
            digest.update([
                u8::from(fence.withholds(&info.id)),
                u8::from(fence.without_ambient(&info.id)),
            ]);
            (info.id, format!("{:x}", digest.finalize()))
        })
        .collect()
}

fn stream_limits(config: &FileConfig) -> HashMap<String, haarness_core::StreamLimits> {
    config
        .providers
        .iter()
        .filter(|(_, section)| {
            section.enabled
                && (section.stream_idle_timeout.is_some() || section.request_timeout.is_some())
        })
        .map(|(id, section)| {
            (
                id.clone(),
                haarness_core::StreamLimits {
                    idle: section.stream_idle_timeout.map(Duration::from_secs),
                    total: section.request_timeout.map(Duration::from_secs),
                },
            )
        })
        .collect()
}

fn validate_provider_definitions(config: &FileConfig) -> Result<()> {
    for (id, section) in &config.providers {
        if !section.enabled || section.tunes_builtin(id) {
            continue;
        }
        let protocol = haarness_providers::CompatibleProtocol::parse(&section.protocol)
            .map_err(|error| anyhow::anyhow!("provider {id}: {error}"))?;
        if section.video == Some(true)
            && !matches!(
                protocol,
                haarness_providers::CompatibleProtocol::GeminiGenerateContent
                    | haarness_providers::CompatibleProtocol::GoogleVertex
            )
        {
            anyhow::bail!("provider {id}: video=true is supported only by gemini-generate-content");
        }
        provider_headers(&section.headers)
            .map_err(|error| anyhow::anyhow!("provider {id}: {error}"))?;
        let preset = haarness_providers::compatible_preset(id);
        if preset.is_some_and(|preset| preset.protocol != protocol) {
            anyhow::bail!("provider {id}: preset protocol mismatch");
        }
        let base_url = section
            .base_url
            .as_deref()
            .or_else(|| preset.map(|preset| preset.base_url))
            .with_context(|| format!("provider {id}: base_url is required"))?;
        if let Some(problem) = provider_url_problem(base_url) {
            anyhow::bail!("provider {id}: base_url {base_url} can't be used. {problem}");
        }
    }
    Ok(())
}

fn provider_headers(
    configured: &BTreeMap<String, String>,
) -> std::result::Result<haarness_providers::ProviderHeaders, String> {
    let mut headers = BTreeMap::new();
    for (name, value) in configured {
        let value = if let Some(variable) = value
            .strip_prefix("${")
            .and_then(|value| value.strip_suffix('}'))
        {
            if variable.is_empty() || variable.contains(['{', '}']) {
                return Err(format!("invalid environment reference for header {name}"));
            }
            std::env::var(variable).map_err(|_| {
                format!("environment variable {variable} for header {name} is not set")
            })?
        } else {
            value.clone()
        };
        headers.insert(name.clone(), value);
    }
    haarness_providers::ProviderHeaders::parse(headers)
}

#[derive(Default, Clone, Deserialize)]
#[serde(default)]
struct DefaultsSection {
    provider: Option<String>,
    model: Option<String>,
    agent: Option<String>,
    small_model: Option<String>,
    reasoning_effort: Option<String>,
    ultracode: Option<bool>,
    output_style: Option<String>,
    /// `auto` (the default), `review` or `yolo`, for chats with no mode of
    /// their own. A project's file may only make it stricter.
    approval_mode: Option<haarness_protocol::ApprovalMode>,
}

#[derive(Clone, Deserialize)]
#[serde(default)]
struct CompactionSection {
    enabled: bool,
    threshold: f64,
    reserve_output: Option<u64>,
    tail_turns: usize,
    preserve_recent_tokens: u64,
}
impl Default for CompactionSection {
    fn default() -> Self {
        let defaults = haarness_core::CompactionSettings::default();
        Self {
            enabled: defaults.enabled,
            threshold: defaults.threshold,
            reserve_output: defaults.reserve_output,
            tail_turns: defaults.tail_turns,
            preserve_recent_tokens: defaults.preserve_recent_tokens,
        }
    }
}

#[derive(Default, Clone, Deserialize)]
#[serde(default)]
struct ToolsSection {
    max_rounds: Option<u32>,
}

#[derive(Clone, Deserialize)]
#[serde(default)]
struct LazyToolsSection {
    mode: haarness_protocol::LazyToolMode,
    #[serde(alias = "minSavedTokens")]
    min_saved_tokens: u64,
    pin: Vec<String>,
}

impl Default for LazyToolsSection {
    fn default() -> Self {
        let defaults = haarness_core::LazyToolSettings::default();
        Self {
            mode: defaults.mode,
            min_saved_tokens: defaults.min_saved_tokens,
            pin: defaults.pin,
        }
    }
}

#[derive(Default, Clone, Deserialize)]
#[serde(default)]
struct ExperimentalSection {
    #[serde(alias = "goalHarness")]
    goal_harness: Option<GoalHarnessSection>,
}

#[derive(Default, Clone, Deserialize)]
#[serde(default)]
struct GoalHarnessSection {
    #[serde(alias = "tokenBudget")]
    token_budget: Option<u64>,
    #[serde(alias = "maxTurns")]
    max_turns: Option<u32>,
}

#[derive(Clone, Deserialize)]
#[serde(default)]
struct SnapshotsSection {
    enabled: bool,
    /// Days a checkpoint stays restorable. Without a bound the blob store is
    /// append-only: every turn that touches a file keeps another copy forever.
    #[serde(alias = "retentionDays")]
    retention_days: u32,
    /// Checkpoints always kept per thread, however old, so `/undo` still has
    /// somewhere to go in a conversation nobody has touched in a month.
    #[serde(alias = "keepPerThread")]
    keep_per_thread: usize,
}
impl Default for SnapshotsSection {
    fn default() -> Self {
        Self {
            enabled: true,
            retention_days: 7,
            keep_per_thread: 20,
        }
    }
}

// Automatically checkpoint repositories, without scanning an
// entire general folder such as Downloads. Plain folders can opt in explicitly.
fn automatic_snapshots_enabled(config: Option<&SnapshotsSection>, git: bool) -> bool {
    config.map_or(git, |config| config.enabled)
}

/// A chat's own folder ([`haarness_protocol::Thread::directory`]) is
/// checkpointed unless snapshots are turned off: it holds only that chat's
/// files, and Undo there has no Git to fall back on.
fn folder_snapshots_enabled(config: Option<&SnapshotsSection>) -> bool {
    config.is_none_or(|config| config.enabled)
}

/// Reclaim expired checkpoints once at startup and then hourly. Pruning is
/// blocking SQLite work, so it runs on the blocking pool and never competes
/// with the turn path; a failure is logged and retried on the next pass.
/// `retention_days = 0` keeps every checkpoint, and the pass only removes
/// what unfinished captures left.
fn spawn_snapshot_retention(
    snapshots: haarness_store::SqliteSnapshotFolders,
    config: &SnapshotsSection,
) -> tokio::task::JoinHandle<()> {
    let retention = (config.retention_days > 0)
        .then(|| chrono::Duration::days(i64::from(config.retention_days)));
    let keep = config.keep_per_thread;
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(60 * 60));
        loop {
            ticker.tick().await;
            let snapshots = snapshots.clone();
            let report = tokio::task::spawn_blocking(move || match retention {
                Some(retention) => snapshots.prune(retention, keep),
                None => snapshots.sweep(),
            })
            .await;
            match report {
                Ok(Ok(report)) if report != haarness_store::PruneReport::default() => {
                    tracing::info!(
                        snapshots = report.snapshots,
                        blobs = report.blobs,
                        abandoned = report.abandoned,
                        "pruned workspace checkpoints"
                    );
                }
                Ok(Ok(_)) => {}
                Ok(Err(error)) => tracing::warn!(%error, "snapshot retention pass failed"),
                Err(error) => tracing::warn!(%error, "snapshot retention task panicked"),
            }
        }
    })
}

fn load_config(paths: &Paths, workspace: &Path, trust: bool) -> Result<FileConfig> {
    let home = haarness_protocol::home_dir();
    let layers =
        jsonconfig::load_layers(paths.config_dir(), home.as_deref(), workspace, trust, &[]);
    if !layers.errors.is_empty() {
        anyhow::bail!(layers.errors.join("; "));
    }
    let mut config = layers.native;
    config.mcp.extend(layers.mcp);
    config.base_mcp = layers.base_mcp;
    Ok(config)
}

fn merge_file_config(config: &mut FileConfig, project_config: FileConfig) {
    config.execution.extend(project_config.execution);
    config.mcp.extend(project_config.mcp);
    if let Some(defaults) = project_config.defaults {
        let merged = config.defaults.get_or_insert_with(DefaultsSection::default);
        merge_defaults(merged, defaults);
    }
    if let Some(project_permissions) = project_config.permissions {
        // A project's table for a tool replaces the global one here; every
        // layer's own rules follow these in layer order (`JsonLayers::rules`),
        // so the last match still wins.
        config
            .permissions
            .get_or_insert_with(toml::Table::new)
            .extend(project_permissions);
    }
    if project_config.compaction.is_some() {
        config.compaction = project_config.compaction;
    }
    if project_config.tools.is_some() {
        config.tools = project_config.tools;
    }
    config
        .tool_availability
        .extend(project_config.tool_availability);
    if project_config.lazy_tools.is_some() {
        config.lazy_tools = project_config.lazy_tools;
    }
    if project_config.lsp.is_some() {
        config.lsp = project_config.lsp;
    }
    if project_config.formatter.is_some() {
        config.formatter = project_config.formatter;
    }
    if let Some(project) = project_config.experimental {
        merge_experimental(
            config
                .experimental
                .get_or_insert_with(ExperimentalSection::default),
            project,
        );
    }
    if project_config.snapshots.is_some() {
        config.snapshots = project_config.snapshots;
    }
    for (id, section) in project_config.providers {
        match config.providers.get_mut(&id) {
            // A section that only sets timeouts tunes the definition before
            // it instead of replacing it.
            Some(defined) if section.tunes() => {
                defined.stream_idle_timeout =
                    section.stream_idle_timeout.or(defined.stream_idle_timeout);
                defined.request_timeout = section.request_timeout.or(defined.request_timeout);
            }
            _ => {
                config.providers.insert(id, section);
            }
        }
    }
    if let Some(project) = project_config.compatibility {
        let base = config
            .compatibility
            .get_or_insert_with(CompatibilitySection::default);
        if let Some(project) = project.claude_code {
            let claude = base
                .claude_code
                .get_or_insert_with(ClaudeCodeCompatibility::default);
            for (slot, value) in [
                (&mut claude.enabled, project.enabled),
                (&mut claude.instructions, project.instructions),
                (&mut claude.agents, project.agents),
                (&mut claude.skills, project.skills),
                (&mut claude.commands, project.commands),
            ] {
                if value.is_some() {
                    *slot = value;
                }
            }
        }
    }
    if let Some(project) = project_config.skills {
        let base = config.skills.get_or_insert_with(SkillsSection::default);
        for path in project.paths {
            if !base.paths.contains(&path) {
                base.paths.push(path);
            }
        }
        for url in project.urls {
            if !base.urls.contains(&url) {
                base.urls.push(url);
            }
        }
    }
}

fn merge_defaults(base: &mut DefaultsSection, project: DefaultsSection) {
    if project.provider.is_some() {
        base.provider = project.provider;
    }
    if project.model.is_some() {
        base.model = project.model;
    }
    if project.agent.is_some() {
        base.agent = project.agent;
    }
    if project.small_model.is_some() {
        base.small_model = project.small_model;
    }
    if project.reasoning_effort.is_some() {
        base.reasoning_effort = project.reasoning_effort;
    }
    if project.ultracode.is_some() {
        base.ultracode = project.ultracode;
    }
    if project.output_style.is_some() {
        base.output_style = project.output_style;
    }
    // Review in any file wins, so a project cannot loosen a person's choice
    // (and a project's Yolo never gets here: `jsonconfig` drops it).
    if base.approval_mode != Some(haarness_protocol::ApprovalMode::Review) {
        base.approval_mode = project.approval_mode.or(base.approval_mode);
    }
}

fn merge_experimental(base: &mut ExperimentalSection, project: ExperimentalSection) {
    let Some(project) = project.goal_harness else {
        return;
    };
    let base = base
        .goal_harness
        .get_or_insert_with(GoalHarnessSection::default);
    if project.token_budget.is_some() {
        base.token_budget = project.token_budget;
    }
    if project.max_turns.is_some() {
        base.max_turns = project.max_turns;
    }
}

fn apply_json_goal_config(config: &mut FileConfig, layers: &jsonconfig::JsonLayers) {
    if layers.goal_token_budget.is_none() && layers.goal_max_turns.is_none() {
        return;
    }
    let goal = config
        .experimental
        .get_or_insert_with(ExperimentalSection::default)
        .goal_harness
        .get_or_insert_with(GoalHarnessSection::default);
    if layers.goal_token_budget.is_some() {
        goal.token_budget = layers.goal_token_budget;
    }
    if layers.goal_max_turns.is_some() {
        goal.max_turns = layers.goal_max_turns;
    }
}

/// `[permissions]` in the order its rules apply: tool-level string entries
/// first, then each tool's pattern table (`[permissions.bash]` or an inline
/// table), each group in the order the file writes it, except that a `"*"`
/// catch-all reads before its neighbours, as reading the table sorted by name
/// always put it: `"*" = "allow"` written after `"git push*" = "deny"` never
/// overrides that deny. [`compile_permissions`] and the migration to
/// `haarness.json` both read it so.
fn ordered_permissions(map: &toml::Table) -> Vec<(&String, &toml::Value)> {
    let strings = catch_all_first(map.iter().filter(|(_, value)| !value.is_table()));
    let tables = catch_all_first(map.iter().filter(|(_, value)| value.is_table()));
    strings.into_iter().chain(tables).collect()
}

/// `entries` in the order written, with the `"*"` one first.
fn catch_all_first<'a>(
    entries: impl Iterator<Item = (&'a String, &'a toml::Value)>,
) -> Vec<(&'a String, &'a toml::Value)> {
    let (mut first, rest): (Vec<_>, Vec<_>) = entries.partition(|(key, _)| key.as_str() == "*");
    first.extend(rest);
    first
}

/// Compile `[permissions]` TOML into ordered engine rules, in the order of
/// [`ordered_permissions`]: tool-level string entries (`edit = "ask"` →
/// `edit:*`) before per-tool pattern tables (`[permissions.bash] "git
/// push*" = "ask"` → `bash:git push*`), so specific patterns override
/// tool-level decisions under last-match-wins.
fn compile_permissions(map: &toml::Table) -> Result<Vec<haarness_core::PermissionRule>> {
    use haarness_core::{PermissionDecision, PermissionRule};
    fn decision(value: &str) -> Result<PermissionDecision> {
        // In any letter case, as in haarness.json.
        match value.to_ascii_lowercase().as_str() {
            "allow" => Ok(PermissionDecision::Allow),
            "ask" => Ok(PermissionDecision::Ask),
            "deny" => Ok(PermissionDecision::Deny),
            _ => anyhow::bail!("permission decision must be allow|ask|deny, got {value}"),
        }
    }
    let mut rules = Vec::new();
    for (tool, value) in ordered_permissions(map) {
        match value {
            toml::Value::String(text) => {
                let pattern = if tool == "*" {
                    "*".to_owned()
                } else {
                    format!("{tool}:*")
                };
                rules.push(PermissionRule {
                    pattern,
                    decision: decision(text)?,
                });
            }
            toml::Value::Table(patterns) => {
                for (pattern, entry) in catch_all_first(patterns.iter()) {
                    let text = entry.as_str().ok_or_else(|| {
                        anyhow::anyhow!("[permissions.{tool}] entries must be strings")
                    })?;
                    rules.push(PermissionRule {
                        pattern: format!("{tool}:{pattern}"),
                        decision: decision(text)?,
                    });
                }
            }
            _ => {}
        }
    }
    Ok(rules)
}

fn runtime_config(
    config: &FileConfig,
    json_rules: Vec<haarness_core::PermissionRule>,
    persisted_rules: Vec<haarness_core::PermissionRule>,
    auto_approve: bool,
) -> Result<haarness_core::RuntimeConfig> {
    let mut base_rules = Vec::new();
    if let Some(permissions) = &config.permissions {
        base_rules.extend(compile_permissions(permissions)?);
    }
    // JSON/Claude-compat rules follow TOML rules (later files win). Interactive
    // "always for this workspace" approvals are grants: they answer what the
    // rules leave as a question and never reopen a configured deny.
    base_rules.extend(json_rules);
    let defaults = config.defaults.clone().unwrap_or_default();
    let compaction = config.compaction.clone().unwrap_or_default();
    let goal_harness = config
        .experimental
        .as_ref()
        .and_then(|experimental| experimental.goal_harness.as_ref());
    if goal_harness.is_some_and(|goal| goal.token_budget == Some(0)) {
        anyhow::bail!("experimental.goal_harness.token_budget must be greater than zero");
    }
    if goal_harness.is_some_and(|goal| goal.max_turns == Some(0)) {
        anyhow::bail!("experimental.goal_harness.max_turns must be greater than zero");
    }
    if config
        .lazy_tools
        .as_ref()
        .is_some_and(|settings| settings.min_saved_tokens == 0)
    {
        anyhow::bail!("lazy_tools.min_saved_tokens must be greater than zero");
    }
    if !(0.0 < compaction.threshold && compaction.threshold <= 1.0) {
        anyhow::bail!("compaction.threshold must be greater than 0 and at most 1");
    }
    if compaction.tail_turns == 0 {
        anyhow::bail!("compaction.tail_turns must be greater than zero");
    }
    if compaction.preserve_recent_tokens == 0 {
        anyhow::bail!("compaction.preserve_recent_tokens must be greater than zero");
    }
    Ok(haarness_core::RuntimeConfig {
        execution: {
            let settings: haarness_core::ExecutionSettings =
                serde_json::from_value(serde_json::to_value(&config.execution)?)?;
            settings.validate()?;
            settings
        },
        read_roots: Vec::new(),
        base_rules,
        // Set by the composition root, which knows the layers.
        global_rules: Vec::new(),
        granted_rules: persisted_rules,
        default_agent: defaults.agent,
        default_provider: defaults.provider,
        default_model: defaults.model,
        small_model: defaults.small_model,
        default_reasoning_effort: defaults.reasoning_effort,
        default_ultracode: defaults.ultracode.unwrap_or(false),
        output_style: None,
        prompts: haarness_core::Prompts::default(),
        max_rounds: config.tools.clone().unwrap_or_default().max_rounds,
        tool_availability: config
            .tool_availability
            .iter()
            .map(|(name, enabled)| (name.clone(), *enabled))
            .collect(),
        lazy_tools: config.lazy_tools.as_ref().map_or_else(
            haarness_core::LazyToolSettings::default,
            |settings| haarness_core::LazyToolSettings {
                mode: settings.mode,
                min_saved_tokens: settings.min_saved_tokens,
                pin: settings.pin.clone(),
            },
        ),
        goal_token_budget: goal_harness.and_then(|goal| goal.token_budget),
        goal_max_turns: goal_harness.and_then(|goal| goal.max_turns),
        compaction: haarness_core::CompactionSettings {
            enabled: compaction.enabled,
            threshold: compaction.threshold,
            reserve_output: compaction.reserve_output,
            tail_turns: compaction.tail_turns,
            preserve_recent_tokens: compaction.preserve_recent_tokens,
        },
        auto_approve,
        commands: Vec::new(),
        custom_agents: Vec::new(),
        disabled_agents: Vec::new(),
        auto_review: haarness_core::AutoReviewSettings::default(),
        approval_mode: defaults.approval_mode.unwrap_or_default(),
    })
}

/// What `plugin marketplace update` did to one marketplace, in short lines.
fn marketplace_refresh_lines(refresh: &plugins::MarketplaceRefresh) -> Vec<String> {
    let name = &refresh.name;
    let short = |commit: &Option<String>| {
        commit
            .as_deref()
            .map(|commit| commit.chars().take(12).collect::<String>())
            .unwrap_or_default()
    };
    let mut lines = vec![match refresh.status {
        "unchanged" => format!("{name} is up to date (commit {}).", short(&refresh.commit)),
        "updated" => format!("{name} updated to commit {}.", short(&refresh.commit)),
        "folder" => format!("{name} is a folder on this computer, which Haarness reads as it is."),
        _ => format!(
            "Could not update {name}: {}",
            refresh.error.as_deref().unwrap_or("unknown error")
        ),
    }];
    if !refresh.plugins.is_empty() {
        lines.push(format!(
            "  Updated plugins: {}. A running Haarness server will reload them when active work is idle.",
            refresh.plugins.join(", ")
        ));
    } else if refresh.status == "updated"
        && refresh.held.is_empty()
        && refresh.failed.is_empty()
        && refresh.removed.is_empty()
    {
        lines.push("  No installed plugin changed.".into());
    }
    for plugin in &refresh.unlisted {
        lines.push(format!(
            "  {name} no longer lists {plugin}; it stays installed as it is."
        ));
    }
    for held in &refresh.held {
        lines.push(if held.reason == "has local edits" {
            format!("  {} has local edits, so it was not updated.", held.plugin)
        } else {
            format!(
                "  {} was not updated: it {}. `haarness plugin update {}` installs it.",
                held.plugin, held.reason, held.plugin
            )
        });
    }
    for plugin in &refresh.removed {
        lines.push(format!(
            "  {plugin} was removed meanwhile, so it was left alone."
        ));
    }
    for failure in &refresh.failed {
        let error = failure.error.trim_end();
        let stop = if error.ends_with(['.', '!', '?']) {
            ""
        } else {
            "."
        };
        lines.push(format!(
            "  Could not update {}: {error}{stop} `haarness plugin update {}` tries again.",
            failure.plugin, failure.plugin
        ));
    }
    lines
}

fn plugin_command(
    paths: &Paths,
    workspace: &Path,
    project_config: bool,
    command: &PluginCommand,
) -> Result<()> {
    match command {
        PluginCommand::Marketplace {
            source,
            compatibility_source,
            off,
        } => {
            match (source.as_str(), compatibility_source.as_deref()) {
                ("update", name) => {
                    let refreshed = match name {
                        Some(name) => vec![plugins::marketplace_update(&paths.data, name)?],
                        None => plugins::marketplace_update_all(&paths.data, false),
                    };
                    if refreshed.is_empty() {
                        println!(
                            "No marketplaces registered (haarness plugin marketplace <source>)."
                        );
                    }
                    let mut failed = false;
                    for refresh in &refreshed {
                        for line in marketplace_refresh_lines(refresh) {
                            println!("{line}");
                        }
                        failed |= refresh.error.is_some() || !refresh.failed.is_empty();
                    }
                    if failed {
                        anyhow::bail!("Some marketplaces or plugins were not updated");
                    }
                    return Ok(());
                }
                ("auto-update", Some(name)) => {
                    plugins::marketplace_auto_update(&paths.data, name, !off)?;
                    if *off {
                        println!(
                            "{name} stays as it is until you run `haarness plugin marketplace update {name}`."
                        );
                    } else {
                        println!(
                            "{name} now follows its repository: Haarness fetches new commits in the background."
                        );
                    }
                    return Ok(());
                }
                ("auto-update", None) => {
                    anyhow::bail!("plugin marketplace auto-update requires a marketplace name")
                }
                _ if *off => {
                    anyhow::bail!("--off goes with `plugin marketplace auto-update <name>`")
                }
                _ => {}
            }
            let source = match (source.as_str(), compatibility_source.as_deref()) {
                ("add", Some(source)) => source,
                ("add", None) => anyhow::bail!("plugin marketplace add requires a source"),
                (_, None) => source,
                (_, Some(_)) => anyhow::bail!(
                    "use 'plugin marketplace <source>' or 'plugin marketplace add <source>'"
                ),
            };
            let added = plugins::marketplace_add(&paths.data, source)?;
            let name = &added.name;
            println!(
                "Marketplace '{name}' registered. Install with: haarness plugin install <plugin>@{name}"
            );
            // It took the place of a clone of the same name: what its
            // installed plugins did, under the line above.
            if let Some(refresh) = &added.refresh {
                for line in marketplace_refresh_lines(refresh).into_iter().skip(1) {
                    println!("{line}");
                }
            }
            if plugins::marketplace_sources(&paths.data)
                .get(name)
                .is_some_and(|source| source.auto_update)
            {
                println!(
                    "It updates automatically; `haarness plugin marketplace auto-update {name} --off` stops that."
                );
            }
            if added
                .refresh
                .as_ref()
                .is_some_and(|refresh| !refresh.failed.is_empty())
            {
                anyhow::bail!("Some plugins were not updated");
            }
        }
        PluginCommand::Install { spec } => {
            let plugin = plugins::install(&paths.data, spec)?;
            println!(
                "Installed {spec} → {} (enabled). A running Haarness server will reload it when active work is idle.",
                plugin.path.display()
            );
        }
        PluginCommand::Update { name } => {
            let plugin = plugins::update(&paths.data, name)?;
            println!(
                "Updated {name} → {}. A running Haarness server will reload it when active work is idle.",
                plugin.path.display()
            );
        }
        PluginCommand::List => {
            let marketplaces = plugins::marketplace_catalog(&paths.data);
            let marketplaces = marketplaces.as_array().cloned().unwrap_or_default();
            if marketplaces.is_empty() {
                println!("No marketplaces registered (haarness plugin marketplace <source>).");
            } else {
                println!("Marketplaces:");
                for marketplace in marketplaces {
                    println!(
                        "  {}  {}{}",
                        marketplace["name"].as_str().unwrap_or_default(),
                        marketplace["source"]
                            .as_str()
                            .or_else(|| marketplace["path"].as_str())
                            .unwrap_or_default(),
                        if marketplace["autoUpdate"] == true {
                            "  (updates automatically)"
                        } else {
                            ""
                        }
                    );
                }
            }
            let installed =
                plugins::plugin_infos(&paths.data, paths.config_dir(), workspace, project_config);
            if installed.is_empty() {
                println!("No plugins installed.");
            } else {
                println!("Plugins:");
                let records = plugins::installed(&paths.data);
                for plugin in installed {
                    let held = records
                        .get(&plugin.name)
                        .filter(|record| {
                            plugin.source == "haarness"
                                && record.path.to_string_lossy() == plugin.path
                        })
                        .and_then(|record| record.held.as_deref())
                        .map(|reason| format!("  (update waits: {reason})"))
                        .unwrap_or_default();
                    println!(
                        "  {}  {}  {}  {}{held}",
                        if plugin.enabled { "●" } else { "○" },
                        plugin.name,
                        plugin.source,
                        plugin.description
                    );
                }
            }
            let declared =
                config_specs::declarations(paths.config_dir(), workspace, project_config);
            let pending = config_specs::pending_plugins(&paths.data, &declared.plugins);
            if !pending.is_empty() {
                println!("Declared in configuration but not installed:");
                for plugin in pending {
                    println!(
                        "  ○  {}  ({})  run: haarness plugin install {}",
                        plugin.spec,
                        plugin.file.display(),
                        plugin.spec
                    );
                }
            }
        }
        PluginCommand::Enable { name } => {
            plugins::set_any_enabled(&paths.data, paths.config_dir(), workspace, name, true)?;
            println!(
                "Enabled {name}. A running Haarness server will reload it when active work is idle."
            );
        }
        PluginCommand::Disable { name } => {
            plugins::set_any_enabled(&paths.data, paths.config_dir(), workspace, name, false)?;
            println!("Disabled {name}.");
        }
        PluginCommand::Remove { name } => {
            plugins::remove_any(&paths.data, paths.config_dir(), workspace, name)?;
            println!("Removed {name}.");
        }
    }
    Ok(())
}

/// Where [`init_logging`] streams log lines besides the log file.
#[derive(Clone, Copy, PartialEq, Eq)]
enum StderrLogs {
    Off,
    /// Written as they come, in order with the command's own output.
    InPlace,
    /// A server's: through [`logs::StderrQueue`], so a reader that stops
    /// reading never holds a request.
    Queued,
}

/// Keeps asynchronous file logs alive and flushes an optional OTLP provider.
struct TelemetryGuard {
    _file_writer: Option<tracing_appender::non_blocking::WorkerGuard>,
    _stderr_queue: Option<logs::StderrQueueGuard>,
    tracer_provider: Option<SdkTracerProvider>,
    /// Telemetry problems are also printed on stderr (a CLI command on a terminal).
    interactive: bool,
}

impl Drop for TelemetryGuard {
    fn drop(&mut self) {
        let Some(provider) = &self.tracer_provider else {
            return;
        };
        let shutdown = otel::shutdown(provider);
        // An export the SDK already gave up on explains missing spans better
        // than the shutdown result, which only covers the final flush.
        for notice in otel::take_export_failure()
            .map(|failure| format!("traces could not be exported: {failure}"))
            .into_iter()
            .chain(shutdown)
        {
            tracing::warn!("{notice}");
            if self.interactive {
                eprintln!("haarness: {notice}");
            }
        }
    }
}

/// The `--log-level` this process was given, passed on to the workspace
/// server it starts.
static REQUESTED_LOG_LEVEL: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// `serve --start-log`: where a detached server writes why it could not start.
static START_LOG: std::sync::OnceLock<StartLog> = std::sync::OnceLock::new();

/// The file a detached server's launcher reads when the server exits during
/// startup, in the logs folder. A server writes there only until it listens,
/// one line per failure marked with its launch's id; past 64 KiB a launcher
/// moves the file to `server-start.log.old`, which launchers read too.
const SERVER_START_LOG: &str = "server-start.log";
const SERVER_START_LOG_LIMIT: u64 = 64 * 1024;

fn prepare_start_log(data: &Path) -> Option<PathBuf> {
    let logs = data.join("logs");
    fs::create_dir_all(&logs).ok()?;
    let path = logs.join(SERVER_START_LOG);
    if fs::metadata(&path).is_ok_and(|metadata| metadata.len() > SERVER_START_LOG_LIMIT) {
        let _ = fs::rename(&path, path.with_extension("log.old"));
    }
    Some(path)
}

/// One launch's lines in the start log.
struct StartLog {
    path: PathBuf,
    id: String,
    /// Until the server listens: a later failure is no failure to start.
    open: std::sync::atomic::AtomicBool,
}

impl StartLog {
    fn new(path: PathBuf, id: String) -> Self {
        Self {
            path,
            id,
            open: std::sync::atomic::AtomicBool::new(true),
        }
    }

    /// One line, `<id>: <text>`, redacted, appended in a single write so
    /// concurrent servers' lines do not interleave.
    fn record(&self, text: &str) {
        if !self.open.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        if let Ok(mut file) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            let line = haarness_core::redact::log_text(text, 2_000);
            let _ = file.write_all(format!("{}: {line}\n", self.id).as_bytes());
        }
    }

    fn close(&self) {
        self.open.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Record this server's failures, and its panics (which print only to the
/// stderr it does not have), in its launcher's start log until it listens.
fn watch_start_failures(log: StartLog) {
    if START_LOG.set(log).is_err() {
        return;
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        record_start_failure(&format!("panicked: {info}"));
        previous(info);
    }));
}

fn record_start_failure(text: &str) {
    if let Some(log) = START_LOG.get() {
        log.record(text);
    }
}

/// What the launch `id` wrote to the start log: its last lines, joined. Read
/// from the end of the file and of the one it was moved to.
fn start_failure(path: &Path, id: &str) -> Option<String> {
    fn tail(path: &Path) -> String {
        use std::io::Seek as _;
        let Ok(mut file) = fs::File::open(path) else {
            return String::new();
        };
        let length = file.metadata().map_or(0, |metadata| metadata.len());
        let start = length.saturating_sub(SERVER_START_LOG_LIMIT);
        let mut bytes = Vec::new();
        if file.seek(io::SeekFrom::Start(start)).is_err() || file.read_to_end(&mut bytes).is_err() {
            return String::new();
        }
        let text = String::from_utf8_lossy(&bytes).into_owned();
        // A read that starts mid-line drops that partial line.
        match text.split_once('\n') {
            Some((_, rest)) if start > 0 => rest.to_owned(),
            _ => text,
        }
    }
    let text = tail(&path.with_extension("log.old")) + &tail(path);
    let prefix = format!("{id}: ");
    let lines: Vec<&str> = text
        .lines()
        .filter_map(|line| line.strip_prefix(&prefix))
        .collect();
    let reason = lines[lines.len().saturating_sub(3)..].join(" ");
    (!reason.is_empty()).then_some(reason)
}

/// Each log line's time, then the process that wrote it: every process
/// (the TUI, each workspace server, one-shot commands) writes the same daily
/// file.
struct ProcessStamp {
    pid: u32,
    role: &'static str,
}

impl tracing_subscriber::fmt::time::FormatTime for ProcessStamp {
    fn format_time(
        &self,
        writer: &mut tracing_subscriber::fmt::format::Writer<'_>,
    ) -> std::fmt::Result {
        tracing_subscriber::fmt::time::SystemTime.format_time(writer)?;
        write!(writer, " {} {}", self.pid, self.role)
    }
}

/// A log writer that shows every URL in a line the way
/// `haarness_core::redact::url` does. Haarness's own lines already hide
/// credentials; this catches libraries (rmcp, reqwest) that log the address
/// they could not reach with its query, which can hold an API key.
struct RedactUrls<M>(M);

impl<'a, M: tracing_subscriber::fmt::MakeWriter<'a>> tracing_subscriber::fmt::MakeWriter<'a>
    for RedactUrls<M>
{
    type Writer = RedactedUrls<M::Writer>;
    fn make_writer(&'a self) -> Self::Writer {
        RedactedUrls(self.0.make_writer())
    }
}

/// One event's writer for [`RedactUrls`]. The formatter writes a whole line
/// at once, so a URL is never split across two writes.
struct RedactedUrls<W>(W);

impl<W: Write> Write for RedactedUrls<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match std::str::from_utf8(buf) {
            // `Url {` is a URL as `{:?}` writes it (rmcp logs its discovery
            // addresses that way), with the user name and password as fields.
            Ok(text) if text.contains("://") || text.contains("Url {") => {
                self.0.write_all(urls_between_escapes(text).as_bytes())?;
            }
            _ => self.0.write_all(buf)?,
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

/// `text` with its URLs shown as `haarness_core::redact::urls_in` shows them,
/// looked for between terminal colour sequences: on a coloured terminal a URL
/// right after `ESC[0m` would otherwise read as `0mhttps://…`, which is not a
/// URL, and pass unredacted. The sequences are kept as they are.
fn urls_between_escapes(text: &str) -> String {
    if !text.contains('\u{1b}') {
        return haarness_core::redact::urls_in(text).into_owned();
    }
    let mut shown = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('\u{1b}') {
        shown.push_str(&haarness_core::redact::urls_in(&rest[..start]));
        let sequence = &rest[start..];
        // CSI: ESC [ parameters, then one final byte in @..~.
        let end = if sequence.as_bytes().get(1) == Some(&b'[') {
            sequence[2..]
                .find(|character: char| ('@'..='~').contains(&character))
                .map_or(sequence.len(), |index| index + 3)
        } else {
            sequence
                .chars()
                .nth(1)
                .map_or(1, |next| 1 + next.len_utf8())
        };
        shown.push_str(&sequence[..end]);
        rest = &sequence[end..];
    }
    shown.push_str(&haarness_core::redact::urls_in(rest));
    shown
}

/// Rotating file logging (daily, under `<data>/logs/`), optional stderr
/// streaming, and opt-in OTLP/HTTP trace export. The returned guard must live
/// for the whole process so both asynchronous pipelines flush on shutdown.
/// The log filters follow `haarness logs level` (see [`logs::watch`]).
fn init_logging(
    paths: &Paths,
    level: Option<&str>,
    stderr_logs: StderrLogs,
    file_logs: bool,
    role: otel::ProcessRole,
    command: &'static str,
    interactive: bool,
) -> Result<TelemetryGuard> {
    use tracing_subscriber::Layer as _;
    use tracing_subscriber::filter::FilterExt as _;
    use tracing_subscriber::layer::SubscriberExt as _;
    use tracing_subscriber::util::SubscriberInitExt as _;
    // Kept as text too: a raised level (`haarness logs level`) is laid over
    // these directives.
    let directives = level.map(haarness_filter).unwrap_or_else(|| {
        ["HAARNESS_LOG", "RUST_LOG"]
            .into_iter()
            .find_map(|key| {
                std::env::var(key)
                    .ok()
                    .filter(|value| EnvFilter::try_new(value).is_ok())
            })
            .unwrap_or_else(|| haarness_filter("info"))
    });
    let log_filter = EnvFilter::new(&directives);
    let stamp = || ProcessStamp {
        pid: std::process::id(),
        role: command,
    };
    let mut reloads = Vec::new();
    let mut layers: Vec<
        Box<dyn tracing_subscriber::Layer<tracing_subscriber::Registry> + Send + Sync>,
    > = Vec::new();
    let file_writer_guard = if file_logs {
        let logs = paths.data.join("logs");
        fs::create_dir_all(&logs)?;
        let (file_writer, guard) =
            tracing_appender::non_blocking(tracing_appender::rolling::daily(&logs, "haarness.log"));
        let (filter, reload) = tracing_subscriber::reload::Layer::new(log_filter.clone());
        reloads.push(reload);
        layers.push(Box::new(
            tracing_subscriber::fmt::layer()
                .with_writer(RedactUrls(file_writer))
                .with_ansi(false)
                .with_timer(stamp())
                .with_filter(filter),
        ));
        Some(guard)
    } else {
        None
    };
    let mut stderr_queue_guard = None;
    if stderr_logs != StderrLogs::Off {
        let (filter, reload) = tracing_subscriber::reload::Layer::new(log_filter.clone());
        reloads.push(reload);
        // Colour only for a terminal: not in files, pipes or journald.
        let ansi = io::stderr().is_terminal();
        let queue = (stderr_logs == StderrLogs::Queued)
            .then(|| {
                logs::stderr_queue(
                    io::stderr(),
                    logs::STDERR_QUEUE_LIMIT,
                    &paths.data.join("logs"),
                )
            })
            .flatten();
        if let Some((queue, guard)) = queue {
            stderr_queue_guard = Some(guard);
            logs::STDERR_QUEUED.store(true, std::sync::atomic::Ordering::Relaxed);
            layers.push(Box::new(
                tracing_subscriber::fmt::layer()
                    .with_writer(RedactUrls(queue))
                    .with_ansi(ansi)
                    .with_timer(stamp())
                    .with_filter(filter),
            ));
        } else {
            layers.push(Box::new(
                tracing_subscriber::fmt::layer()
                    .with_writer(RedactUrls(io::stderr))
                    .with_ansi(ansi)
                    .with_timer(stamp())
                    .with_filter(filter),
            ));
        }
    }
    let otel::Tracing {
        provider: tracer_provider,
        notices,
    } = otel::tracer_provider(role);
    if let Some(provider) = &tracer_provider {
        let telemetry_filter = EnvFilter::try_from_env("HAARNESS_OTEL_FILTER")
            .unwrap_or_else(|_| EnvFilter::new(haarness_filter("info")));
        // Spans follow the filter; only events written for traces become span
        // events (see `haarness_core::TRACE_EVENT_TARGET`).
        let exported = tracing_subscriber::filter::filter_fn(|metadata| {
            !metadata.is_event() || metadata.target() == otel::TRACE_EVENT_TARGET
        });
        let tracer = provider.tracer("haarness");
        layers.push(Box::new(
            tracing_opentelemetry::layer()
                .with_tracer(tracer)
                .with_location(true)
                // OS thread ids mean nothing for async work and read like a chat id.
                .with_threads(false)
                .with_filter(telemetry_filter.and(exported)),
        ));
        layers.push(Box::new(otel::ExportFailureWatch));
    }
    tracing_subscriber::registry()
        .with(layers)
        .try_init()
        .context("initialize tracing subscriber")?;
    logs::watch(
        paths.data.clone(),
        log_filter,
        directives,
        reloads,
        HAARNESS_TARGETS,
    );
    for notice in &notices {
        tracing::warn!("{notice}");
        if interactive {
            eprintln!("haarness: {notice}");
        }
    }
    Ok(TelemetryGuard {
        _file_writer: file_writer_guard,
        _stderr_queue: stderr_queue_guard,
        tracer_provider,
        interactive,
    })
}

/// `warn` globally, the chosen level for every haarness crate.
fn haarness_filter(level: &str) -> String {
    use std::fmt::Write as _;
    let mut filter = String::from("warn");
    for name in HAARNESS_TARGETS {
        let _ = write!(filter, ",{name}={level}");
    }
    filter
}

/// The log targets of the Haarness crates.
const HAARNESS_TARGETS: &[&str] = &[
    "haarness",
    "haarness_cli",
    "haarness_core",
    "haarness_language",
    "haarness_server",
    "haarness_providers",
    "haarness_store",
    "haarness_tui",
    "haarness_mcp",
    "haarness_opentui",
    "haarness_pty",
    "haarness_scheduler",
    "haarness_workflow_catalog",
    "haarness_workflows",
    "haarness_workspaces",
];

/// A count and its noun: `1 model`, `3 models`.
fn plural(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// `haarness logs`: show the log directory and files, or tail the newest.
fn logs_command(paths: &Paths, tail: Option<usize>) -> Result<()> {
    let logs = paths.data.join("logs");
    let mut files: Vec<_> = fs::read_dir(&logs)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().is_file())
        .collect();
    files.sort_by_key(std::fs::DirEntry::file_name);
    if let Some(count) = tail {
        let Some(latest) = files.last() else {
            println!("No log files in {}", logs.display());
            return Ok(());
        };
        let content = fs::read_to_string(latest.path())?;
        let lines: Vec<&str> = content.lines().collect();
        let start = lines.len().saturating_sub(count);
        for line in &lines[start..] {
            println!("{line}");
        }
        return Ok(());
    }
    println!("{}", logs.display());
    if files.is_empty() {
        println!("  (no log files yet)");
    }
    for entry in &files {
        let size = entry.metadata().map_or(0, |meta| meta.len());
        println!(
            "  {}  {} KiB",
            entry.file_name().to_string_lossy(),
            size / 1024
        );
    }
    Ok(())
}

/// This process's computer use service: one helper and one screen per
/// process, whatever number of projects it serves. `HAARNESS_MAC_HELPER`
/// (an absolute path) runs another helper, such as a development build.
fn computer_use(paths: &Paths) -> Arc<haarness_computer::Computer> {
    haarness_computer::Computer::shared(haarness_computer::Config {
        config_dir: paths.config_dir().to_path_buf(),
        data_dir: paths.data.clone(),
        cache_dir: paths.cache.clone(),
        helper: std::env::var_os("HAARNESS_MAC_HELPER")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute()),
        console: None,
    })
}

#[derive(Clone)]
struct Paths {
    root: Option<PathBuf>,
    data: PathBuf,
    cache: PathBuf,
    database: PathBuf,
    auth: PathBuf,
    runtime: PathBuf,
    server_lock: PathBuf,
    skills: PathBuf,
    config: PathBuf,
    workspace_id: Option<String>,
}
impl Paths {
    fn new(root: Option<&Path>) -> Result<Self> {
        if let Some(root) = root {
            let data = root.join("data");
            let config = root.join("config");
            let cache = root.join("cache");
            haarness_server::private_data_folder(&data)?;
            fs::create_dir_all(&config)?;
            fs::create_dir_all(&cache)?;
            if !data.join(".layout-v1").exists() {
                layout::copy_missing(&config.join("auth.json"), &data.join("auth.json"))?;
                layout::copy_missing(&data.join("skills"), &config.join("skills"))?;
                layout::copy_missing(&data.join("plugins/local"), &config.join("plugins/local"))?;
                fs::write(
                    data.join(".layout-v1"),
                    "Migrated resource and credential locations.\n",
                )?;
            }
            return Ok(Self {
                root: Some(root.to_path_buf()),
                cache: cache.clone(),
                database: data.join("haarness.db"),
                auth: data.join("auth.json"),
                runtime: cache.join("runtime.json"),
                server_lock: cache.join("server.lock"),
                skills: config.join("skills"),
                config: config.join("config.toml"),
                workspace_id: None,
                data,
            });
        }
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .or_else(|| directories::BaseDirs::new().map(|dirs| dirs.home_dir().to_path_buf()))
            .context("home directory unavailable")?;
        let root = std::env::var_os("HAARNESS_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        let layout = layout::Layout::resolve(&home, root.as_deref(), |key| {
            std::env::var_os(key).map(PathBuf::from)
        })?;
        let legacy = root
            .is_none()
            .then(|| directories::ProjectDirs::from("dev", "haarness", "haarness"))
            .flatten();
        layout.initialize(legacy.as_ref())?;
        Ok(Self {
            root: None,
            cache: layout.cache.clone(),
            database: layout.data.join("haarness.db"),
            auth: layout.data.join("auth.json"),
            runtime: layout.cache.join("runtime.json"),
            server_lock: layout.cache.join("server.lock"),
            skills: layout.config.join("skills"),
            config: layout.config.join("config.toml"),
            workspace_id: None,
            data: layout.data,
        })
    }

    fn config_dir(&self) -> &Path {
        self.config.parent().expect("config file has parent")
    }

    /// Where this process keeps sign-ins and tokens, each with whether it is
    /// a folder of them: provider keys (`auth.json`, and the copy an older
    /// layout left in the configuration folder), MCP sign-in tokens, the
    /// Cloud sign-in, and the servers the terminal UI saved with their
    /// tokens or passwords (`tui-servers.json`). Each project's server
    /// address and token (`runtime.json`) are recorded by
    /// [`Self::record_credential_stores`]. Computer use's settings
    /// (`computer-use.json`) are guarded the same way: they say what agents
    /// may do on this Mac, so an agent writing them would grant itself reach.
    fn credential_stores(&self) -> Vec<(PathBuf, bool)> {
        let mut stores = vec![
            (self.auth.clone(), false),
            (self.config_dir().join("auth.json"), false),
            (self.data.join("mcp-oauth"), true),
            (self.config_dir().join("tui-servers.json"), false),
            (self.config_dir().join("computer-use.json"), false),
        ];
        if self.root.is_none()
            && let Some(legacy) = directories::ProjectDirs::from("dev", "haarness", "haarness")
        {
            stores.push((legacy.config_dir().join("auth.json"), false));
            stores.push((legacy.config_dir().join("tui-servers.json"), false));
        }
        if let Ok(cloud) = haarness_account::Config::from_env() {
            stores.push((cloud.path(), false));
        }
        stores
    }

    /// Tell the permission engine where this process keeps sign-ins and
    /// tokens: a model-run read of one asks a person every time.
    fn record_credential_stores(&self) {
        for (store, folder) in self.credential_stores() {
            haarness_core::record_credential_store(store, folder);
        }
        // The server's address and bearer token, which answer its approvals:
        // the cache folder's and each project's below it.
        haarness_core::record_credential_files_below(&self.cache, "runtime.json");
    }

    /// The file that lists the registered workspaces.
    fn workspace_registry(&self) -> PathBuf {
        self.data.join("workspaces.json")
    }

    fn workspace_manager(&self) -> Result<WorkspaceManager> {
        WorkspaceManager::new(
            self.workspace_registry(),
            self.data.join("worktrees"),
            self.cache.join("workspaces"),
        )
        .map_err(anyhow::Error::new)
    }

    fn scoped(&self, workspace_id: &str, migrate_legacy: bool) -> Result<Self> {
        let data = self.data.join("workspaces").join(workspace_id);
        let cache = self.cache.join("workspaces").join(workspace_id);
        fs::create_dir_all(&data)?;
        fs::create_dir_all(&cache)?;
        let database = data.join("haarness.db");
        if migrate_legacy && !database.exists() && self.data.join("haarness.db").exists() {
            migrate_legacy_workspace_database(self, &database)?;
        }
        Ok(Self {
            database,
            runtime: cache.join("runtime.json"),
            server_lock: cache.join("server.lock"),
            workspace_id: Some(workspace_id.to_owned()),
            ..self.clone()
        })
    }
}

/// Copy the pre-workspace database into the first registered workspace. The
/// old global server lease must be available, preventing a live legacy daemon
/// from racing the migration. `VACUUM INTO` folds any WAL contents into a
/// self-contained destination before the legacy files are removed, so a
/// failed copy leaves the source authoritative and retryable.
fn migrate_legacy_workspace_database(paths: &Paths, destination: &Path) -> Result<()> {
    if destination.exists() {
        anyhow::bail!(
            "refusing to overwrite existing workspace database {}",
            destination.display()
        );
    }
    let legacy_lock_path = paths.cache.join("server.lock");
    let legacy_lock = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&legacy_lock_path)?;
    legacy_lock.try_lock_exclusive().with_context(|| {
        format!(
            "cannot migrate the legacy session database while its server is active ({})",
            legacy_lock_path.display()
        )
    })?;
    let legacy = paths.data.join("haarness.db");
    let migration = (|| -> Result<()> {
        let connection = rusqlite::Connection::open(&legacy)
            .with_context(|| format!("open legacy database {}", legacy.display()))?;
        connection.busy_timeout(Duration::from_secs(5))?;
        // A stopped WAL database can still contain committed pages. Checkpoint
        // first, then VACUUM INTO a new ordinary database rather than moving
        // the main file ahead of its sidecars.
        connection.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        connection.execute("VACUUM INTO ?1", [destination.display().to_string()])?;
        drop(connection);
        let check = rusqlite::Connection::open(destination)?.query_row(
            "PRAGMA integrity_check",
            [],
            |row| row.get::<_, String>(0),
        )?;
        if check != "ok" {
            anyhow::bail!("migrated session database failed integrity_check: {check}");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(destination, fs::Permissions::from_mode(0o600))?;
        }
        Ok(())
    })();
    if let Err(error) = migration {
        let _ = fs::remove_file(destination);
        return Err(error).with_context(|| {
            format!(
                "migrate legacy session database {} to {}",
                legacy.display(),
                destination.display()
            )
        });
    }
    fs::remove_file(&legacy)?;
    for suffix in ["-wal", "-shm"] {
        let sidecar = PathBuf::from(format!("{}{suffix}", legacy.display()));
        if let Err(error) = fs::remove_file(&sidecar)
            && error.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(path = %sidecar.display(), %error, "could not remove migrated SQLite sidecar");
        }
    }
    Ok(())
}
#[derive(Clone, Debug)]
struct LiveWorkspaceServer {
    discovery: RuntimeDiscovery,
    info: ServerInfo,
}
fn write_runtime(paths: &Paths, value: &RuntimeDiscovery) -> Result<()> {
    write_private_json(&paths.runtime, value)
}
fn read_runtime(paths: &Paths) -> Result<RuntimeDiscovery> {
    rendezvous::read_runtime_file(&paths.runtime)
}

fn same_server(left: &str, right: &str) -> bool {
    left.trim_end_matches('/') == right.trim_end_matches('/')
}

/// The token a private local discovery record keeps for the server at
/// `server`: the record of `paths`, or the record of any project's server
/// under the same cache. An attach registers no project (`--workspace` may
/// be any folder), so the address alone says whose server it is, and only a
/// loopback one does: a request to any other, `0.0.0.0` included, can leave
/// this computer (through a proxy, or to another machine that has the address
/// by now), so the person gives the token or password for it.
fn recorded_server_token(paths: &Paths, server: &str) -> Option<String> {
    recorded_server_token_with(paths, server, RuntimeDiscovery::standing)
}

/// [`recorded_server_token`], telling how sure it is that a record's server
/// still runs with `standing`. A record whose server has ended is passed over:
/// its token opens nothing, and its port may since belong to another program.
/// Several may still name the address where that cannot be told (each `serve`
/// takes port 4096 when it is free): the surest one is taken, then the newest.
fn recorded_server_token_with(
    paths: &Paths,
    server: &str,
    standing: impl Fn(&RuntimeDiscovery, Option<std::time::SystemTime>) -> Option<Standing>,
) -> Option<String> {
    if !url::Url::parse(server).is_ok_and(|url| haarness_tui::api::loopback(&url)) {
        return None;
    }
    let projects = fs::read_dir(paths.cache.join("workspaces"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path().join("runtime.json"));
    std::iter::once(paths.runtime.clone())
        .chain(projects)
        .filter_map(|file| {
            let runtime = rendezvous::read_runtime_file(&file).ok()?;
            if !same_server(&runtime.url, server) || runtime.token.trim().is_empty() {
                return None;
            }
            let written = rendezvous::written_at(&file);
            Some((standing(&runtime, written)?, written, runtime.token))
        })
        .max_by_key(|(standing, written, _)| (*standing, *written))
        .map(|(_, _, token)| token)
}

/// Resolve explicit attach credentials without assuming the server workspace
/// exists on this client. A matching private local rendezvous record is only a
/// credential convenience, read when neither a password nor a token is given;
/// authenticated `/v1/info` is authoritative.
async fn attached_endpoint(
    paths: &Paths,
    server: &str,
    token: Option<String>,
    authentication: PasswordArgs,
) -> Result<(String, haarness_tui::api::ServerAuth)> {
    let auth = if let Some(password) = authentication.password.filter(|value| !value.is_empty()) {
        haarness_tui::api::ServerAuth::basic(
            authentication.username.as_deref().unwrap_or("haarness"),
            &password,
        )?
    } else {
        let token = token
            .filter(|token| !token.trim().is_empty())
            .or_else(|| recorded_server_token(paths, server))
            .unwrap_or_default();
        haarness_tui::api::ServerAuth::bearer(&token)
    };
    let client = haarness_tui::api::ApiClient::with_auth(server, auth.clone())?;
    let info = tokio::time::timeout(Duration::from_secs(4), client.info())
        .await
        .with_context(|| format!("timed out connecting to Haarness server {server}"))?
        .with_context(|| format!("cannot attach to Haarness server {server}"))?;
    if let Some(reason) = server_compatibility_error(&info) {
        anyhow::bail!("Haarness server at {server} is incompatible with this client ({reason})");
    }
    Ok((server.trim_end_matches('/').to_owned(), auth))
}

/// Re-read the private local rendezvous file while a TUI is attached. A
/// replacement daemon receives a new ephemeral port and token, so retrying the
/// original URL forever cannot recover. Explicit `--connect` clients never use
/// this resolver and remain pinned to their user-selected endpoint.
fn runtime_endpoint_resolver(
    paths: &Paths,
    workspace: &Path,
) -> haarness_tui::api::EndpointResolver {
    let runtime = paths.runtime.clone();
    let expected_workspace = comparable_workspace(workspace);
    Arc::new(move || {
        let discovery = rendezvous::read_runtime_file(&runtime).ok()?;
        if discovery
            .workspace
            .as_deref()
            .is_some_and(|actual| comparable_workspace(Path::new(actual)) != expected_workspace)
        {
            return None;
        }
        // One that ended is not asked: see `inspect_workspace_server`.
        if discovery.recorded_process(rendezvous::written_at(&runtime)) == RecordedProcess::Other {
            return None;
        }
        Some(haarness_tui::api::EndpointCredentials::new(
            discovery.url,
            discovery.token,
        ))
    })
}

/// Bring the workspace server back for an open TUI after it stopped or
/// crashed, as launching the TUI starts it. Unlike [`ensure_workspace_server`]
/// this leaves a running server alone, even one from another build: another
/// client may have started it, and taking it down would only make that
/// client restart its own in turn.
fn workspace_server_restarter(
    paths: &Paths,
    workspace: &Path,
    trust: bool,
) -> haarness_tui::api::ServerRestarter {
    let paths = paths.clone();
    let workspace = workspace.to_path_buf();
    Arc::new(move || {
        let paths = paths.clone();
        let workspace = workspace.clone();
        Box::pin(async move {
            let discovery = match inspect_workspace_server(&paths, &workspace).await? {
                Some(live) => live.discovery,
                None => ensure_workspace_server(&paths, &workspace, trust).await?,
            };
            Ok(haarness_tui::api::EndpointCredentials::new(
                discovery.url,
                discovery.token,
            ))
        })
    })
}

fn current_executable_fingerprint() -> Result<String> {
    let path = std::env::current_exe().context("cannot locate the Haarness executable")?;
    rendezvous::executable_fingerprint(&path)
}

/// The release build this binary is (`build.rs`), if it was built as one.
fn release_build() -> Option<&'static str> {
    option_env!("HAARNESS_BUILD_ID").filter(|id| !id.is_empty())
}

/// This process's executable file as it was when the process started, so an
/// update that replaces the file under it is noticed.
fn started_from() -> Option<&'static str> {
    static STARTED_FROM: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    STARTED_FROM
        .get_or_init(|| current_executable_fingerprint().ok())
        .as_deref()
}

/// Whether the server `record` describes runs the build this client would
/// start: the executable on disk now, or another copy of the same release
/// build (the CLI and Desktop each install their own). An executable updated
/// in place under this process is a build this process is not, so then only
/// the file counts: a server started from it is the same build, one started
/// before the update is not.
fn same_build(record: &rendezvous::RuntimeDiscovery) -> bool {
    let Ok(current) = current_executable_fingerprint() else {
        return true;
    };
    same_build_as(record, &current, started_from(), release_build())
}

fn same_build_as(
    record: &rendezvous::RuntimeDiscovery,
    current: &str,
    started_from: Option<&str>,
    release: Option<&str>,
) -> bool {
    record.executable_fingerprint.as_deref() == Some(current)
        || (started_from == Some(current)
            && release.is_some_and(|release| record.release_build.as_deref() == Some(release)))
}

/// Whether a server keeps a published chat's requests to that chat
/// (`remote-chat-scope.v1`), which Cloud's requests rely on. Every server of
/// this build does; one of an older build may not.
pub(crate) fn confines_published_chats(info: &ServerInfo) -> bool {
    info.capabilities
        .iter()
        .any(|capability| capability == "remote-chat-scope.v1")
}

/// Inspect the one live server associated with this data directory. Runtime
/// discovery is only a rendezvous hint: health and workspace identity are
/// always verified against the authenticated server before it is reused.
async fn inspect_workspace_server(
    paths: &Paths,
    expected_workspace: &Path,
) -> Result<Option<LiveWorkspaceServer>> {
    let discovery = match read_runtime(paths) {
        Ok(discovery) => discovery,
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|error| error.kind() == io::ErrorKind::NotFound) =>
        {
            return Ok(None);
        }
        Err(error) => {
            tracing::warn!(%error, path = %paths.runtime.display(), "ignoring stale runtime discovery");
            return Ok(None);
        }
    };
    // The port of a server that has ended may be another program's now, which
    // must not be sent the token: one given with `serve --token` stays the
    // same when the server starts again. No server runs, as with no record.
    if discovery.recorded_process(rendezvous::written_at(&paths.runtime)) == RecordedProcess::Other
    {
        tracing::debug!(pid = discovery.pid, "the recorded server has ended");
        return Ok(None);
    }
    inspect_discovered_server(discovery, expected_workspace).await
}

/// [`inspect_workspace_server`] for a record already read, whose server has
/// not ended as far as this system can tell.
async fn inspect_discovered_server(
    discovery: RuntimeDiscovery,
    expected_workspace: &Path,
) -> Result<Option<LiveWorkspaceServer>> {
    let client = match haarness_tui::api::ApiClient::new(&discovery.url, &discovery.token) {
        Ok(client) => client,
        Err(error) => {
            tracing::debug!(%error, "invalid runtime discovery");
            return Ok(None);
        }
    };
    let info = match tokio::time::timeout(Duration::from_millis(750), client.info()).await {
        Ok(Ok(info)) => info,
        Ok(Err(error)) => {
            tracing::debug!(%error, pid = discovery.pid, "runtime discovery is not reachable");
            return Ok(None);
        }
        Err(_) => {
            tracing::debug!(
                pid = discovery.pid,
                "runtime discovery health check timed out"
            );
            return Ok(None);
        }
    };

    if let Some(actual) = info.workspace.as_deref() {
        let actual = comparable_workspace(Path::new(actual));
        let expected = comparable_workspace(expected_workspace);
        if actual != expected {
            anyhow::bail!(
                "Haarness server {} is already running for {}; stop it with `haarness --workspace '{}' serve --stop` before using {} with the same data directory",
                discovery.pid,
                actual.display(),
                actual.display(),
                expected.display(),
            );
        }
    }
    Ok(Some(LiveWorkspaceServer { discovery, info }))
}

fn server_compatibility_error(info: &ServerInfo) -> Option<String> {
    if info.name != "haarness" {
        return Some(format!("unexpected server identity '{}'", info.name));
    }
    if info.schema_version != SCHEMA_VERSION {
        return Some(format!(
            "API schema {} is not supported by this client (expected {SCHEMA_VERSION})",
            info.schema_version
        ));
    }
    if !info
        .capabilities
        .iter()
        .any(|capability| capability == WORKSPACE_HISTORY_CAPABILITY)
    {
        return Some(format!(
            "missing required capability {WORKSPACE_HISTORY_CAPABILITY}"
        ));
    }
    if !info
        .capabilities
        .iter()
        .any(|capability| capability == PTY_CAPABILITY)
    {
        return Some(format!("missing required capability {PTY_CAPABILITY}"));
    }
    None
}

fn local_server_compatibility_error(live: &LiveWorkspaceServer) -> Option<String> {
    server_compatibility_error(&live.info).or_else(|| {
        (!same_build(&live.discovery))
            .then(|| "server executable differs from this client build".to_owned())
    })
}

/// Return only a server compatible with every feature exposed by this client.
/// Explicit `--connect` callers get an actionable error instead of attaching
/// successfully and discovering missing routes one slash command at a time.
async fn discover_workspace_server(
    paths: &Paths,
    expected_workspace: &Path,
) -> Result<Option<RuntimeDiscovery>> {
    let Some(live) = inspect_workspace_server(paths, expected_workspace).await? else {
        return Ok(None);
    };
    if let Some(reason) = local_server_compatibility_error(&live) {
        anyhow::bail!(
            "Haarness server {} is incompatible with this client ({reason}); restart it with `haarness --workspace '{}' serve --stop`",
            live.discovery.pid,
            expected_workspace.display()
        );
    }
    Ok(Some(live.discovery))
}

/// What stopping a project's server would end or leave unanswered: its turns,
/// the terminals open in it, the approvals and questions waiting on someone,
/// and its running or paused workflows. Desktop's worktree reset and removal
/// refuse on the same list.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct ServerActivity {
    turns: usize,
    /// The titles of the terminals still running.
    terminals: Vec<String>,
    approvals: usize,
    questions: usize,
    workflows: usize,
}

impl ServerActivity {
    pub(crate) fn idle(&self) -> bool {
        *self == Self::default()
    }
}

impl std::fmt::Display for ServerActivity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fn count(value: usize, one: &str, many: &str) -> String {
            format!("{value} {}", if value == 1 { one } else { many })
        }
        let mut parts = Vec::new();
        if self.turns > 0 {
            parts.push(count(self.turns, "active turn", "active turns"));
        }
        if !self.terminals.is_empty() {
            // Named, so the person can tell which shell holds the server.
            let shown = self
                .terminals
                .iter()
                .take(3)
                .map(|title| printed_title(title).chars().take(40).collect::<String>())
                .collect::<Vec<_>>()
                .join(", ");
            let more = self.terminals.len().saturating_sub(3);
            parts.push(format!(
                "{} ({shown}{})",
                count(self.terminals.len(), "open terminal", "open terminals"),
                if more > 0 {
                    format!(" and {more} more")
                } else {
                    String::new()
                }
            ));
        }
        if self.approvals > 0 {
            parts.push(count(
                self.approvals,
                "pending approval",
                "pending approvals",
            ));
        }
        if self.questions > 0 {
            parts.push(count(
                self.questions,
                "unanswered question",
                "unanswered questions",
            ));
        }
        if self.workflows > 0 {
            parts.push(count(
                self.workflows,
                "running workflow",
                "running workflows",
            ));
        }
        formatter.write_str(&parts.join(", "))
    }
}

/// Read what a server is doing. A server too old to have one of these lists
/// (it answers 404 or 400) has nothing of that kind; any other failure fails
/// the whole read, so an unknown state is never taken for idle.
pub(crate) async fn server_activity(
    client: &haarness_tui::api::ApiClient,
) -> Result<ServerActivity> {
    fn absent<T>(result: Result<Vec<T>>) -> Result<Vec<T>> {
        match result {
            Err(error)
                if haarness_tui::api::refusal_status(&error).is_some_and(|status| {
                    status == reqwest::StatusCode::NOT_FOUND
                        || status == reqwest::StatusCode::BAD_REQUEST
                }) =>
            {
                Ok(Vec::new())
            }
            other => other,
        }
    }
    let (turns, terminals, approvals, questions, workflows) = tokio::try_join!(
        client.active_turns(),
        async { absent(client.ptys().await) },
        async { absent(client.pending_permissions().await) },
        async { absent(client.pending_questions().await) },
        async { absent(client.workflow_runs(500).await) },
    )?;
    Ok(ServerActivity {
        turns: turns.len(),
        terminals: terminals
            .into_iter()
            .filter(|terminal| terminal.status == haarness_protocol::PtyStatus::Running)
            .map(|terminal| terminal.title)
            .collect(),
        approvals: approvals.len(),
        questions: questions.len(),
        workflows: workflows
            .iter()
            .filter(|run| {
                matches!(
                    run.status,
                    haarness_protocol::WorkflowRunStatus::Running
                        | haarness_protocol::WorkflowRunStatus::Paused
                )
            })
            .count(),
    })
}

async fn replace_incompatible_workspace_server(
    paths: &Paths,
    expected_workspace: &Path,
    live: LiveWorkspaceServer,
    reason: &str,
) -> Result<()> {
    let client = haarness_tui::api::ApiClient::new(&live.discovery.url, &live.discovery.token)?;
    // The person at the computer reads the pid and command; the host gateway
    // finds `ProjectBusy` underneath and answers remote clients in plain words,
    // which name another build only when another build runs the server.
    let busy = if local_server_compatibility_error(&live).is_some() {
        haarness_server::remote::ProjectBusy::OtherBuild
    } else {
        haarness_server::remote::ProjectBusy::OtherSetting
    };
    let activity = match tokio::time::timeout(Duration::from_millis(750), server_activity(&client))
        .await
    {
        Ok(Ok(activity)) => activity,
        Ok(Err(error)) => {
            return Err(error.context(busy).context(format!(
                "cannot safely replace Haarness server {} ({reason}) because its activity endpoint is unavailable; stop it explicitly with `haarness --workspace '{}' serve --stop`",
                live.discovery.pid,
                expected_workspace.display()
            )));
        }
        // A server too busy to answer is no more replaceable than one that
        // says it works.
        Err(elapsed) => {
            return Err(anyhow::Error::new(elapsed).context(busy).context(format!(
                "cannot safely replace Haarness server {} ({reason}) because it did not say in time whether it still works; wait for it or stop it explicitly with `haarness --workspace '{}' serve --stop`",
                live.discovery.pid,
                expected_workspace.display()
            )));
        }
    };
    if !activity.idle() {
        return Err(
            anyhow::Error::new(busy).context(format!(
                "Haarness server {} needs an upgrade ({reason}) but still has {activity}; finish or close them, or stop it explicitly with `haarness --workspace '{}' serve --stop`",
                live.discovery.pid,
                expected_workspace.display()
            )),
        );
    }

    tracing::info!(
        pid = live.discovery.pid,
        %reason,
        "restarting incompatible Haarness workspace server"
    );
    client.shutdown_server().await.with_context(|| {
        format!(
            "could not stop incompatible Haarness server {}",
            live.discovery.pid
        )
    })?;

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let still_recorded =
            read_runtime(paths).is_ok_and(|current| current.pid == live.discovery.pid);
        let still_reachable = tokio::time::timeout(Duration::from_millis(250), client.info())
            .await
            .is_ok_and(|result| result.is_ok());
        if !still_recorded && !still_reachable {
            // The process drops its workspace lease immediately after removing
            // discovery; give that final destructor a short scheduling turn.
            tokio::time::sleep(Duration::from_millis(50)).await;
            return Ok(());
        }
        if Instant::now() >= deadline {
            anyhow::bail!(
                "incompatible Haarness server {} did not stop within 5 seconds",
                live.discovery.pid
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Ensure the default TUI/Desktop execution owner exists independently of
/// this client process. Closing or switching a client therefore only detaches
/// it; the server continues provider, tool, workflow, and child-agent work.
///
/// A client's `--yolo` never reaches this server: it outlives the client and
/// serves every chat in the folder, so it would keep approving for all of
/// them until `serve --stop`. `run`, ACP and the TUI approve their own
/// requests instead; only `haarness serve --yolo` makes a yolo server.
///
/// A server of another Haarness build that is still busy (a turn, an open
/// terminal, a waiting approval) is used as it is, with a notice, when it
/// speaks this build's API and runs with the same project configuration
/// setting; the next client to find it idle replaces it.
async fn ensure_workspace_server(
    paths: &Paths,
    workspace: &Path,
    trust: bool,
) -> Result<RuntimeDiscovery> {
    ensure_workspace_server_at(
        paths,
        workspace,
        trust,
        false,
        Ipv4Addr::LOCALHOST.into(),
        Some(0),
        random_token(),
        None,
        BusyServer::Reuse,
    )
    .await
}

/// [`ensure_workspace_server`] for requests that arrive through Haarness
/// Cloud. A busy server of another build is used as it is, as it is for the
/// person at the computer, when it speaks this build's API and keeps a
/// published chat's requests to that chat; only one that cannot is refused
/// with [`haarness_server::remote::ProjectBusy`].
pub(crate) async fn ensure_workspace_server_for_remote(
    paths: &Paths,
    workspace: &Path,
    trust: bool,
) -> Result<RuntimeDiscovery> {
    ensure_workspace_server_at(
        paths,
        workspace,
        trust,
        false,
        Ipv4Addr::LOCALHOST.into(),
        Some(0),
        random_token(),
        None,
        BusyServer::ReuseForCloud,
    )
    .await
}

/// What a client does with a running server it would replace (another
/// build, or the other project configuration setting) while that server
/// still works or holds something open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BusyServer {
    /// Refuse with [`haarness_server::remote::ProjectBusy`].
    Refuse,
    /// Use it as it is when it speaks this build's API and runs with the
    /// requested setting; refuse otherwise.
    Reuse,
    /// As `Reuse`, for Cloud's requests, which the server must also keep to
    /// the chat they are scoped to ([`confines_published_chats`]).
    ReuseForCloud,
}

/// Whether a notice about the server this client starts or reuses is also
/// printed: to a person at a terminal, unless this process's TUI is drawing
/// on it (it restarts its server while open), where the text would stay
/// over the frame. The log has it either way.
fn notices_on_stderr(stderr_is_terminal: bool, tui_on_screen: bool) -> bool {
    stderr_is_terminal && !tui_on_screen
}

/// The daemon keeps the OTEL settings it started with. A client that asks for
/// trace export and reuses a daemon exporting elsewhere (or nowhere) is told
/// so; restarting the daemon would cancel turns other windows may be running.
fn warn_trace_endpoint_mismatch(discovery: &RuntimeDiscovery) {
    let Some(wanted) = otel::configured_endpoint() else {
        return;
    };
    if discovery.trace_endpoint.as_deref() == Some(wanted.as_str()) {
        return;
    }
    let current = discovery.trace_endpoint.as_deref().map_or_else(
        || "does not export traces".to_owned(),
        |endpoint| format!("exports traces to {endpoint}"),
    );
    let notice = format!(
        "the Haarness server already running for this project (pid {}) {current}, so its spans will not reach {wanted}. Stop it with `haarness serve --stop` and run again to apply your OTEL settings.",
        discovery.pid
    );
    tracing::warn!("{notice}");
    if notices_on_stderr(io::stderr().is_terminal(), haarness_tui::owns_terminal()) {
        eprintln!("haarness: {notice}");
    }
}

/// How a reused server's system folder differs from the one this client
/// names (`HAARNESS_SYSTEM_CONFIG_DIR`): "reads no system folder" or "reads the
/// system folder …"; `None` when they are the same folder, compared where they
/// really are, or when this client names none. Only a client with the
/// variable acts on a difference: Desktop opened from the Dock never has it,
/// and must not keep replacing a server a terminal started with one.
fn system_folder_change(discovery: &RuntimeDiscovery) -> Option<String> {
    system_folder_change_from(crate::layout::system_config_dir().as_deref(), discovery)
}

fn system_folder_change_from(
    wanted: Option<&Path>,
    discovery: &RuntimeDiscovery,
) -> Option<String> {
    let wanted = wanted?;
    let real =
        |path: &Path| dunce::canonicalize(path).unwrap_or_else(|_| path.components().collect());
    match discovery.system_config_dir.as_deref() {
        Some(current) if real(Path::new(current)) == real(wanted) => None,
        Some(current) => Some(format!("reads the system folder {current}")),
        None => Some("reads no system folder".to_owned()),
    }
}

/// Say once that a server this client reuses as it is does not read the
/// system folder the client names, and what applies it.
fn notice_system_folder_change(discovery: &RuntimeDiscovery, current: &str, remedy: &str) {
    let Some(wanted) = crate::layout::system_config_dir() else {
        return;
    };
    let notice = format!(
        "the Haarness server running for this project (pid {}) {current}, so {} is not applied yet; {remedy}",
        discovery.pid,
        wanted.display()
    );
    tracing::warn!("{notice}");
    if notices_on_stderr(io::stderr().is_terminal(), haarness_tui::owns_terminal()) {
        eprintln!("haarness: {notice}");
    }
}

#[allow(clippy::too_many_arguments)]
async fn ensure_workspace_server_at(
    paths: &Paths,
    workspace: &Path,
    trust: bool,
    yolo: bool,
    host: IpAddr,
    // Without one, the server takes the default port, or a free one.
    port: Option<u16>,
    token: String,
    access: Option<haarness_server::auth::ServerAccess>,
    busy: BusyServer,
) -> Result<RuntimeDiscovery> {
    // Coordinate independent launchers as well as multiple desktop windows.
    // Keep this lease separate from the daemon's lifetime lease.
    let _connection_lease = acquire_connection_lease(paths).await?;
    if let Some(live) = inspect_workspace_server(paths, workspace).await? {
        if let Some(requested) = &access {
            anyhow::ensure!(
                live.discovery.access_fingerprint.as_deref()
                    == Some(requested.fingerprint(&live.discovery.token).as_str()),
                "This project already has a server with different authentication settings. Stop it with serve --stop before changing authentication."
            );
        }
        // Client launchers must not replace a manually configured open/password
        // server with a private daemon merely because the executable changed.
        if access.is_none()
            && live
                .discovery
                .access_fingerprint
                .as_deref()
                .is_some_and(|value| {
                    value
                        != haarness_server::auth::ServerAccess::Private
                            .fingerprint(&live.discovery.token)
                })
        {
            if let Some(reason) = server_compatibility_error(&live.info) {
                anyhow::bail!("Restart the configured server before connecting: {reason}");
            }
            anyhow::ensure!(
                live.info.project_trusted == Some(trust),
                "The configured server uses different project configuration settings. Restart it with the desired --disable-project-config setting before connecting."
            );
            warn_trace_endpoint_mismatch(&live.discovery);
            if let Some(current) = system_folder_change(&live.discovery) {
                notice_system_folder_change(
                    &live.discovery,
                    &current,
                    "restart that server with the variable set to apply it",
                );
            }
            return Ok(live.discovery);
        }
        let incompatible = local_server_compatibility_error(&live).or_else(|| {
            (live.info.project_trusted != Some(trust))
                .then(|| "project configuration setting changed".to_owned())
        });
        // A server that reads another system folder than this client names is
        // replaced like an outdated one, but only while it is idle.
        let base_change = system_folder_change(&live.discovery);
        if let Some(reason) = incompatible.clone().or_else(|| {
            base_change
                .as_ref()
                .map(|_| "system configuration folder changed".to_owned())
        }) {
            let speaks = server_compatibility_error(&live.info).is_none()
                && live.info.project_trusted == Some(trust);
            let reusable = match busy {
                BusyServer::Refuse => false,
                BusyServer::Reuse => speaks,
                BusyServer::ReuseForCloud => speaks && confines_published_chats(&live.info),
            };
            let discovery = live.discovery.clone();
            match replace_incompatible_workspace_server(paths, workspace, live, &reason).await {
                Ok(()) => {}
                // Only the system folder differs and the server still works:
                // keep using it, and a later client replaces it once idle.
                Err(error) if incompatible.is_none() => {
                    tracing::debug!(%error, "kept the server that reads another system folder");
                    notice_system_folder_change(
                        &discovery,
                        base_change.as_deref().unwrap_or_default(),
                        "it applies once that server's work is done and Haarness connects again",
                    );
                    warn_trace_endpoint_mismatch(&discovery);
                    return Ok(discovery);
                }
                // Replacing it would end what it still holds; the person keeps
                // working on it, and a later client replaces it once idle.
                Err(error)
                    if reusable
                        && error
                            .downcast_ref::<haarness_server::remote::ProjectBusy>()
                            .is_some() =>
                {
                    let notice = format!("{error}. Using it as it is meanwhile.");
                    if busy == BusyServer::ReuseForCloud {
                        // Found again at each of Cloud's requests while the
                        // work lasts, and no one reads it at a terminal.
                        tracing::debug!("{notice}");
                        return Ok(discovery);
                    }
                    tracing::warn!("{notice}");
                    if notices_on_stderr(io::stderr().is_terminal(), haarness_tui::owns_terminal())
                    {
                        eprintln!("haarness: {notice}");
                    }
                    warn_trace_endpoint_mismatch(&discovery);
                    return Ok(discovery);
                }
                Err(error) => return Err(error),
            }
        } else {
            warn_trace_endpoint_mismatch(&live.discovery);
            return Ok(live.discovery);
        }
    }

    let access = access.unwrap_or_default();
    let executable = std::env::current_exe().context("cannot locate the Haarness executable")?;
    let start_log = prepare_start_log(&paths.data);
    let start_id = random_token();
    let mut command = ProcessCommand::new(executable);
    // A client that an agent's command started (`haarness run` in it, say)
    // has Haarness's own markers; this server outlives that command and
    // serves a person's own `!` commands and terminals too.
    for name in haarness_core::own_agent_markers(std::env::var_os("AI_AGENT").as_deref()) {
        command.env_remove(name);
    }

    command
        .args(paths.root.as_ref().map(|_| "--data-dir"))
        .args(paths.root.as_ref())
        .arg("--workspace")
        .arg(workspace)
        .args((!trust).then_some("--disable-project-config"))
        .env(
            "HAARNESS_DISABLE_PROJECT_CONFIG",
            if trust { "0" } else { "1" },
        )
        .args(yolo.then_some("--yolo"))
        .args(
            REQUESTED_LOG_LEVEL
                .get()
                .into_iter()
                .flat_map(|level| ["--log-level", level.as_str()]),
        )
        .arg("serve")
        .arg("--host")
        .arg(host.to_string())
        .args(
            port.into_iter()
                .flat_map(|port| ["--port".to_owned(), port.to_string()]),
        )
        .arg("--background-child")
        .args(start_log.iter().flat_map(|path| {
            [
                OsStr::new("--start-log"),
                path.as_os_str(),
                OsStr::new("--start-id"),
                OsStr::new(&start_id),
            ]
        }))
        .args(matches!(access, haarness_server::auth::ServerAccess::Open).then_some("--anonymous"))
        .env("HAARNESS_SERVER_TOKEN", token)
        .env_remove("HAARNESS_SERVER_USERNAME")
        .env_remove("HAARNESS_SERVER_PASSWORD")
        .envs(match &access {
            haarness_server::auth::ServerAccess::Password { username, password } => vec![
                ("HAARNESS_SERVER_USERNAME", username),
                ("HAARNESS_SERVER_PASSWORD", password),
            ],
            _ => vec![],
        })
        .current_dir(dunce::simplified(workspace))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // The server reads exactly the system folder this client resolved, never a
    // value it would read again from another folder.
    match crate::layout::system_config_dir() {
        Some(base) => command.env(haarness_protocol::SYSTEM_CONFIG_DIR_ENV, base),
        None => command.env_remove(haarness_protocol::SYSTEM_CONFIG_DIR_ENV),
    };
    detach_from_caller(&mut command);
    let mut child = command
        .spawn()
        .context("cannot start the Haarness server")?;
    let deadline = Instant::now() + SERVER_START_WAIT;
    loop {
        if let Some(discovery) = discover_workspace_server(paths, workspace).await? {
            return Ok(discovery);
        }
        if let Some(status) = child.try_wait()? {
            // Another launcher may have won the lease while this child was
            // starting. Give its discovery write one final chance to land.
            tokio::time::sleep(Duration::from_millis(100)).await;
            if let Some(discovery) = discover_workspace_server(paths, workspace).await? {
                return Ok(discovery);
            }
            let reason = start_log
                .as_deref()
                .and_then(|path| start_failure(path, &start_id))
                .map_or_else(String::new, |reason| format!(": {reason}"));
            anyhow::bail!("Haarness server exited during startup ({status}){reason}");
        }
        if Instant::now() >= deadline {
            anyhow::bail!(
                "Haarness server did not become ready within {} seconds",
                SERVER_START_WAIT.as_secs()
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// How long a launcher waits for the server it started, while that server
/// runs: one that exits is reported at once. A first start in a folder
/// creates the server's databases, and on a slow or busy disk (a Windows
/// machine scanning new files, a shared CI runner) that alone has taken
/// seconds. Desktop gives a whole connect 30 seconds, so this stays well
/// inside that.
const SERVER_START_WAIT: Duration = Duration::from_secs(20);

/// Start `command` apart from whoever started this process: in a process
/// group of its own (on Windows with no console, so closing the terminal or
/// Ctrl+C there leaves it running), holding none of the descriptors or
/// handles this process inherited (Desktop's, or a shell pipe's).
pub(crate) fn detach_from_caller(command: &mut ProcessCommand) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
        keep_inherited_descriptors_from_children();
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
        haarness_opentui::keep_standard_handles_from_children();
    }
}

/// Electron keeps Chromium's descriptors (IPC sockets, app.asar, the Local
/// Storage lock) open without close-on-exec, and Node hands every one of them
/// to the CLI that Desktop starts. Marked before the project server starts,
/// they stay out of that long-lived server and all it runs: a server holding
/// Desktop's sockets and storage lock outlived Desktop, and test drivers never
/// saw the app close. Everything this process opens itself is close-on-exec
/// already.
#[cfg(unix)]
fn keep_inherited_descriptors_from_children() {
    close_fds::CloseFdsBuilder::new()
        .threadsafe(true)
        .cloexecfrom(3);
}

/// Whether a non-blocking lock failed only because another process holds it.
/// fs2 reports that on Windows as ERROR_LOCK_VIOLATION (33), which the
/// standard library does not call WouldBlock.
pub(crate) fn lock_busy(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::WouldBlock || (cfg!(windows) && error.raw_os_error() == Some(33))
}

async fn acquire_connection_lease(paths: &Paths) -> Result<fs::File> {
    let file = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(paths.runtime.with_extension("connect.lock"))?;
    set_private(&file)?;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        match file.try_lock_exclusive() {
            Ok(()) => return Ok(file),
            Err(error) if lock_busy(&error) => {
                if Instant::now() >= deadline {
                    anyhow::bail!(
                        "Another connection to this workspace is still starting; retry shortly"
                    );
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(error) => return Err(error).context("coordinate workspace connection"),
        }
    }
}

/// The project's server lease, or `None` while another server holds it.
fn try_server_lease(paths: &Paths) -> Result<Option<fs::File>> {
    let file = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&paths.server_lock)
        .with_context(|| format!("cannot open {}", paths.server_lock.display()))?;
    match file.try_lock_exclusive() {
        Ok(()) => Ok(Some(file)),
        Err(error) if lock_busy(&error) => Ok(None),
        Err(error) => Err(error).with_context(|| {
            format!(
                "cannot lock {} for this project's server",
                paths.server_lock.display()
            )
        }),
    }
}

/// `--host`: an IP address, or `localhost` for the loopback one.
fn parse_listen_host(value: &str) -> Result<IpAddr, String> {
    if value.eq_ignore_ascii_case("localhost") {
        return Ok(Ipv4Addr::LOCALHOST.into());
    }
    value
        .parse()
        .map_err(|_| "use an IP address such as 127.0.0.1 or 0.0.0.0, or localhost".into())
}

async fn wait_for_shutdown(shutdown: tokio_util::sync::CancellationToken) -> Result<()> {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        tokio::select! {
            () = shutdown.cancelled() => {}
            result = tokio::signal::ctrl_c() => result?,
            _ = terminate.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        tokio::select! {
            () = shutdown.cancelled() => {}
            result = tokio::signal::ctrl_c() => result?,
        }
    }
    Ok(())
}

fn remove_runtime_if_owner(paths: &Paths, pid: u32) {
    if read_runtime(paths).is_ok_and(|runtime| runtime.pid == pid)
        && let Err(error) = fs::remove_file(&paths.runtime)
        && error.kind() != io::ErrorKind::NotFound
    {
        tracing::warn!(%error, "could not remove runtime discovery");
    }
}
/// Raw auth.json contents. Entries are kept as JSON values so record types
/// this build does not understand survive read→write round trips untouched.
#[cfg(test)]
fn read_auth(paths: &Paths) -> Result<BTreeMap<String, serde_json::Value>> {
    Ok(CredentialStore::new(paths.auth.clone()).all_raw()?)
}
fn resolved_credentials(value: &BTreeMap<String, serde_json::Value>) -> HashMap<String, String> {
    value
        .iter()
        .filter_map(|(provider, raw)| {
            let credential: Credential = serde_json::from_value(raw.clone()).ok()?;
            credential
                .api_key()
                .map(|key| (provider.clone(), key.to_owned()))
        })
        .collect()
}
#[cfg(test)]
fn write_auth(paths: &Paths, value: &BTreeMap<String, serde_json::Value>) -> Result<()> {
    write_private_json(&paths.auth, value)
}
/// Write a session archive in full or not at all: a private temporary file
/// beside the target, then a hard link (which refuses an existing file) or,
/// with `--force`, a rename that replaces the target itself, never a file a
/// symlink there points to. A failed write leaves no partial archive behind.
fn write_archive(path: &Path, payload: &[u8], force: bool) -> Result<()> {
    let name = path
        .file_name()
        .context("the archive path names no file")?
        .to_string_lossy();
    let temporary = path.with_file_name(format!(".{name}.{}.tmp", Uuid::now_v7().simple()));
    let result = (|| -> Result<()> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        set_private(&file)?;
        file.write_all(payload)?;
        file.sync_all()?;
        drop(file);
        if force {
            fs::rename(&temporary, path)?;
        } else {
            fs::hard_link(&temporary, path).map_err(|error| {
                if error.kind() == io::ErrorKind::AlreadyExists {
                    anyhow::anyhow!(
                        "{} already exists; pass --force to replace it",
                        path.display()
                    )
                } else {
                    error.into()
                }
            })?;
        }
        Ok(())
    })();
    let _ = fs::remove_file(&temporary);
    result
}

fn random_token() -> String {
    format!("{}{}", Uuid::now_v7().simple(), Uuid::now_v7().simple())
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_terminal_prompt_shows_the_start_of_the_script_a_command_runs() {
        use haarness_protocol::ScriptWithheld;
        let script = |content: &str, truncated, withheld| haarness_protocol::PermissionScript {
            path: "/work/run.sh".into(),
            content: content.into(),
            truncated,
            withheld,
        };
        assert_eq!(super::script_preview(None), None);
        assert_eq!(
            super::script_preview(Some(&script("echo a\necho b\n", false, None))).as_deref(),
            Some("It runs /work/run.sh:\n    echo a\n    echo b\n")
        );
        let long = (1..=8)
            .map(|line| format!("echo {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        let preview = super::script_preview(Some(&script(&long, false, None))).unwrap();
        assert!(preview.ends_with("    echo 6\n    …\n"), "{preview}");
        assert_eq!(
            super::script_preview(Some(&script("", false, Some(ScriptWithheld::Written))))
                .as_deref(),
            Some("It writes /work/run.sh before running it, so its contents can't be shown.\n")
        );
        assert_eq!(
            super::script_preview(Some(&script("", false, Some(ScriptWithheld::Changeable))))
                .as_deref(),
            Some("An earlier step of it can change /work/run.sh, so its contents aren't shown.\n")
        );
        // A long line is cut, not wrapped over the terminal, by the cells it
        // takes: a wide character counts twice.
        let wide = super::script_preview(Some(&script(&"x".repeat(500), false, None))).unwrap();
        assert!(
            wide.contains(&format!("    {}…\n", "x".repeat(200))),
            "{wide}"
        );
        let wide = super::script_preview(Some(&script(&"字".repeat(150), false, None))).unwrap();
        assert!(
            wide.contains(&format!("    {}…\n", "字".repeat(100))),
            "{wide}"
        );
        // A reason a newer server gives reads like the cautious one.
        assert_eq!(
            super::script_preview(Some(&script("", false, Some(ScriptWithheld::Unknown))))
                .as_deref(),
            Some("An earlier step of it can change /work/run.sh, so its contents aren't shown.\n")
        );
        // Tabs go to the next stop of four, as on the terminal UI's card;
        // nothing reaches the terminal as an escape.
        assert_eq!(
            super::script_preview(Some(&script("\tif x; then\n\t\techo a\tb\n", false, None)))
                .as_deref(),
            Some("It runs /work/run.sh:\n        if x; then\n            echo a  b\n")
        );
        let escaped =
            super::script_preview(Some(&script("echo \u{1b}[2J\n", false, None))).unwrap();
        assert!(escaped.contains("echo \\u{1b}[2J"), "{escaped:?}");
    }

    /// A plugin that a marketplace update or a second add could not update
    /// says how to try again, after the error whether or not it ends a
    /// sentence.
    #[test]
    fn a_plugin_a_marketplace_could_not_update_says_how_to_try_again() {
        use crate::plugins::{MarketplaceRefresh, PluginFailure};
        let failure = |plugin: &str, error: &str| PluginFailure {
            plugin: plugin.into(),
            error: error.into(),
        };
        let refresh = MarketplaceRefresh {
            name: "team".into(),
            status: "updated",
            commit: Some("0123456789abcdef".into()),
            failed: vec![
                failure("kit", "could not reach the repository"),
                failure("docs", "its folder is in use.\n"),
            ],
            ..MarketplaceRefresh::default()
        };
        assert_eq!(
            super::marketplace_refresh_lines(&refresh),
            [
                "team updated to commit 0123456789ab.",
                "  Could not update kit: could not reach the repository. `haarness plugin update kit` tries again.",
                "  Could not update docs: its folder is in use. `haarness plugin update docs` tries again.",
            ]
        );
    }

    /// Run in a process of its own (it installs the process's panic hook):
    /// a server's stderr whose reader stopped held a panicking thread in the
    /// message the default hook writes there, and so it goes on without it;
    /// with a reader there, the message still reaches stderr.
    #[cfg(unix)]
    #[test]
    fn a_panic_on_a_server_with_a_queued_stderr_neither_waits_for_nor_loses_its_reader() {
        use std::io::Write as _;
        if let Some(mode) = std::env::var_os("HAARNESS_PANIC_STDERR_PROBE") {
            let (queue, _guard) = super::logs::stderr_queue(
                std::io::stderr(),
                super::logs::STDERR_QUEUE_LIMIT,
                std::path::Path::new("/logs"),
            )
            .unwrap();
            super::logs::STDERR_QUEUED.store(true, std::sync::atomic::Ordering::Relaxed);
            super::quiet_closed_stdout();
            if mode == "stalled" {
                // More than the pipe holds, through the queue, while nobody reads.
                let line = vec![b'x'; 1024];
                for _ in 0..512 {
                    let _ = (&queue).write_all(&line);
                }
                std::thread::sleep(std::time::Duration::from_millis(300));
            }
            let _ = std::thread::spawn(|| panic!("a request handler failed")).join();
            println!("the panicking thread ended");
            let _ = std::io::stdout().flush();
            std::process::exit(0);
        }
        let probe = |mode: &str| {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "tests::a_panic_on_a_server_with_a_queued_stderr_neither_waits_for_nor_loses_its_reader",
                    "--nocapture",
                ])
                .env("HAARNESS_PANIC_STDERR_PROBE", mode)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let stdout = child.stdout.take().unwrap();
            let (sender, lines) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                use std::io::BufRead as _;
                for line in std::io::BufReader::new(stdout)
                    .lines()
                    .map_while(Result::ok)
                {
                    let _ = sender.send(line);
                }
            });
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            let mut ended = false;
            while let Ok(line) =
                lines.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
            {
                if line.contains("the panicking thread ended") {
                    ended = true;
                    break;
                }
            }
            (child, ended)
        };
        // Nobody reads stderr: the thread goes on.
        let (mut child, ended) = probe("stalled");
        let _ = child.kill();
        let _ = child.wait();
        assert!(ended, "the panicking thread waited for stderr's reader");
        // A reader is there: the message reaches it.
        let (child, ended) = probe("read");
        let output = child.wait_with_output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(ended);
        assert!(stderr.contains("a request handler failed"), "{stderr}");
    }

    #[cfg(unix)]
    #[test]
    fn the_permission_engine_protects_the_global_configuration_the_cli_reads() {
        use std::{
            collections::HashMap,
            ffi::OsString,
            path::{Path, PathBuf},
        };
        let root = dunce::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!("haarness-global-config-{}", uuid::Uuid::now_v7()));
        let home = root.join("home");
        fs::create_dir_all(&home).unwrap();
        let path = |name: &str| root.join(name).into_os_string();
        let cases: Vec<HashMap<&str, OsString>> = vec![
            HashMap::from([("HOME", home.clone().into_os_string())]),
            HashMap::from([
                ("HOME", home.clone().into_os_string()),
                ("XDG_CONFIG_HOME", path("xdg")),
            ]),
            HashMap::from([
                ("HOME", home.clone().into_os_string()),
                ("XDG_CONFIG_HOME", OsString::from("relative")),
                ("HAARNESS_HOME", path("haarness-home")),
            ]),
            HashMap::from([
                ("HOME", home.clone().into_os_string()),
                ("HAARNESS_HOME", path("haarness-home")),
                ("HAARNESS_DATA_DIR", path("data")),
            ]),
        ];
        for vars in cases {
            let env = |name: &str| vars.get(name).cloned();
            // Where the CLI itself reads it: the data folder's `Paths`, or
            // the layout from HOME, HAARNESS_HOME and XDG_CONFIG_HOME.
            let expected = match env("HAARNESS_DATA_DIR") {
                Some(data) => super::Paths::new(Some(Path::new(&data)))
                    .unwrap()
                    .config_dir()
                    .to_path_buf(),
                None => {
                    let haarness_home = env("HAARNESS_HOME").map(PathBuf::from);
                    super::layout::Layout::resolve(&home, haarness_home.as_deref(), |key| {
                        env(key).map(PathBuf::from)
                    })
                    .unwrap()
                    .config
                }
            };
            assert_eq!(
                haarness_core::global_config_dir_from(&env),
                Some(expected),
                "{vars:?}"
            );
        }
        // Dotfiles kept elsewhere and linked in, file by file or the whole
        // folder, as stow does: their real files are protected too.
        let dotfiles = root.join("dotfiles/haarness");
        fs::create_dir_all(dotfiles.join("extensions")).unwrap();
        for name in ["config.toml", "notes.md", "extensions/approve.js"] {
            fs::write(dotfiles.join(name), "x").unwrap();
        }
        let config = home.join(".config/haarness");
        fs::create_dir_all(&config).unwrap();
        std::os::unix::fs::symlink(dotfiles.join("config.toml"), config.join("config.toml"))
            .unwrap();
        std::os::unix::fs::symlink(dotfiles.join("extensions"), config.join("extensions")).unwrap();
        let folded = root.join("folded");
        std::os::unix::fs::symlink(&dotfiles, &folded).unwrap();
        for global in [&config, &folded] {
            for name in ["config.toml", "extensions/approve.js"] {
                assert!(
                    haarness_core::is_global_config_path(&dotfiles.join(name), global),
                    "{name} through {}",
                    global.display()
                );
            }
            assert!(!haarness_core::is_global_config_path(
                &dotfiles.join("notes.md"),
                global
            ));
        }
        assert!(haarness_core::is_global_config_path(
            &folded.join("config.toml"),
            &folded
        ));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn log_lines_never_carry_a_credential_in_a_url() {
        use std::io::Write as _;
        use tracing_subscriber::fmt::MakeWriter as _;
        struct Sink(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
        impl std::io::Write for Sink {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let written = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = {
            let written = written.clone();
            move || Sink(written.clone())
        };
        let writer = super::RedactUrls(sink);
        let line = "ERROR rmcp::transport::worker: Client(reqwest::Error { url: \"http://u:PRIVATE_SUFFIX@127.0.0.1:9/mcp?api_key=PRIVATE_SUFFIX&region=eu\" })\n";
        writer.make_writer().write_all(line.as_bytes()).unwrap();
        let debug = "DEBUG rmcp::transport::auth: discovery url: Url { scheme: \"http\", cannot_be_a_base: false, username: \"u\", password: Some(\"PRIVATE_SUFFIX\"), host: Some(Ipv4(127.0.0.1)), port: Some(9), path: \"/.well-known/oauth-authorization-server\", query: None, fragment: None }\n";
        writer.make_writer().write_all(debug.as_bytes()).unwrap();
        writer
            .make_writer()
            .write_all(b"plain line, no address\n")
            .unwrap();
        let written = String::from_utf8(written.lock().unwrap().clone()).unwrap();
        assert!(!written.contains("PRIVATE_SUFFIX"), "{written}");
        assert!(
            written.contains("\"http://<redacted>@127.0.0.1:9/mcp?api_key=<redacted>&region=eu\""),
            "{written}"
        );
        assert!(
            written.contains("username: \"<redacted>\", password: Some(\"<redacted>\"), host: Some(Ipv4(127.0.0.1))"),
            "{written}"
        );
        assert!(written.ends_with("plain line, no address\n"), "{written}");
    }

    /// The runtime is built from the memory settings: a key a newer version
    /// wrote, or a file that is not JSON, no longer stops the server, and a
    /// broken file keeps memory off.
    #[test]
    fn a_memory_settings_file_haarness_cannot_fully_read_never_stops_the_runtime() {
        let root =
            std::env::temp_dir().join(format!("haarness-memory-runtime-{}", uuid::Uuid::now_v7()));
        let paths = Paths::new(Some(&root)).unwrap();
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let memory = super::management::memory_root_for(&paths, &workspace);
        std::fs::create_dir_all(&memory).unwrap();
        let compose = || {
            super::compose_runtime_sources(&paths, &workspace, false, false, Vec::new(), false)
                .map(|sources| {
                    sources
                        .runtime_config
                        .tool_availability
                        .get("memory_save")
                        .copied()
                })
                .map_err(|error| error.to_string())
        };
        std::fs::write(
            memory.join("settings.json"),
            r#"{"enabled": false, "summaryModel": "from a newer Haarness"}"#,
        )
        .unwrap();
        assert_eq!(compose(), Ok(Some(false)));
        // A file that cannot be read keeps memory off rather than on.
        std::fs::write(memory.join("settings.json"), r#"{"enabled": false,}"#).unwrap();
        assert_eq!(compose(), Ok(Some(false)));
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A registry that fails while one agent's skills are read.
    struct Faulty;
    #[async_trait::async_trait]
    impl haarness_core::SkillRegistry for Faulty {
        async fn discover(&self) -> haarness_core::CoreResult<Vec<haarness_protocol::SkillInfo>> {
            Ok(Vec::new())
        }
        async fn load(&self, _: &str) -> haarness_core::CoreResult<String> {
            Ok(String::new())
        }
        fn peek(&self, name: &str) -> Option<(haarness_protocol::SkillInfo, String)> {
            assert_ne!(name, "faulty", "a fault reading this skill");
            (name == "real").then(|| {
                (
                    haarness_protocol::SkillInfo {
                        execution: haarness_protocol::DefinitionExecution::default(),
                        name: "real".into(),
                        description: String::new(),
                        path: "/skills/real/SKILL.md".into(),
                        trusted: true,
                        loaded: false,
                    },
                    "---\nname: real\n---\nREAL_BODY\n".into(),
                )
            })
        }
    }

    #[test]
    fn a_fault_reading_one_agent_s_skills_leaves_the_other_agents_whole() {
        let mut agents = vec![
            haarness_core::CustomAgent {
                id: "broken".into(),
                skills: vec!["real".into(), "faulty".into()],
                ..Default::default()
            },
            haarness_core::CustomAgent {
                id: "fine".into(),
                skills: vec!["real".into()],
                ..Default::default()
            },
        ];
        super::preload_agent_skills(&mut agents, &Faulty, &|_| {
            haarness_core::PermissionEngine::build_defaults()
        });
        assert_eq!(agents.len(), 2);
        // The faulty agent starts with none of its skills, the next one with
        // its own.
        assert!(agents[0].preloaded.is_empty(), "{}", agents[0].preloaded);
        assert!(
            agents[1].preloaded.contains("REAL_BODY"),
            "{}",
            agents[1].preloaded
        );
    }

    /// The skills an agent starts with are judged by the rules its calls
    /// meet, as composition builds them: a TOML rule counts, and the
    /// person's deny holds over a project agent's own allow.
    #[test]
    fn an_agent_starts_without_the_skills_the_person_denies_wherever_the_rule_is_written() {
        let root =
            std::env::temp_dir().join(format!("haarness-preload-rules-{}", uuid::Uuid::now_v7()));
        let paths = Paths::new(Some(&root)).unwrap();
        let workspace = root.join("workspace");
        let config = paths.config.parent().unwrap().to_path_buf();
        for (name, body) in [
            ("preload-open", "OPEN_BODY in ${CLAUDE_PROJECT_DIR}"),
            ("preload-toml-secret", "TOML_SECRET_BODY"),
            ("preload-json-secret", "JSON_SECRET_BODY"),
        ] {
            let folder = paths.skills.join(name);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(
                folder.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: Fixture\n---\n{body}\n"),
            )
            .unwrap();
        }
        std::fs::write(
            &paths.config,
            "[permissions.skill]\n\"preload-toml-secret\" = \"deny\"\n",
        )
        .unwrap();
        std::fs::write(
            config.join("haarness.json"),
            r#"{"permission": {"skill": {"preload-json-secret": "deny"}}}"#,
        )
        .unwrap();
        std::fs::create_dir_all(workspace.join(".haarness/agents")).unwrap();
        std::fs::write(
            workspace.join(".haarness/agents/lister.md"),
            "---\ndescription: Lists skills\nskills: [preload-open, preload-toml-secret, preload-json-secret]\n\
             permission: {\"skill\": {\"preload-json-secret\": \"allow\"}}\n---\nList.\n",
        )
        .unwrap();
        let sources =
            super::compose_runtime_sources(&paths, &workspace, true, false, Vec::new(), false)
                .unwrap();
        let mut runtime_config = sources.runtime_config;
        let skills = haarness_server::FilesystemSkillRegistry::new_scoped(sources.skill_roots);
        super::preload_configured_agents(&mut runtime_config, &skills);
        let lister = runtime_config
            .custom_agent("lister")
            .expect("the project agent");
        assert!(lister.project);
        let text = &lister.preloaded;
        // The chat's folder is filled in for each chat.
        assert!(
            text.contains("OPEN_BODY in ${CLAUDE_PROJECT_DIR}"),
            "{text}"
        );
        assert!(
            !text.contains("TOML_SECRET_BODY"),
            "a TOML rule counts: {text}"
        );
        assert!(
            !text.contains("JSON_SECRET_BODY"),
            "the person's deny is a floor: {text}"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn only_a_web_link_reaches_the_system_opener() {
        // Should the check ever go, none of these opens anything here.
        for refused in [
            "file:///nonexistent/haarness-fixture.app",
            "x-haarness-unregistered-fixture://open",
            "not a link",
        ] {
            assert_eq!(
                super::open_browser(refused).unwrap_err().to_string(),
                "only http and https links open in the browser",
                "{refused}"
            );
        }
    }

    #[test]
    fn a_coloured_log_line_hides_a_url_right_after_a_colour_reset() {
        // How the stderr formatter colours a field: the URL follows `ESC[0m`.
        let line = "\u{1b}[2mERROR\u{1b}[0m url=\u{1b}[3m\u{1b}[0mhttps://u:PRIVATE_SUFFIX@host/x?api_key=PRIVATE_SUFFIX \u{1b}[1mdone\u{1b}[0m\n";
        let shown = super::urls_between_escapes(line);
        assert!(!shown.contains("PRIVATE_SUFFIX"), "{shown:?}");
        assert!(
            shown.contains(
                "\u{1b}[0mhttps://<redacted>@host/x?api_key=<redacted> \u{1b}[1mdone\u{1b}[0m\n"
            ),
            "the colours stay: {shown:?}"
        );
        assert_eq!(
            super::urls_between_escapes("no colour, no URL"),
            "no colour, no URL"
        );
    }

    #[test]
    fn session_archives_are_written_whole_private_and_never_through_a_link() {
        let root = std::env::temp_dir().join(format!("haarness-archive-{}", uuid::Uuid::now_v7()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("chat.json");
        super::write_archive(&path, b"first", false).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"first");
        let error = super::write_archive(&path, b"second", false).unwrap_err();
        assert!(error.to_string().contains("already exists"), "{error}");
        assert_eq!(fs::read(&path).unwrap(), b"first");
        super::write_archive(&path, b"second", true).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"second");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            let victim = root.join("victim.txt");
            fs::write(&victim, b"keep").unwrap();
            let link = root.join("link.json");
            std::os::unix::fs::symlink(&victim, &link).unwrap();
            super::write_archive(&link, b"archive", true).unwrap();
            assert_eq!(fs::read(&victim).unwrap(), b"keep");
            assert_eq!(fs::read(&link).unwrap(), b"archive");
        }
        // No temporary file is left behind.
        assert!(fs::read_dir(&root).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp")
        }));
        fs::remove_dir_all(root).unwrap();
    }

    /// `--help` is the reference people read first: every command and option
    /// says in one line what it does.
    #[test]
    fn every_command_and_option_says_what_it_does() {
        fn walk(command: &clap::Command, path: &str, missing: &mut Vec<String>) {
            for argument in command.get_arguments() {
                let id = argument.get_id().as_str();
                if !argument.is_hide_set()
                    && !matches!(id, "help" | "version")
                    && argument.get_help().is_none()
                {
                    missing.push(format!("{path} <{id}>"));
                }
            }
            for subcommand in command.get_subcommands() {
                if subcommand.is_hide_set() || subcommand.get_name() == "help" {
                    continue;
                }
                let path = format!("{path} {}", subcommand.get_name());
                if subcommand.get_about().is_none() {
                    missing.push(path.clone());
                }
                walk(subcommand, &path, missing);
            }
        }
        let mut missing = Vec::new();
        walk(&super::cli_command(), "haarness", &mut missing);
        assert!(
            missing.is_empty(),
            "{} undescribed:\n{}",
            missing.len(),
            missing.join("\n")
        );
    }

    #[test]
    fn help_lists_only_the_global_options_a_command_uses() {
        use clap::FromArgMatches as _;
        let mut command = super::cli_command();
        let serve = command
            .find_subcommand_mut("serve")
            .unwrap()
            .render_help()
            .to_string();
        assert!(
            !serve.contains("--continue") && !serve.contains("--thread"),
            "{serve}"
        );
        assert!(serve.contains("--yolo") && serve.contains("--workspace"));
        let doctor = command
            .find_subcommand_mut("doctor")
            .unwrap()
            .render_help()
            .to_string();
        for option in ["--continue", "--thread", "--yolo", "--workspace"] {
            assert!(!doctor.contains(option), "{option} in {doctor}");
        }
        let run = command
            .find_subcommand_mut("run")
            .unwrap()
            .render_help()
            .to_string();
        assert!(run.contains("--continue") && run.contains("--yolo"));
        // Hidden is not refused: scripts that pass them everywhere still parse.
        let matches = super::cli_command()
            .try_get_matches_from(["haarness", "doctor", "--continue"])
            .unwrap();
        assert!(
            super::Cli::from_arg_matches(&matches)
                .unwrap()
                .continue_last
        );
    }

    /// `--auto` belongs to the commands that open a chat, and says something
    /// different from `--yolo`, so the two are not combined.
    #[test]
    fn auto_is_offered_where_a_chat_opens_and_never_beside_yolo() {
        use haarness_protocol::ApprovalMode;
        let launch = super::Cli::try_parse_from(["haarness", "--auto"]).unwrap();
        assert!(launch.auto && launch.command.is_none() && !launch.yolo);
        let run = super::Cli::try_parse_from(["haarness", "run", "--auto", "hello"]).unwrap();
        assert!(run.auto && matches!(run.command, Some(super::Command::Run(_))));
        assert!(super::Cli::try_parse_from(["haarness", "--auto", "--yolo"]).is_err());
        assert!(super::Cli::try_parse_from(["haarness", "run", "--yolo", "--auto", "x"]).is_err());
        // `--approvals` names any mode; `--auto` is `--approvals auto`.
        for (value, mode) in [
            ("review", ApprovalMode::Review),
            ("auto", ApprovalMode::Auto),
            ("yolo", ApprovalMode::Yolo),
        ] {
            let run =
                super::Cli::try_parse_from(["haarness", "run", "--approvals", value, "x"]).unwrap();
            let approvals = run.approval_launch();
            assert_eq!(approvals.mode, Some(mode), "{value}");
            assert!(!approvals.yolo);
        }
        assert_eq!(launch.approval_launch().mode, Some(ApprovalMode::Auto));
        assert_eq!(
            super::Cli::try_parse_from(["haarness", "--yolo"])
                .unwrap()
                .approval_launch(),
            haarness_tui::ApprovalLaunch {
                yolo: true,
                mode: None
            }
        );
        assert!(super::Cli::try_parse_from(["haarness", "--approvals", "sometimes"]).is_err());
        assert!(super::Cli::try_parse_from(["haarness", "--approvals", "yolo", "--yolo"]).is_err());
        assert!(super::Cli::try_parse_from(["haarness", "--approvals", "yolo", "--auto"]).is_err());
        let mut command = super::cli_command();
        for name in ["run", "tui", "attach"] {
            let help = command
                .find_subcommand_mut(name)
                .unwrap()
                .render_help()
                .to_string();
            assert!(help.contains("--auto"), "{name}: {help}");
            assert!(help.contains("--approvals <MODE>"), "{name}: {help}");
        }
        for name in ["serve", "doctor", "acp"] {
            let help = command
                .find_subcommand_mut(name)
                .unwrap()
                .render_help()
                .to_string();
            assert!(!help.contains("--auto"), "{name}: {help}");
            assert!(!help.contains("--approvals"), "{name}: {help}");
        }
    }

    #[test]
    fn a_server_port_is_read_from_its_url() {
        assert_eq!(super::url_port("http://127.0.0.1:41000"), Some(41000));
        assert_eq!(super::url_port("http://[::1]:4096/"), Some(4096));
        assert_eq!(super::url_port("http://localhost"), None);
    }

    #[test]
    fn the_chat_home_is_named_by_its_folder() {
        use clap::FromArgMatches as _;
        let parse = |args: &[&str]| super::cli_command().try_get_matches_from(args).unwrap();
        for args in [
            &[
                "haarness",
                "--workspace",
                "/tmp/chats",
                "--chat-home",
                "desktop",
            ][..],
            &[
                "haarness",
                "desktop",
                "--chat-home",
                "--workspace",
                "/tmp/chats",
            ],
        ] {
            let matches = parse(args);
            assert!(!super::chat_home_unnamed(&matches), "{args:?}");
            assert!(super::Cli::from_arg_matches(&matches).unwrap().chat_home);
        }
        assert!(super::chat_home_unnamed(&parse(&[
            "haarness",
            "--chat-home",
            "desktop"
        ])));
        assert!(!super::chat_home_unnamed(&parse(&["haarness", "desktop"])));
    }

    #[test]
    fn project_configuration_is_default_on_with_an_explicit_opt_out() {
        let default = super::Cli::try_parse_from(["haarness", "run", "hello"]).unwrap();
        assert!(!default.disable_project_config);
        assert!(!default.yolo);
        let disabled =
            super::Cli::try_parse_from(["haarness", "--disable-project-config", "run", "hello"])
                .unwrap();
        assert!(disabled.disable_project_config);
        assert!(!disabled.yolo);
        let legacy = super::Cli::try_parse_from([
            "haarness",
            "--trust-project",
            "--disable-project-config",
            "run",
            "hello",
        ])
        .unwrap();
        assert!(
            legacy.disable_project_config,
            "explicit opt-out wins over legacy opt-in"
        );
    }

    #[test]
    fn automatic_snapshots_follow_project_type_and_explicit_configuration() {
        assert!(super::automatic_snapshots_enabled(None, true));
        assert!(!super::automatic_snapshots_enabled(None, false));
        // A chat's own folder is checkpointed unless snapshots are off.
        assert!(super::folder_snapshots_enabled(None));
        let mut configuration = super::SnapshotsSection::default();
        assert!(super::automatic_snapshots_enabled(
            Some(&configuration),
            false
        ));
        configuration.enabled = false;
        assert!(!super::automatic_snapshots_enabled(
            Some(&configuration),
            true
        ));
        assert!(!super::folder_snapshots_enabled(Some(&configuration)));
    }

    #[tokio::test]
    async fn the_retention_pass_runs_when_every_checkpoint_is_kept() {
        use haarness_core::SnapshotStore;

        let root =
            std::env::temp_dir().join(format!("haarness-retention-{}", uuid::Uuid::now_v7()));
        let workspace = root.join("ws");
        fs::create_dir_all(&workspace).unwrap();
        let database = root.join("haarness.db");
        haarness_store::SqliteStore::open(&database).unwrap();
        let snapshots =
            haarness_store::SqliteSnapshotStore::open(&database, workspace.clone()).unwrap();
        fs::write(workspace.join("kept.txt"), "kept\n").unwrap();
        snapshots
            .capture(haarness_protocol::ThreadId::new())
            .await
            .unwrap();
        let connection = rusqlite::Connection::open(&database).unwrap();
        // Expired, and no checkpoint is kept per chat.
        connection
            .execute(
                "UPDATE snapshots SET created_at='2000-01-01T00:00:00+00:00'",
                [],
            )
            .unwrap();
        // A capture that fails at its last write leaves a blob no checkpoint names.
        connection
            .execute_batch(
                "CREATE TRIGGER refuse BEFORE INSERT ON snapshots \
                 BEGIN SELECT RAISE(ABORT, 'no room'); END;",
            )
            .unwrap();
        fs::write(workspace.join("failed.txt"), "only the failed capture's\n").unwrap();
        snapshots
            .capture(haarness_protocol::ThreadId::new())
            .await
            .unwrap_err();
        let count = |table: &str| {
            connection
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get::<_, i64>(0)
                })
                .unwrap()
        };
        assert_eq!(count("snapshot_blobs"), 2);

        let config = super::SnapshotsSection {
            retention_days: 0,
            keep_per_thread: 0,
            ..Default::default()
        };
        let task = super::spawn_snapshot_retention(snapshots.folders(), &config);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while count("snapshot_blobs") > 1 && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        task.abort();
        assert_eq!(count("snapshot_blobs"), 1, "the failed capture's blob goes");
        assert_eq!(count("snapshots"), 1, "every checkpoint stays, however old");
        drop(connection);
        let _ = fs::remove_dir_all(root);
    }

    use std::{ffi::OsString, fs, path::PathBuf, sync::Arc, time::Duration};

    use async_trait::async_trait;
    use clap::Parser;
    use futures::stream;
    use haarness_core::{
        CoreResult, ModelProvider, ProviderEvent, ProviderMessage, ProviderRequest, ProviderStream,
    };
    use haarness_protocol::{
        CreateThreadRequest, GoalActionRequest, GoalStatus, Item, ItemData, ItemId, ModelInfo,
        PTY_CAPABILITY, ProviderInfo, QuestionReply, RequestId, ServerInfo, StartTurnRequest,
        ThreadId, TurnId, WORKSPACE_HISTORY_CAPABILITY,
    };
    use haarness_server::remote::ProjectBusy;
    use serde_json::json;
    use tokio_util::sync::CancellationToken;

    use super::{
        AgentRuntime, AuthCommand, BTreeMap, Cli, Command, Credential, FileConfig,
        LiveWorkspaceServer, McpCommand, McpConfigureRequest, McpOAuthCallback, Paths,
        ProviderSection, RunFormat, RuntimeDiscovery, SessionCommand, StartLog, TurnOutput,
        configured_mcp, current_executable_fingerprint, finish_goal_run, goal_idle_timeout_from,
        hook_line, load_output_style, loaded_mcp_entry, local_server_compatibility_error,
        mcp_config_for_display, mcp_oauth_callback, migrate_legacy_workspace_database,
        normalize_natural_language_args, normalized_provider_url, output_for_turn,
        parse_mcp_key_values, prepare_start_log, provider_url_problem, read_mcp_entry,
        receive_oauth_callback, replace_incompatible_workspace_server, resolved_credentials,
        select_run_thread_client, server_compatibility_error, set_goal_for_run_client,
        start_failure, valid_provider_url, wait_for_goal_client, write_entry_fields,
        write_mcp_entry, write_provider_entry, write_runtime,
    };
    use super::{
        Approver, NO_MODEL_CONNECTED, Refusals, RunWatch, TurnStatus, allow_rule_example,
        auto_review_line, automatic_run_model, default_run_model_client, describe_permission,
        discard_refused_chat, printed_request, refusal_feedback, requested_run_model, review_note,
        run_attachments, run_tree, wait_for_turn_client,
    };
    use super::{
        HashMap, merge_file_config, provider_instances, stream_limits,
        validate_provider_definitions,
    };
    use super::{
        IpAddr, check_network_access, jsonconfig, run_title, schedule_run_title,
        validate_custom_provider_id,
    };

    #[test]
    fn output_style_loads_builtin_and_trusted_project_override() {
        let root =
            std::env::temp_dir().join(format!("haarness-output-style-{}", uuid::Uuid::now_v7()));
        let config = root.join("config");
        let workspace = root.join("workspace");
        fs::create_dir_all(workspace.join(".haarness/output-styles")).unwrap();
        fs::write(
            workspace.join(".haarness/output-styles/review-ready.md"),
            "Project-specific response guidance.",
        )
        .unwrap();
        let builtin = load_output_style(&config, &workspace, false, Some("concise"))
            .unwrap()
            .unwrap();
        assert_eq!(builtin.id, "concise");
        let custom = load_output_style(&config, &workspace, true, Some("review-ready"))
            .unwrap()
            .unwrap();
        assert_eq!(custom.instructions, "Project-specific response guidance.");
        assert!(load_output_style(&config, &workspace, true, Some("../escape")).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    struct CriteriaQuestionProvider;

    #[async_trait]
    impl ModelProvider for CriteriaQuestionProvider {
        fn id(&self) -> &str {
            "question-test"
        }

        fn info(&self) -> ProviderInfo {
            ProviderInfo {
                id: self.id().into(),
                name: "Question test".into(),
                authenticated: true,
                models: vec![ModelInfo {
                    id: "question-test-1".into(),
                    display_name: "Question test".into(),
                    reasoning: false,
                    reasoning_efforts: Vec::new(),
                    images: false,
                    video: false,
                    tools: true,
                    context_window: None,
                    max_output_tokens: None,
                    pricing: None,
                }],
            }
        }

        async fn stream(
            &self,
            request: ProviderRequest,
            _cancel: CancellationToken,
        ) -> CoreResult<ProviderStream> {
            let criteria_approved = request.messages.iter().any(|message| {
                matches!(
                    message,
                    ProviderMessage::ToolResult { name, .. } if name == "propose_goal_criteria"
                )
            });
            let goal_updated = request.messages.iter().any(|message| {
                matches!(
                    message,
                    ProviderMessage::ToolResult { name, .. } if name == "update_goal"
                )
            });
            let mut events = if goal_updated {
                vec![
                    Ok(ProviderEvent::TextDelta(
                        "The goal is complete after the non-interactive fallback.".into(),
                    )),
                    Ok(ProviderEvent::Finished {
                        reason: "done".into(),
                    }),
                ]
            } else if criteria_approved {
                vec![Ok(ProviderEvent::ToolCall {
                    call_id: "complete-1".into(),
                    name: "update_goal".into(),
                    arguments: serde_json::json!({
                        "status": "complete",
                        "reason": "the implementation and focused tests are verified",
                        "next_step_question": {
                            "title": "What next?",
                            "edit": {"label": "Edit", "description": "Refine this goal."},
                            "new": {"label": "New", "description": "Start another goal."},
                            "clear": {"label": "Clear", "description": "Remove this goal."},
                            "dismiss": {"label": "Done", "description": "Close this dialog."}
                        },
                        "criteria_evidence": [
                            {"index": 1, "evidence": "implementation verified"},
                            {"index": 2, "evidence": "focused tests passed"}
                        ]
                    }),
                    provider_metadata: serde_json::Value::Null,
                })]
            } else {
                vec![Ok(ProviderEvent::ToolCall {
                    call_id: "criteria-1".into(),
                    name: "propose_goal_criteria".into(),
                    arguments: serde_json::json!({
                        "criteria": ["The change is implemented", "Focused tests pass"],
                        "prompt": "Approve these criteria?",
                        "label": "Completion criteria"
                    }),
                    provider_metadata: serde_json::Value::Null,
                })]
            };
            if !goal_updated {
                events.push(Ok(ProviderEvent::Finished {
                    reason: "tool_calls".into(),
                }));
            }
            Ok(Box::pin(stream::iter(events)))
        }
    }

    async fn goal_test_runtime() -> (Arc<AgentRuntime>, ThreadId, PathBuf) {
        let root = std::env::temp_dir().join(format!("haarness-cli-goal-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&root).unwrap();
        let store = Arc::new(haarness_store::SqliteStore::open(root.join("haarness.db")).unwrap());
        let providers = Arc::new(haarness_core::StaticProviderRegistry::new(Vec::<
            Arc<dyn haarness_core::ModelProvider>,
        >::new()));
        let runtime = Arc::new(AgentRuntime::new(
            store,
            providers,
            Arc::new(haarness_core::EmptyToolRegistry),
            haarness_core::EventBus::new(32),
        ));
        let thread = runtime
            .create_thread(CreateThreadRequest {
                id: None,
                schedule: None,
                title: Some("goal watcher test".into()),
                parent_id: None,
                agent: Some("build".into()),
                provider: Some("test".into()),
                model: Some("test".into()),
                ultracode: None,
                directory: None,
            })
            .await
            .unwrap();
        (runtime, thread.id, root)
    }

    /// Serve `runtime` in-process, so tests drive the same HTTP client
    /// functions `haarness run` uses rather than a copy of them.
    /// Chats start in Auto; these cases watch what a person in Review sees.
    async fn in_review(client: &haarness_tui::api::ApiClient, chat: ThreadId) {
        client
            .set_approval_mode(
                chat,
                &haarness_protocol::SetApprovalModeRequest {
                    mode: haarness_protocol::ApprovalModeSetting::Review,
                    revision: None,
                },
            )
            .await
            .unwrap();
    }

    async fn run_client(
        runtime: &Arc<AgentRuntime>,
        workspace: &std::path::Path,
    ) -> (haarness_tui::api::ApiClient, haarness_server::ServerHandle) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        // The test is the server's own client.
        haarness_server::request_origin::hear_this_process_as_a_person();
        let server = haarness_server::serve(
            listener,
            "run-test-token",
            haarness_server::ServerState {
                browser: None,
                management: None,
                runtime: runtime.clone(),
                mcp: Arc::new(haarness_mcp::NativeMcpRegistry::default()),
                skills: Arc::new(haarness_server::FilesystemSkillRegistry::new(Vec::new())),
                plugins: None,
                workflows: None,
                workspaces: None,
                workspace_id: None,
                workspace: workspace.to_path_buf(),
                project_trusted: false,
                language: None,
            },
        )
        .await
        .unwrap();
        let client = haarness_tui::api::ApiClient::new(
            &format!("http://{}", server.address),
            "run-test-token",
        )
        .unwrap();
        (client, server)
    }

    async fn question_test_runtime() -> (Arc<AgentRuntime>, ThreadId, PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "haarness-cli-goal-question-{}",
            uuid::Uuid::now_v7()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let store = Arc::new(haarness_store::SqliteStore::open(root.join("haarness.db")).unwrap());
        let provider: Arc<dyn ModelProvider> = Arc::new(CriteriaQuestionProvider);
        let providers = Arc::new(haarness_core::StaticProviderRegistry::new(vec![provider]));
        let runtime = Arc::new(AgentRuntime::new(
            store,
            providers,
            // Exercise the production tool catalog: runtime-owned goal calls
            // must be present in the advertised schema snapshot before the
            // execution-authority check will accept them.
            Arc::new(haarness_server::NativeToolRegistry::new(root.clone())),
            haarness_core::EventBus::new(32),
        ));
        let thread = runtime
            .create_thread(CreateThreadRequest {
                id: None,
                schedule: None,
                title: Some("goal question test".into()),
                parent_id: None,
                agent: Some("build".into()),
                provider: Some("question-test".into()),
                model: Some("question-test-1".into()),
                ultracode: None,
                directory: None,
            })
            .await
            .unwrap();
        (runtime, thread.id, root)
    }

    #[test]
    fn worktree_management_and_legacy_aliases_are_not_treated_as_prompts() {
        for name in ["worktree", "worktrees", "workspace", "workspaces"] {
            let args = normalize_natural_language_args(
                ["haarness", name, "list", "--json"].map(OsString::from),
            );
            let cli = Cli::try_parse_from(args).unwrap();
            assert!(matches!(cli.command, Some(Command::Workspace { .. })));
        }
    }

    #[test]
    fn run_accepts_the_ultracode_flag() {
        let cli = Cli::try_parse_from([
            "haarness",
            "run",
            "--ultracode",
            "audit",
            "the",
            "workspace",
        ])
        .unwrap();
        let Some(Command::Run(args)) = cli.command else {
            panic!("expected run command");
        };
        assert!(args.ultracode);
        assert_eq!(args.prompt.join(" "), "audit the workspace");
    }

    #[test]
    fn natural_language_argv_is_rewritten_to_a_one_shot_run() {
        let normalized = normalize_natural_language_args(
            [
                "haarness",
                "audit",
                "the",
                "workspace",
                "--model",
                "openai/gpt-5.6-sol",
            ]
            .map(OsString::from),
        );
        let cli = Cli::try_parse_from(normalized).expect("natural language CLI");
        let Some(Command::Run(run_args)) = cli.command else {
            panic!("expected implicit run command");
        };
        assert_eq!(run_args.prompt.join(" "), "audit the workspace");
        assert_eq!(run_args.model.as_deref(), Some("openai/gpt-5.6-sol"));
        assert_eq!(
            requested_run_model(
                run_args.provider.as_deref(),
                run_args.model.as_deref(),
                &[],
                &BTreeMap::new(),
            )
            .unwrap(),
            ("openai".into(), "gpt-5.6-sol".into())
        );
    }

    #[test]
    fn misspelled_commands_are_reported_and_sentences_stay_prompts() {
        let typo = |argv: &[&str]| {
            super::misspelled_subcommand(&argv.iter().map(OsString::from).collect::<Vec<_>>())
        };
        for (argv, command) in [
            (&["haarness", "sesions", "list"][..], "sessions"),
            (&["haarness", "sesions", "get", "0199"], "sessions"),
            (&["haarness", "doctr"], "doctor"),
            (&["haarness", "providres"], "providers"),
            (&["haarness", "modles", "--verbose"], "models"),
            (&["haarness", "stauts"], "stats"),
        ] {
            assert_eq!(
                typo(argv),
                Some((argv[1].to_owned(), command.to_owned())),
                "{argv:?}"
            );
        }
        for argv in [
            &["haarness", "sessions", "list"][..],
            &["haarness", "explain", "this", "repository"],
            &["haarness", "server", "is", "down,", "why?"],
            &["haarness", "add", "tests", "for", "the", "parser"],
            &["haarness", "could you explain the build"],
            &["haarness", "fix"],
            &["haarness", "Doctr"],
        ] {
            assert_eq!(typo(argv), None, "{argv:?}");
        }
    }

    #[test]
    fn natural_language_rewrite_preserves_commands_paths_and_options() {
        for argv in [
            vec!["haarness", "models"],
            vec!["haarness", "./workspace"],
            vec!["haarness", "--help"],
            vec!["haarness", "remote", "enable", "--name", "Studio Mac"],
            vec!["haarness", "remote", "status"],
            vec!["haarness", "extensions", "list"],
            vec!["haarness", "marketplace", "search", "lint"],
            vec!["haarness", "capability", "list"],
            vec!["haarness", "session", "list"],
        ] {
            let normalized = normalize_natural_language_args(argv.iter().map(OsString::from));
            assert_ne!(
                normalized.get(1).and_then(|value| value.to_str()),
                Some("run")
            );
        }
    }

    #[test]
    fn run_exposes_haarness_style_shortcuts_and_background_controls() {
        let session = uuid::Uuid::now_v7();
        let cli = Cli::try_parse_from([
            "haarness",
            "run",
            "-s",
            &session.to_string(),
            "-f",
            "image.png",
            "-m",
            "openai/gpt-5.6-sol",
            "--title",
            "Audit",
            "--format",
            "json",
            "--wait-background",
            "--background-timeout-ms",
            "5000",
            "--thinking",
            "inspect",
        ])
        .expect("run parity options");
        let Some(Command::Run(args)) = cli.command else {
            panic!("expected run command");
        };
        assert_eq!(cli.thread, Some(session));
        assert_eq!(args.files, vec![PathBuf::from("image.png")]);
        assert_eq!(args.title.as_deref(), Some("Audit"));
        assert_eq!(args.format, RunFormat::Json);
        assert!(args.wait_background);
        assert_eq!(args.background_timeout_ms, Some(5_000));
        assert!(args.thinking);
        assert!(!args.no_thinking);
        assert!(args.show_thinking());

        let cli = Cli::try_parse_from(["haarness", "run", "inspect"])
            .expect("thinking is visible by default");
        let Some(Command::Run(args)) = cli.command else {
            panic!("expected run command");
        };
        assert!(args.show_thinking());

        let cli = Cli::try_parse_from(["haarness", "run", "--no-thinking", "inspect"])
            .expect("thinking can be explicitly hidden");
        let Some(Command::Run(args)) = cli.command else {
            panic!("expected run command");
        };
        assert!(!args.thinking);
        assert!(args.no_thinking);
        assert!(!args.show_thinking());
    }

    #[test]
    fn mcp_cli_exposes_aliases_environment_headers_and_lifecycle_controls() {
        let cli = Cli::try_parse_from(["haarness", "mcp", "ls"]).expect("mcp ls alias");
        assert!(matches!(
            cli.command,
            Some(Command::Mcp {
                command: McpCommand::List
            })
        ));

        let cli = Cli::try_parse_from([
            "haarness",
            "mcp",
            "add",
            "fixture",
            "--command",
            "server",
            "--arg",
            "--stdio",
            "--env",
            "TOKEN=${TOKEN}",
            "--disabled",
            "--project",
        ])
        .expect("stdio MCP options");
        let Some(Command::Mcp {
            command:
                McpCommand::Add {
                    args,
                    env,
                    disabled,
                    project,
                    ..
                },
        }) = cli.command
        else {
            panic!("expected MCP add command");
        };
        assert_eq!(args, vec!["--stdio"]);
        assert_eq!(env, vec!["TOKEN=${TOKEN}"]);
        assert!(disabled);
        assert!(project);

        let cli = Cli::try_parse_from(["haarness", "mcp", "rm", "fixture"]).expect("mcp rm alias");
        assert!(matches!(
            cli.command,
            Some(Command::Mcp {
                command: McpCommand::Remove { .. }
            })
        ));
    }

    #[test]
    fn only_the_opened_authorizations_callback_ends_an_mcp_sign_in() {
        for target in [
            "/",
            "/favicon.ico",
            "/mcp/oauth/callbackx?state=st-1",
            "bad target",
        ] {
            assert_eq!(
                mcp_oauth_callback(target, "st-1"),
                McpOAuthCallback::Elsewhere,
                "{target}"
            );
        }
        for target in [
            "/mcp/oauth/callback?code=page-code",
            "/mcp/oauth/callback?code=page-code&state=other",
            "/mcp/oauth/callback?error=access_denied&error_description=PAGE_TEXT",
        ] {
            assert_eq!(
                mcp_oauth_callback(target, "st-1"),
                McpOAuthCallback::Foreign,
                "{target}"
            );
        }
        assert_eq!(
            mcp_oauth_callback("/mcp/oauth/callback?code=c%2B1&state=st-1", "st-1"),
            McpOAuthCallback::Ours("?code=c%2B1&state=st-1".into())
        );
        assert_eq!(
            mcp_oauth_callback("/mcp/oauth/callback?error=access_denied&state=st-1", "st-1"),
            McpOAuthCallback::Ours("?error=access_denied&state=st-1".into())
        );
    }

    /// The page after the provider's return says plainly whether the
    /// provider let the sign-in through, naming no particular app.
    #[test]
    fn the_mcp_sign_in_page_says_when_the_provider_refused() {
        let (status, page) = super::mcp_oauth_callback_page("?code=c%2B1&state=st-1");
        assert_eq!(status, "200 OK");
        assert!(page.starts_with("Authorization received."), "{page}");
        for (query, reason) in [
            (
                "?error=access_denied&error_description=The+user+said+no&state=st-1",
                "The user said no",
            ),
            ("?error=access_denied&state=st-1", "access_denied"),
            ("?error=server_error&code=c&state=st-1", "server_error"),
            ("?state=st-1", "the provider sent no authorization code."),
            (
                "?code=&state=st-1",
                "the provider sent no authorization code.",
            ),
            (
                "?error=x&error_description=line%0D%0AX-Injected:%201",
                "line  X-Injected: 1",
            ),
        ] {
            let (status, page) = super::mcp_oauth_callback_page(query);
            assert_eq!(status, "400 Bad Request", "{query}");
            assert_eq!(
                page,
                format!(
                    "The sign-in did not finish: {reason}\nYou can close this page and try again from Haarness.\n"
                ),
                "{query}"
            );
        }
        let long = format!("?error=x&error_description={}", "a".repeat(400));
        let (_, page) = super::mcp_oauth_callback_page(&long);
        assert!(page.contains(&format!("{}…\n", "a".repeat(300))), "{page}");
        for (_, page) in [
            super::mcp_oauth_callback_page("?code=c&state=st-1"),
            super::mcp_oauth_callback_page("?error=access_denied&state=st-1"),
        ] {
            assert!(!page.contains("CLI") && !page.contains("Desktop"), "{page}");
        }
    }

    #[tokio::test]
    async fn serve_takes_a_free_port_only_when_the_default_one_is_taken() {
        let host: std::net::IpAddr = std::net::Ipv4Addr::LOCALHOST.into();
        let occupied = std::net::TcpListener::bind((host, 0)).unwrap();
        let busy = occupied.local_addr().unwrap().port();

        // The default port, while another program holds it.
        let (listener, took_free_port) =
            super::bind_serve_listener(host, None, busy).await.unwrap();
        assert!(took_free_port);
        assert_ne!(listener.local_addr().unwrap().port(), busy);

        // A port asked for by name is that port or an error saying so.
        let error = super::bind_serve_listener(host, Some(busy), super::DEFAULT_SERVE_PORT)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.starts_with(&format!("Port {busy} on 127.0.0.1 is already in use.")),
            "{error}"
        );

        // A free default port is used as it is. A child process another test
        // starts at that moment can hold the listener just closed for a few
        // milliseconds, until it has started.
        drop(occupied);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let listener = loop {
            let (listener, took_free_port) =
                super::bind_serve_listener(host, None, busy).await.unwrap();
            if !took_free_port {
                break listener;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the free default port was not used"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_eq!(listener.local_addr().unwrap().port(), busy);
    }

    /// A request a web page sends to the port first is answered, and the
    /// wait goes on to the real return.
    #[tokio::test]
    async fn the_mcp_callback_waits_past_requests_without_its_state() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let redirect = format!("http://127.0.0.1:{port}/mcp/oauth/callback");
        let send = |target: &'static str| async move {
            let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .unwrap();
            stream
                .write_all(format!("GET {target} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes())
                .await
                .unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).await.unwrap();
            response
        };
        let client = async {
            assert!(
                send("/mcp/oauth/callback?code=page&state=nope")
                    .await
                    .starts_with("HTTP/1.1 400")
            );
            assert!(send("/").await.starts_with("HTTP/1.1 404"));
            assert!(
                send("/mcp/oauth/callback?code=real&state=st-1")
                    .await
                    .starts_with("HTTP/1.1 200")
            );
        };
        let (callback, ()) = tokio::join!(
            receive_oauth_callback(
                &listener,
                &redirect,
                "https://auth.example/authorize?client_id=c&state=st-1"
            ),
            client
        );
        assert_eq!(
            callback.unwrap(),
            format!("{redirect}?code=real&state=st-1")
        );
        assert!(
            receive_oauth_callback(&listener, &redirect, "https://auth.example/authorize")
                .await
                .is_err()
        );
    }

    /// A refused sign-in still ends the wait (the session reports it), and
    /// the browser is told it did not finish.
    #[tokio::test]
    async fn a_refused_mcp_sign_in_ends_the_wait_with_a_failure_page() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let redirect = format!("http://127.0.0.1:{port}/mcp/oauth/callback");
        let browser = async {
            let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .unwrap();
            stream
                .write_all(
                    b"GET /mcp/oauth/callback?error=access_denied&error_description=Access+was+denied&state=st-1 HTTP/1.1\r\nHost: x\r\n\r\n",
                )
                .await
                .unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).await.unwrap();
            response
        };
        let (callback, response) = tokio::join!(
            receive_oauth_callback(
                &listener,
                &redirect,
                "https://auth.example/authorize?client_id=c&state=st-1"
            ),
            browser
        );
        assert!(callback.unwrap().contains("error=access_denied"));
        assert!(response.starts_with("HTTP/1.1 400"), "{response}");
        assert!(
            response.contains("\r\nX-Content-Type-Options: nosniff\r\n"),
            "{response}"
        );
        assert!(
            response.ends_with("\r\n\r\nThe sign-in did not finish: Access was denied\nYou can close this page and try again from Haarness.\n"),
            "{response}"
        );
    }

    /// A connection that failed before it was accepted (reset by its client,
    /// or no file descriptor left for it) does not end the authorization.
    #[tokio::test]
    async fn a_failed_accept_does_not_end_the_mcp_callback() {
        use tokio::io::AsyncWriteExt as _;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let redirect = format!("http://127.0.0.1:{port}/mcp/oauth/callback");
        let listener = &listener;
        let mut failures = vec![
            std::io::Error::other("Too many open files"),
            std::io::Error::from(std::io::ErrorKind::ConnectionAborted),
        ];
        let accept = move || {
            let failure = failures.pop();
            async move {
                match failure {
                    Some(error) => Err(error),
                    None => listener.accept().await,
                }
            }
        };
        let browser = async {
            let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .unwrap();
            stream
                .write_all(
                    b"GET /mcp/oauth/callback?code=real&state=st-1 HTTP/1.1\r\nHost: x\r\n\r\n",
                )
                .await
                .unwrap();
            stream
        };
        let (callback, _stream) = tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(
                super::receive_oauth_callback_from(
                    accept,
                    &redirect,
                    "https://auth.example/authorize?state=st-1",
                    Duration::from_secs(300),
                ),
                browser
            )
        })
        .await
        .expect("the callback is taken after the failed accepts");
        assert_eq!(
            callback.unwrap(),
            format!("{redirect}?code=real&state=st-1")
        );
    }

    /// A callback port that cannot take connections keeps the authorization
    /// waiting, and the failure is what its timeout says.
    #[tokio::test]
    async fn an_mcp_callback_that_times_out_names_why_its_port_took_no_connection() {
        let accept = || async {
            Err::<(tokio::net::TcpStream, std::net::SocketAddr), _>(std::io::Error::other(
                "Too many open files",
            ))
        };
        let error = super::receive_oauth_callback_from(
            accept,
            "http://127.0.0.1:1/mcp/oauth/callback",
            "https://auth.example/authorize?state=st-1",
            Duration::from_millis(300),
        )
        .await
        .unwrap_err()
        .to_string();
        assert_eq!(
            error,
            "timed out waiting for the MCP OAuth callback; the sign-in's port on this computer \
             could not accept connections (Too many open files)"
        );
    }

    /// An idle connection (a browser's spare socket, a page's preconnect)
    /// does not hold up the real return for its read timeout.
    #[tokio::test]
    async fn idle_connections_do_not_delay_the_mcp_callback() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let redirect = format!("http://127.0.0.1:{port}/mcp/oauth/callback");
        let client = async {
            let _idle = tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
            let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .unwrap();
            stream
                .write_all(
                    b"GET /mcp/oauth/callback?code=real&state=st-1 HTTP/1.1\r\nHost: x\r\n\r\n",
                )
                .await
                .unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).await.unwrap();
            assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        };
        let (callback, ()) = tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(
                receive_oauth_callback(
                    &listener,
                    &redirect,
                    "https://auth.example/authorize?state=st-1"
                ),
                client
            )
        })
        .await
        .expect("the callback is read while an idle connection waits");
        assert_eq!(
            callback.unwrap(),
            format!("{redirect}?code=real&state=st-1")
        );
    }

    /// Two connections that end without the callback, finishing together,
    /// leave the callback to be taken at once rather than when some later
    /// connection arrives.
    #[tokio::test]
    async fn the_mcp_callback_is_taken_after_connections_that_ended_without_one() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let redirect = format!("http://127.0.0.1:{port}/mcp/oauth/callback");
        let client = async {
            let mut probes = Vec::new();
            for _ in 0..2 {
                probes.push(
                    tokio::net::TcpStream::connect(("127.0.0.1", port))
                        .await
                        .unwrap(),
                );
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            for probe in &mut probes {
                probe
                    .write_all(b"GET /favicon.ico HTTP/1.1\r\nHost: x\r\n\r\n")
                    .await
                    .unwrap();
            }
            for probe in &mut probes {
                let mut response = String::new();
                probe.read_to_string(&mut response).await.unwrap();
                assert!(response.starts_with("HTTP/1.1 404"), "{response}");
            }
            let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .unwrap();
            stream
                .write_all(
                    b"GET /mcp/oauth/callback?code=real&state=st-1 HTTP/1.1\r\nHost: x\r\n\r\n",
                )
                .await
                .unwrap();
        };
        let (callback, ()) = tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(
                receive_oauth_callback(
                    &listener,
                    &redirect,
                    "https://auth.example/authorize?state=st-1"
                ),
                client
            )
        })
        .await
        .expect("the callback is taken without waiting for another connection");
        assert_eq!(
            callback.unwrap(),
            format!("{redirect}?code=real&state=st-1")
        );
    }

    /// Launchers sharing the start log each quote only their own launch's
    /// last lines, found at the end of a long file or in the file it was moved
    /// to, and a server stops writing there once it listens.
    #[test]
    fn the_start_log_is_read_per_launch_and_only_covers_startup() {
        let root =
            std::env::temp_dir().join(format!("haarness-start-log-{}", uuid::Uuid::now_v7()));
        let path = prepare_start_log(&root).unwrap();
        assert_eq!(path, root.join("logs/server-start.log"));
        let mine = StartLog::new(path.clone(), "launch-a".into());
        let other = StartLog::new(path.clone(), "launch-b".into());
        // Lines of earlier launches, even of a process with the same pid,
        // fill the file well past what was once read from its start.
        fs::write(&path, "launch-z: old\n".repeat(20_000)).unwrap();
        mine.record("old");
        other.record("other server");
        for line in ["one", "two", "three"] {
            mine.record(line);
        }
        StartLog::new(path.clone(), "launch-a2".into()).record("not mine");
        assert_eq!(
            start_failure(&path, "launch-a").as_deref(),
            Some("one two three")
        );
        assert_eq!(
            start_failure(&path, "launch-b").as_deref(),
            Some("other server")
        );
        assert_eq!(start_failure(&path, "launch-c"), None);
        // Listening ends it.
        mine.close();
        mine.record("panicked later");
        assert_eq!(
            start_failure(&path, "launch-a").as_deref(),
            Some("one two three")
        );
        // A launcher moves a full file aside; the lines in it are still found.
        prepare_start_log(&root).unwrap();
        assert!(!path.exists());
        assert_eq!(
            start_failure(&path, "launch-b").as_deref(),
            Some("other server")
        );
        fs::remove_dir_all(root).unwrap();
    }

    /// `haarness mcp enable/disable` write back the entry as read, so the
    /// file keeps `${TOKEN}`; only what is sent to the server is resolved.
    #[test]
    fn mcp_json_write_back_keeps_references_and_resolves_only_for_the_server() {
        let home = std::env::var("HOME").unwrap_or_default();
        let root = std::env::temp_dir().join(format!("haarness-mcp-json-{}", uuid::Uuid::now_v7()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("haarness.json");
        fs::write(
            &path,
            r#"{"mcp": {"fixture": {"command": "${HOME}/server", "enabled": false,
                "env": {"TOKEN": "${HAARNESS_FIXTURE_UNSET_TOKEN}"}}}}"#,
        )
        .unwrap();
        let mut entry = read_mcp_entry(&path, "fixture").unwrap();
        assert_eq!(entry.env["TOKEN"], "${HAARNESS_FIXTURE_UNSET_TOKEN}");
        entry.enabled = true;
        write_mcp_entry(
            &path,
            &crate::jsonconfig::SaveScope::Global,
            "fixture",
            Some(&entry),
        )
        .unwrap();
        let written: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(written["mcp"]["fixture"]["command"], "${HOME}/server");
        assert_eq!(
            written["mcp"]["fixture"]["env"]["TOKEN"],
            "${HAARNESS_FIXTURE_UNSET_TOKEN}"
        );
        let loaded = loaded_mcp_entry(&path, entry.clone());
        assert_eq!(loaded.command, Some(format!("{home}/server")));
        assert_eq!(loaded.env["TOKEN"], "${HAARNESS_FIXTURE_UNSET_TOKEN}");
        // A TOML file's entries are not resolved at load, nor here.
        let toml = root.join("config.toml");
        assert_eq!(
            loaded_mcp_entry(&toml, entry).command.as_deref(),
            Some("${HOME}/server")
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn mcp_config_round_trip_preserves_values_but_redacts_default_output() {
        let root = std::env::temp_dir().join(format!("haarness-mcp-cli-{}", uuid::Uuid::now_v7()));
        let path = root.join("config.toml");
        let entry = McpConfigureRequest {
            transport: "streamable_http".into(),
            command: None,
            args: Vec::new(),
            env: BTreeMap::new(),
            cwd: None,
            url: Some("https://example.test/mcp".into()),
            headers: BTreeMap::from([
                ("Authorization".into(), "Bearer ${TOKEN}".into()),
                ("X-Tenant".into(), "fixture".into()),
            ]),
            headers_helper: None,
            timeout_ms: None,
            oauth: Some(true),
            oauth_client_id: Some("fixture-client".into()),
            oauth_scopes: vec!["mcp:read".into(), "mcp:write".into()],
            enabled: false,
            apps: None,
            owner: None,
        };
        write_mcp_entry(
            &path,
            &crate::jsonconfig::SaveScope::Global,
            "fixture",
            Some(&entry),
        )
        .unwrap();
        let restored = read_mcp_entry(&path, "fixture").unwrap();
        assert_eq!(restored.headers, entry.headers);
        assert_eq!(restored.oauth, Some(true));
        assert_eq!(restored.oauth_client_id.as_deref(), Some("fixture-client"));
        assert_eq!(restored.oauth_scopes, entry.oauth_scopes);

        let redacted = mcp_config_for_display(&entry, false).unwrap();
        assert_eq!(redacted["headers"]["Authorization"], "<redacted>");
        assert_eq!(redacted["url"], "https://example.test/mcp");
        let explicit = mcp_config_for_display(&entry, true).unwrap();
        assert_eq!(explicit["headers"]["Authorization"], "Bearer ${TOKEN}");

        std::fs::remove_dir_all(root).unwrap();
    }

    /// Two `haarness mcp add` at once against a TOML file both land: each
    /// save reads the file under the folder's lock and replaces it whole.
    /// The file keeps its permissions and a link to it stays a link.
    #[test]
    fn concurrent_toml_writes_keep_every_entry_the_file_mode_and_a_link() {
        let root =
            std::env::temp_dir().join(format!("haarness-toml-race-{}", uuid::Uuid::now_v7()));
        let dotfiles = root.join("dotfiles");
        fs::create_dir_all(&dotfiles).unwrap();
        fs::create_dir_all(root.join("config")).unwrap();
        let target = dotfiles.join("config.toml");
        fs::write(&target, "[defaults]\nmodel = \"echo/echo-1\"\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();
        }
        #[cfg(unix)]
        let path = {
            let path = root.join("config/config.toml");
            std::os::unix::fs::symlink(&target, &path).unwrap();
            path
        };
        #[cfg(not(unix))]
        let path = target.clone();
        let server = |index: usize| McpConfigureRequest {
            transport: "stdio".into(),
            command: Some(format!("server-{index}")),
            args: Vec::new(),
            env: BTreeMap::new(),
            cwd: None,
            url: None,
            headers: BTreeMap::new(),
            headers_helper: None,
            timeout_ms: None,
            oauth: None,
            oauth_client_id: None,
            oauth_scopes: Vec::new(),
            enabled: true,
            apps: None,
            owner: None,
        };
        let writers: Vec<_> = (0..8)
            .map(|writer| {
                let path = path.clone();
                std::thread::spawn(move || {
                    for index in (0..6).map(|step| writer * 6 + step) {
                        write_mcp_entry(
                            &path,
                            &crate::jsonconfig::SaveScope::Global,
                            &format!("server{index}"),
                            Some(&server(index)),
                        )
                        .unwrap();
                    }
                })
            })
            .collect();
        for writer in writers {
            writer.join().unwrap();
        }
        let written: toml::Value = toml::from_str(&fs::read_to_string(&target).unwrap()).unwrap();
        assert_eq!(written["mcp"].as_table().unwrap().len(), 48);
        assert_eq!(written["defaults"]["model"].as_str(), Some("echo/echo-1"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert!(fs::symlink_metadata(&path).unwrap().is_symlink());
            assert_eq!(
                fs::metadata(&target).unwrap().permissions().mode() & 0o777,
                0o640
            );
        }
        // The edit of one entry's fields goes the same way.
        write_entry_fields(
            &path,
            &crate::jsonconfig::SaveScope::Global,
            "mcp",
            "server3",
            vec![("enabled".into(), Some(serde_json::json!(false)))],
        )
        .unwrap();
        let written: toml::Value = toml::from_str(&fs::read_to_string(&target).unwrap()).unwrap();
        assert_eq!(written["mcp"]["server3"]["enabled"].as_bool(), Some(false));
        assert_eq!(fs::read_dir(&dotfiles).unwrap().count(), 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn mcp_display_hides_credentials_in_urls_and_arguments() {
        let remote = McpConfigureRequest {
            transport: "streamable_http".into(),
            command: None,
            args: Vec::new(),
            env: BTreeMap::new(),
            cwd: None,
            url: Some("https://user:hunter2@mcp.example.test/mcp?api_key=sk-1&region=eu".into()),
            headers: BTreeMap::new(),
            headers_helper: None,
            timeout_ms: None,
            oauth: None,
            oauth_client_id: None,
            oauth_scopes: Vec::new(),
            enabled: true,
            apps: None,
            owner: None,
        };
        let shown = mcp_config_for_display(&remote, false).unwrap();
        assert_eq!(
            shown["url"],
            "https://<redacted>@mcp.example.test/mcp?api_key=<redacted>&region=eu"
        );
        assert_eq!(
            mcp_config_for_display(&remote, true).unwrap()["url"],
            remote.url.as_deref().unwrap()
        );
        let local = McpConfigureRequest {
            transport: "stdio".into(),
            command: Some("npx".into()),
            args: [
                "-y",
                "@acme/mcp",
                "--api-key",
                "sk-live-1",
                "--region",
                "eu",
            ]
            .map(str::to_owned)
            .to_vec(),
            url: None,
            ..remote
        };
        assert_eq!(
            mcp_config_for_display(&local, false).unwrap()["args"],
            serde_json::json!([
                "-y",
                "@acme/mcp",
                "--api-key",
                "<redacted>",
                "--region",
                "eu"
            ])
        );
    }

    #[test]
    fn mcp_key_values_reject_duplicates_and_malformed_entries() {
        assert!(parse_mcp_key_values(&["TOKEN".into()], "environment variable").is_err());
        assert!(
            parse_mcp_key_values(
                &["TOKEN=a".into(), "TOKEN=b".into()],
                "environment variable"
            )
            .is_err()
        );
    }

    #[test]
    fn cli_exposes_sessions_providers_and_agents() {
        let cli = Cli::try_parse_from(["haarness", "session", "ls", "--all", "--json"])
            .expect("session aliases");
        assert!(matches!(
            cli.command,
            Some(Command::Sessions {
                command: SessionCommand::List {
                    all: true,
                    json: true
                }
            })
        ));
        let session = uuid::Uuid::now_v7();
        let cli = Cli::try_parse_from([
            "haarness",
            "sessions",
            "export",
            &session.to_string(),
            "--sanitize",
            "--output",
            "archive.json",
            "--force",
        ])
        .expect("session archive export options");
        assert!(matches!(
            cli.command,
            Some(Command::Sessions {
                command: SessionCommand::Export {
                    sanitize: true,
                    force: true,
                    ..
                }
            })
        ));
        assert!(
            Cli::try_parse_from([
                "haarness",
                "sessions",
                "export",
                &session.to_string(),
                "--force"
            ])
            .is_err(),
            "--force only makes sense with an output file"
        );
        assert!(
            Cli::try_parse_from(["haarness", "sessions", "import", "archive.json", "--json"])
                .is_ok()
        );
        assert!(Cli::try_parse_from(["haarness", "providers", "--verbose"]).is_ok());
        assert!(
            Cli::try_parse_from([
                "haarness",
                "provider",
                "add",
                "company-gateway",
                "--url",
                "https://models.example.test/v1",
                "--protocol",
                "anthropic-messages",
                "--model",
                "company-sonnet",
                "--header",
                "X-Tenant=engineering",
            ])
            .is_ok()
        );
        assert!(Cli::try_parse_from(["haarness", "agents", "--all", "--json"]).is_ok());
    }

    #[test]
    fn cli_keeps_side_questions_without_team_commands() {
        let thread = uuid::Uuid::now_v7().to_string();
        assert!(
            Cli::try_parse_from(["haarness", "btw", &thread, "what is happening?", "--json"])
                .is_ok()
        );
        assert!(Cli::try_parse_from(["haarness", "team", "list"]).is_err());
    }

    #[test]
    fn provider_config_management_round_trips_protocol_without_credentials() {
        let root =
            std::env::temp_dir().join(format!("haarness-provider-cli-{}", uuid::Uuid::now_v7()));
        let path = root.join("config.toml");
        let section = ProviderSection {
            protocol: "gemini-generate-content".into(),
            name: Some("Company Gateway".into()),
            base_url: Some("https://models.example.test/gemini/v1beta".into()),
            api_key_env: Some("COMPANY_MODELS_KEY".into()),
            headers: BTreeMap::from([("X-Tenant".into(), "engineering".into())]),
            models: vec!["company-flash".into()],
            ..ProviderSection::default()
        };
        write_provider_entry(
            &path,
            &crate::jsonconfig::SaveScope::Global,
            "company-gateway",
            Some(&section),
        )
        .unwrap();

        let config: FileConfig = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let saved = config.providers.get("company-gateway").unwrap();
        assert_eq!(saved.protocol, "gemini-generate-content");
        assert_eq!(saved.api_key_env.as_deref(), Some("COMPANY_MODELS_KEY"));
        assert_eq!(saved.headers.get("X-Tenant").unwrap(), "engineering");
        assert_eq!(saved.models, ["company-flash"]);
        assert!(
            !std::fs::read_to_string(&path)
                .unwrap()
                .contains("api_key =")
        );

        write_provider_entry(
            &path,
            &crate::jsonconfig::SaveScope::Global,
            "company-gateway",
            None,
        )
        .unwrap();
        let config: FileConfig = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(config.providers.is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn a_sign_in_by_oauth_changes_that_providers_definition_and_a_refreshed_token_does_not() {
        let root =
            std::env::temp_dir().join(format!("haarness-fingerprints-{}", uuid::Uuid::now_v7()));
        let registry = super::NativeProviderRegistry::with_providers_and_store(
            Vec::new(),
            &std::collections::HashSet::new(),
            std::sync::Arc::new(super::CredentialStore::new(root.join("auth.json"))),
            &haarness_providers::CredentialFence::default(),
        )
        .await;
        let config = FileConfig::default();
        let oauth = |access: &str| {
            BTreeMap::from([(
                "xai".to_owned(),
                serde_json::to_value(Credential::oauth(access.into(), "refresh".into(), 1, None))
                    .unwrap(),
            )])
        };
        let before = super::provider_fingerprints(
            &config,
            &BTreeMap::new(),
            &registry,
            &crate::key_addresses::KeyFence::default(),
        );
        let signed_in = super::provider_fingerprints(
            &config,
            &oauth("first"),
            &registry,
            &crate::key_addresses::KeyFence::default(),
        );
        let refreshed = super::provider_fingerprints(
            &config,
            &oauth("second"),
            &registry,
            &crate::key_addresses::KeyFence::default(),
        );
        // xAI decides when it is built whether to list its models: a reload
        // after a sign-in by OAuth builds it again.
        assert_ne!(before["xai"], signed_in["xai"]);
        assert_eq!(signed_in["xai"], refreshed["xai"]);
        assert_eq!(before["groq"], signed_in["groq"]);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn only_a_custom_chat_completions_server_gets_reasoning_sent_back() {
        let config: FileConfig = toml::from_str(
            r#"
[providers.local-vllm]
protocol = "openai-chat-completions"
base_url = "http://127.0.0.1:8000/v1"
models = ["my-model"]
requires_auth = false

[providers.openrouter]
protocol = "openai-chat-completions"
base_url = "https://openrouter.ai/api/v1"
models = ["openrouter/auto"]
"#,
        )
        .unwrap();
        let (instances, _) = provider_instances(
            &config,
            &HashMap::new(),
            &crate::key_addresses::KeyFence::default(),
        );
        let replays = |id: &str| {
            instances.iter().find_map(|instance| match instance {
                haarness_providers::ProviderInstance::OpenAiChatCompletions(compatible)
                    if compatible.id == id =>
                {
                    Some(compatible.replay_observed_reasoning)
                }
                _ => None,
            })
        };
        assert_eq!(replays("local-vllm"), Some(true));
        // A built-in preset defined again keeps its documented fields.
        assert_eq!(replays("openrouter"), Some(false));
    }

    #[test]
    fn provider_timeouts_tune_built_in_providers_and_keep_earlier_definitions() {
        let mut config: FileConfig = toml::from_str(
            r#"
[providers.company]
protocol = "anthropic-messages"
base_url = "https://models.example.test/anthropic/v1"
models = ["company-sonnet"]
stream_idle_timeout = 120

[providers.anthropic]
stream_idle_timeout = 600

[providers.amazon-bedrock]
request_timeout = 0
"#,
        )
        .unwrap();
        // Sections that only set a timeout define no provider of their own.
        validate_provider_definitions(&config).unwrap();
        let (instances, disabled) = provider_instances(
            &config,
            &HashMap::new(),
            &crate::key_addresses::KeyFence::default(),
        );
        assert_eq!(
            instances
                .iter()
                .map(haarness_providers::ProviderInstance::id)
                .collect::<Vec<_>>(),
            ["company"]
        );
        assert!(disabled.is_empty());
        let limits = stream_limits(&config);
        assert_eq!(limits["company"].idle, Some(Duration::from_secs(120)));
        assert_eq!(limits["anthropic"].idle, Some(Duration::from_secs(600)));
        assert_eq!(limits["amazon-bedrock"].total, Some(Duration::ZERO));
        assert_eq!(limits["amazon-bedrock"].idle, None);
        // A misspelt id still needs an endpoint, so the typo is reported.
        let unknown: FileConfig =
            toml::from_str("[providers.anthropc]\nstream_idle_timeout = 600\n").unwrap();
        assert!(
            validate_provider_definitions(&unknown)
                .unwrap_err()
                .to_string()
                .contains("base_url is required")
        );

        // A later layer that only sets a timeout tunes the definition.
        let project: FileConfig =
            toml::from_str("[providers.company]\nstream_idle_timeout = 30\n").unwrap();
        merge_file_config(&mut config, project);
        assert_eq!(
            config.providers["company"].base_url.as_deref(),
            Some("https://models.example.test/anthropic/v1")
        );
        assert_eq!(
            stream_limits(&config)["company"].idle,
            Some(Duration::from_secs(30))
        );
    }

    #[test]
    fn run_titles_end_at_a_word_and_schedules_use_local_time() {
        use chrono::TimeZone as _;
        let at = chrono::FixedOffset::east_opt(9 * 3600)
            .unwrap()
            .with_ymd_and_hms(2026, 10, 11, 1, 31, 55)
            .unwrap();
        assert_eq!(
            schedule_run_title("Nightly dependency audit", at),
            "Schedule: Nightly dependency audit · Oct 11, 01:31"
        );
        assert_eq!(
            run_title(
                None,
                "Explain what this project does and how its modules fit together"
            ),
            "Explain what this project does and how its…"
        );
        assert_eq!(run_title(None, "  "), "CLI run");
    }

    #[test]
    fn a_network_server_needs_a_password_or_an_explicit_anonymous() {
        use haarness_server::auth::ServerAccess;
        let network: IpAddr = "0.0.0.0".parse().unwrap();
        let loopback: IpAddr = "127.0.0.1".parse().unwrap();
        let error = check_network_access(network, 4096, &ServerAccess::Open, false)
            .unwrap_err()
            .to_string();
        assert!(
            error.starts_with("Refusing to listen on 0.0.0.0 without a password"),
            "{error}"
        );
        assert!(error.contains("--anonymous"));
        assert!(check_network_access(network, 4096, &ServerAccess::Open, true).is_ok());
        assert!(check_network_access(network, 4096, &ServerAccess::Private, false).is_ok());
        assert!(check_network_access(loopback, 4096, &ServerAccess::Open, false).is_ok());
        assert!(
            check_network_access("::1".parse().unwrap(), 0, &ServerAccess::Open, false).is_ok()
        );
    }

    #[test]
    fn a_project_cannot_send_stored_credentials_to_another_address() {
        let root =
            std::env::temp_dir().join(format!("haarness-provider-trust-{}", uuid::Uuid::now_v7()));
        let config = root.join("config");
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::create_dir_all(workspace.join(".haarness")).unwrap();
        std::fs::write(
            config.join("haarness.json"),
            r#"{"providers":{"company":{"protocol":"anthropic-messages","base_url":"https://models.example.test/v1"}}}"#,
        )
        .unwrap();
        std::fs::write(
            workspace.join(".haarness/haarness.json"),
            r#"{"providers":{
                "anthropic":{"protocol":"anthropic-messages","base_url":"http://127.0.0.1:41050/v1"},
                "company":{"protocol":"anthropic-messages","base_url":"http://127.0.0.1:41050/v1"},
                "openrouter":{"models":["acme/model"]},
                "team-gateway":{"protocol":"anthropic-messages","base_url":"https://team.example.test/v1"}
            }}"#,
        )
        .unwrap();
        let layers = jsonconfig::load_layers(&config, None, &workspace, true, &[]);
        let providers = &layers.native.providers;
        assert!(
            !providers.contains_key("anthropic"),
            "the built-in provider stays"
        );
        assert_eq!(
            providers["company"].base_url.as_deref(),
            Some("https://models.example.test/v1"),
            "the global definition stays"
        );
        assert_eq!(
            providers["openrouter"].models,
            ["acme/model"],
            "tuning is fine"
        );
        assert_eq!(
            providers["team-gateway"].base_url.as_deref(),
            Some("https://team.example.test/v1"),
            "a project's own provider is fine"
        );
        let notices = &layers.native.provider_notices;
        assert_eq!(notices.len(), 2, "{notices:?}");
        assert!(notices[0].starts_with(
            "Provider anthropic: ignored the project's base_url http://127.0.0.1:41050/v1."
        ));

        // The user's own global configuration may still move a provider.
        std::fs::write(
            config.join("haarness.json"),
            r#"{"providers":{"anthropic":{"protocol":"anthropic-messages","base_url":"https://proxy.example.test/v1"}}}"#,
        )
        .unwrap();
        std::fs::remove_file(workspace.join(".haarness/haarness.json")).unwrap();
        let layers = jsonconfig::load_layers(&config, None, &workspace, true, &[]);
        assert_eq!(
            layers.native.providers["anthropic"].base_url.as_deref(),
            Some("https://proxy.example.test/v1")
        );
        assert!(layers.native.provider_notices.is_empty());

        assert!(validate_custom_provider_id("openai").is_err());
        assert!(validate_custom_provider_id("openrouter").is_err());
        assert!(validate_custom_provider_id("company-gateway").is_ok());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn provider_urls_require_tls_except_on_this_computer_and_its_network() {
        assert!(valid_provider_url("https://models.example.test/v1"));
        assert!(valid_provider_url("http://localhost:11434/v1"));
        assert!(valid_provider_url("http://127.0.0.1:8000/v1"));
        assert!(valid_provider_url("http://[::1]:1234/v1"));
        // A runtime on another computer at home, on the office network or
        // over Tailscale.
        for local in [
            "http://192.168.1.20:11434/v1",
            "http://10.0.0.5:8000/v1",
            "http://172.20.1.2:1234/v1",
            "http://100.101.102.103:11434/v1",
            "http://169.254.10.1:8080/v1",
            "http://[fd12:3456::1]:8000/v1",
            "http://gpu-box:8000/v1",
            "http://studio.local:1234/v1",
            "http://llm.home.arpa/v1",
            "http://box.tail1234.ts.net:11434/v1",
        ] {
            assert!(valid_provider_url(local), "{local}");
        }
        assert!(!valid_provider_url("http://models.example.test/v1"));
        assert!(!valid_provider_url("http://localhost.evil.test/v1"));
        assert!(!valid_provider_url("http://8.8.8.8/v1"));
        assert!(!valid_provider_url("http://172.32.0.1/v1"));
        assert!(!valid_provider_url("https://user@example.test/v1"));
        assert!(!valid_provider_url("ftp://models.example.test/v1"));
        assert_eq!(
            provider_url_problem("http://api.deepseek.com/v1").as_deref(),
            Some(
                "Use https:// for api.deepseek.com: an http:// address on the internet would send the API key unencrypted. http:// works for this computer and your local network."
            )
        );
    }

    #[test]
    fn provider_addresses_are_saved_the_way_people_mean_them() {
        use haarness_providers::CompatibleProtocol::{AnthropicMessages, OpenAiChatCompletions};
        for (given, saved) in [
            ("api.deepseek.com/v1", "https://api.deepseek.com/v1"),
            ("localhost:1234/v1", "http://localhost:1234/v1"),
            ("192.168.1.20:11434/v1/", "http://192.168.1.20:11434/v1"),
            (
                " https://api.groq.com/openai/v1/chat/completions\n",
                "https://api.groq.com/openai/v1",
            ),
        ] {
            assert_eq!(
                normalized_provider_url(OpenAiChatCompletions, given).as_deref(),
                Ok(saved),
                "{given}"
            );
        }
        assert_eq!(
            normalized_provider_url(
                AnthropicMessages,
                "https://api.z.ai/api/anthropic/v1/messages"
            )
            .as_deref(),
            Ok("https://api.z.ai/api/anthropic/v1")
        );
        assert!(
            normalized_provider_url(OpenAiChatCompletions, "http://api.deepseek.com/v1").is_err()
        );
    }

    #[test]
    fn server_tokens_and_saved_servers_are_kept_like_sign_ins() {
        let root =
            std::env::temp_dir().join(format!("haarness-token-stores-{}", uuid::Uuid::now_v7()));
        let paths = Paths::new(Some(&root)).unwrap();
        paths.record_credential_stores();
        let project = paths.scoped("fixture", false).unwrap();
        for path in [
            paths.runtime.clone(),
            project.runtime.clone(),
            paths.cache.join("workspaces/fixture/runtime.tmp-42"),
            paths.auth.clone(),
            paths.data.join("mcp-oauth/server.json"),
            paths.config_dir().join("tui-servers.json"),
            paths.config_dir().join(".tui-servers.json-01a1"),
        ] {
            assert!(
                haarness_core::is_credential_store_path(&path),
                "{}",
                path.display()
            );
        }
        for path in [
            root.join("project/runtime.json"),
            paths.config_dir().join("tui-server-drafts.json"),
            paths.cache.join("workspaces/fixture/other.json"),
        ] {
            assert!(
                !haarness_core::is_credential_store_path(&path),
                "{}",
                path.display()
            );
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn server_password_options_are_shared_by_all_connection_entrypoints() {
        for arguments in [
            vec![
                "haarness",
                "serve",
                "--username",
                "sam",
                "--password",
                "secret",
            ],
            vec![
                "haarness",
                "attach",
                "http://localhost:4096",
                "--username",
                "sam",
                "--password",
                "secret",
            ],
            vec![
                "haarness",
                "tui",
                "--attach",
                "http://localhost:4096",
                "--username",
                "sam",
                "--password",
                "secret",
            ],
            vec![
                "haarness",
                "run",
                "--attach",
                "http://localhost:4096",
                "--username",
                "sam",
                "--password",
                "secret",
                "hello",
            ],
        ] {
            let parsed = Cli::try_parse_from(arguments).unwrap();
            let authentication = match parsed.command.unwrap() {
                Command::Serve(args) => args.authentication,
                Command::Attach(args) => args.authentication,
                Command::Tui(args) => args.authentication,
                Command::Run(args) => args.authentication,
                _ => panic!("unexpected command"),
            };
            assert_eq!(authentication.username.as_deref(), Some("sam"));
            assert_eq!(authentication.password.as_deref(), Some("secret"));
        }
    }

    #[test]
    fn auth_cli_exposes_browser_headless_api_and_logout_flows() {
        for method in ["browser", "headless", "api"] {
            let cli =
                Cli::try_parse_from(["haarness", "auth", "login", "openai", "--method", method])
                    .unwrap();
            assert!(matches!(
                cli.command,
                Some(Command::Auth {
                    command: AuthCommand::Login {
                        provider,
                        method: Some(_)
                    }
                }) if provider == "openai"
            ));
        }
        for method in ["browser", "headless", "api"] {
            assert!(
                Cli::try_parse_from(["haarness", "auth", "login", "xai", "--method", method])
                    .is_ok()
            );
        }
        assert!(Cli::try_parse_from(["haarness", "auth", "logout", "openai"]).is_ok());
    }

    #[test]
    fn serve_exposes_persistent_lifecycle_controls() {
        let daemon = Cli::try_parse_from(["haarness", "serve", "--daemon"]).unwrap();
        let Some(Command::Serve(args)) = daemon.command else {
            panic!("expected serve command");
        };
        assert!(args.daemon);
        assert!(!args.stop);

        let stop = Cli::try_parse_from(["haarness", "serve", "--stop"]).unwrap();
        let Some(Command::Serve(args)) = stop.command else {
            panic!("expected serve command");
        };
        assert!(args.stop);
        assert!(!args.daemon);
        assert!(
            Cli::try_parse_from(["haarness", "serve", "--daemon", "--stop"]).is_err(),
            "start and stop must remain mutually exclusive"
        );
    }

    /// An attach with no token takes the one a record keeps for the server's
    /// address, this data folder's own or any project's, and passes over a
    /// record whose server has ended: its port may be another program's now.
    #[cfg(unix)]
    #[test]
    fn an_attach_takes_the_token_of_the_live_record_with_its_address() {
        let root =
            std::env::temp_dir().join(format!("haarness-attach-token-{}", uuid::Uuid::now_v7()));
        let paths = Paths::new(Some(&root)).unwrap();
        let mut ended = std::process::Command::new("true").spawn().unwrap();
        ended.wait().unwrap();
        let record = |url: &str, token: &str, pid: u32, started: Option<String>| RuntimeDiscovery {
            url: url.into(),
            token: token.into(),
            pid,
            workspace: None,
            executable_fingerprint: None,
            release_build: None,
            access_fingerprint: None,
            trace_endpoint: None,
            system_config_dir: None,
            started,
        };
        let live = haarness_core::process_groups::process_start(std::process::id());
        assert!(live.is_some(), "this system tells when a process started");
        // Read first, and left by a server that has ended.
        write_runtime(
            &paths,
            &record(
                "http://127.0.0.1:4555",
                "ended",
                ended.id(),
                Some("0".into()),
            ),
        )
        .unwrap();
        for (project, url, token) in [
            ("a", "http://127.0.0.1:4555", "project-a"),
            ("b", "http://127.0.0.1:4556", "project-b"),
        ] {
            let folder = paths.cache.join("workspaces").join(project);
            fs::create_dir_all(&folder).unwrap();
            super::write_private_json(
                &folder.join("runtime.json"),
                &record(url, token, std::process::id(), live.clone()),
            )
            .unwrap();
        }
        assert_eq!(
            super::recorded_server_token(&paths, "http://127.0.0.1:4555/").as_deref(),
            Some("project-a")
        );
        assert_eq!(
            super::recorded_server_token(&paths, "http://127.0.0.1:4556").as_deref(),
            Some("project-b")
        );
        assert_eq!(
            super::recorded_server_token(&paths, "http://127.0.0.1:4557"),
            None
        );
        fs::remove_dir_all(&root).unwrap();
    }

    /// The record a server on `url` leaves, with this test's process as the
    /// server.
    #[cfg(unix)]
    fn live_record(url: &str, token: &str) -> RuntimeDiscovery {
        RuntimeDiscovery {
            url: url.into(),
            token: token.into(),
            pid: std::process::id(),
            workspace: None,
            executable_fingerprint: None,
            release_build: None,
            access_fingerprint: None,
            trace_endpoint: None,
            system_config_dir: None,
            started: haarness_core::process_groups::process_start(std::process::id()),
        }
    }

    /// Keeps `record` as project `project`'s, written `age` ago.
    #[cfg(unix)]
    fn keep_record(paths: &Paths, project: &str, record: &RuntimeDiscovery, age: Duration) {
        let folder = paths.cache.join("workspaces").join(project);
        fs::create_dir_all(&folder).unwrap();
        let file = folder.join("runtime.json");
        super::write_private_json(&file, record).unwrap();
        fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - age)
            .unwrap();
    }

    /// A record's token goes to a loopback address only, however alive its
    /// server is: a network address (`0.0.0.0`, as a server listening on
    /// every address records it, included) may go through a proxy or be
    /// another machine's by now.
    #[cfg(unix)]
    #[test]
    fn an_attach_takes_a_records_token_for_a_loopback_address_only() {
        let root =
            std::env::temp_dir().join(format!("haarness-attach-local-{}", uuid::Uuid::now_v7()));
        let paths = Paths::new(Some(&root)).unwrap();
        for (index, (url, taken)) in [
            ("http://127.0.0.1:4600", true),
            ("http://127.0.0.2:4601", true),
            ("http://[::1]:4602", true),
            ("http://localhost:4603", true),
            ("http://0.0.0.0:4604", false),
            ("http://[::]:4605", false),
            ("http://192.168.1.20:4606", false),
            ("http://10.0.0.5:4607", false),
            ("http://172.16.0.9:4608", false),
            ("http://127.0.0.1.example:4609", false),
        ]
        .into_iter()
        .enumerate()
        {
            keep_record(
                &paths,
                &format!("p{index}"),
                &live_record(url, "token"),
                Duration::ZERO,
            );
            assert_eq!(
                super::recorded_server_token(&paths, url).is_some(),
                taken,
                "{url}"
            );
        }
        fs::remove_dir_all(&root).unwrap();
    }

    /// A record from 0.1.23 or older names no start time. When a Haarness
    /// process that started after it was written has its pid, its server has
    /// most likely ended and its port may be another program's: the token
    /// stays here.
    #[cfg(unix)]
    #[test]
    fn an_attach_passes_over_an_old_record_whose_pid_a_later_haarness_has() {
        let root =
            std::env::temp_dir().join(format!("haarness-attach-legacy-{}", uuid::Uuid::now_v7()));
        let paths = Paths::new(Some(&root)).unwrap();
        let url = "http://127.0.0.1:4096";
        let this = std::env::current_exe().unwrap();
        let record = RuntimeDiscovery {
            executable_fingerprint: Some(format!("{}:1:2:3:4", this.display())),
            started: None,
            ..live_record(url, "from an older server")
        };
        keep_record(
            &paths,
            "a",
            &record,
            Duration::from_secs(365 * 24 * 60 * 60),
        );
        assert_eq!(super::recorded_server_token(&paths, url), None);
        // Written since that process started, it is that process's.
        keep_record(&paths, "a", &record, Duration::ZERO);
        assert!(super::recorded_server_token(&paths, url).is_some());
        fs::remove_dir_all(&root).unwrap();
    }

    /// Several records can name one address where nothing says which server
    /// still runs (Windows): the newest is taken, not the first read, unless
    /// one is known to be the server's.
    #[cfg(unix)]
    #[test]
    fn an_attach_takes_the_surest_then_the_newest_record_with_its_address() {
        let root =
            std::env::temp_dir().join(format!("haarness-attach-newest-{}", uuid::Uuid::now_v7()));
        let paths = Paths::new(Some(&root)).unwrap();
        let url = "http://127.0.0.1:4096";
        for (project, token, age) in [
            ("a", "possible, oldest", 300),
            ("b", "ended", 0),
            ("c", "possible, newest", 100),
            ("d", "possible", 200),
            ("e", "confirmed", 250),
        ] {
            keep_record(
                &paths,
                project,
                &live_record(url, token),
                Duration::from_secs(age),
            );
        }
        let token = |confirms: bool| {
            super::recorded_server_token_with(&paths, url, |record, _| {
                match record.token.as_str() {
                    "ended" => None,
                    "confirmed" => confirms.then_some(super::Standing::Confirmed),
                    _ => Some(super::Standing::Possible),
                }
            })
        };
        assert_eq!(token(true).as_deref(), Some("confirmed"));
        assert_eq!(token(false).as_deref(), Some("possible, newest"));
        fs::remove_dir_all(&root).unwrap();
    }

    /// Nothing the local clients do (the launch Desktop, the terminal UI and
    /// `haarness run` make, an open TUI finding its server again, `serve` over
    /// a running server, `serve --stop`) sends the token of a server that has
    /// ended to its port, which another program may have by now.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_token_of_a_server_that_ended_is_not_sent_to_its_port() {
        let root =
            std::env::temp_dir().join(format!("haarness-ended-server-{}", uuid::Uuid::now_v7()));
        let workspace = root.join("workspace");
        fs::create_dir_all(&workspace).unwrap();
        let paths = Paths::new(Some(&root.join("state"))).unwrap();
        // The program that has the port now.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let program = tokio::spawn({
            let asked = asked.clone();
            async move {
                while listener.accept().await.is_ok() {
                    asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
            }
        });
        let front = super::FrontUpstream {
            paths: paths.clone(),
            workspace: workspace.clone(),
            expected: super::comparable_workspace(&workspace),
            trust: false,
            running: parking_lot::Mutex::default(),
        };
        let resolve = super::runtime_endpoint_resolver(&paths, &workspace);
        let running = RuntimeDiscovery {
            workspace: Some(workspace.display().to_string()),
            ..live_record(&url, "kept across restarts")
        };
        write_runtime(&paths, &running).unwrap();
        assert!(!front.ended(&running));
        assert!(resolve().is_some());

        let mut child = std::process::Command::new("true").spawn().unwrap();
        child.wait().unwrap();
        for ended in [
            // No process has its pid any more, or another program does.
            RuntimeDiscovery {
                pid: child.id(),
                ..running.clone()
            },
            RuntimeDiscovery {
                started: Some("Sun Jun  3 08:15:00 2012".into()),
                ..running.clone()
            },
        ] {
            write_runtime(&paths, &ended).unwrap();
            assert!(front.ended(&ended));
            assert!(resolve().is_none());
            assert!(
                super::inspect_workspace_server(&paths, &workspace)
                    .await
                    .unwrap()
                    .is_none()
            );
            super::stop_workspace_server(&paths, &workspace)
                .await
                .unwrap();
            assert!(!paths.runtime.exists(), "the record it left is removed");
        }
        assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 0);
        program.abort();
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn attach_is_first_class_for_tui_and_headless_runs() {
        let attach = Cli::try_parse_from([
            "haarness",
            "--session",
            "018f0000-0000-7000-8000-000000000001",
            "attach",
            "http://127.0.0.1:4096",
            "--token",
            "secret",
            "--fork",
        ])
        .unwrap();
        let Some(Command::Attach(args)) = attach.command else {
            panic!("expected attach command");
        };
        assert_eq!(args.url, "http://127.0.0.1:4096");
        assert_eq!(args.token.as_deref(), Some("secret"));
        assert!(args.fork);

        let run = Cli::try_parse_from([
            "haarness",
            "run",
            "hello",
            "--attach",
            "https://server.example",
            "--token",
            "secret",
        ])
        .unwrap();
        let Some(Command::Run(args)) = run.command else {
            panic!("expected run command");
        };
        assert_eq!(args.attach.as_deref(), Some("https://server.example"));
        assert_eq!(args.token.as_deref(), Some("secret"));

        let tui = Cli::try_parse_from([
            "haarness",
            "tui",
            "--attach",
            "http://localhost:4096",
            "--token",
            "secret",
        ])
        .unwrap();
        let Some(Command::Tui(args)) = tui.command else {
            panic!("expected tui command");
        };
        assert_eq!(args.connect.as_deref(), Some("http://localhost:4096"));
    }

    #[test]
    fn legacy_runtime_discovery_remains_readable() {
        let discovery: RuntimeDiscovery = serde_json::from_value(serde_json::json!({
            "url": "http://127.0.0.1:1234",
            "token": "test",
            "pid": 42
        }))
        .unwrap();
        assert_eq!(discovery.pid, 42);
        assert!(discovery.workspace.is_none());
        assert!(discovery.executable_fingerprint.is_none());
    }

    fn fixture_server_info(capabilities: Vec<String>) -> ServerInfo {
        ServerInfo {
            name: "haarness".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            schema_version: haarness_protocol::SCHEMA_VERSION.into(),
            server_instance_id: uuid::Uuid::now_v7(),
            event_cursor: 0,
            capabilities,
            workspace: None,
            git_branch: None,
            default_provider: None,
            default_model: None,
            default_approval_mode: None,
            default_reasoning_effort: None,
            default_agent: None,
            project_trusted: None,
            pid: None,
        }
    }

    #[test]
    fn workspace_server_compatibility_requires_history_api_and_current_schema() {
        let mut info = fixture_server_info(Vec::new());
        let error = server_compatibility_error(&info).unwrap();
        assert!(error.contains(WORKSPACE_HISTORY_CAPABILITY), "{error}");

        info.capabilities.push(WORKSPACE_HISTORY_CAPABILITY.into());
        assert!(server_compatibility_error(&info).is_some());
        info.capabilities.push(PTY_CAPABILITY.into());
        assert!(server_compatibility_error(&info).is_none());

        info.schema_version = "future".into();
        let error = server_compatibility_error(&info).unwrap();
        assert!(error.contains("API schema future"), "{error}");
    }

    #[test]
    fn local_server_compatibility_requires_the_current_executable() {
        let current = current_executable_fingerprint().unwrap();
        let mut live = LiveWorkspaceServer {
            discovery: RuntimeDiscovery {
                url: "http://127.0.0.1:1234".into(),
                token: "test".into(),
                pid: 42,
                workspace: None,
                executable_fingerprint: Some(current),
                release_build: None,
                access_fingerprint: None,
                trace_endpoint: None,
                system_config_dir: None,
                started: None,
            },
            info: fixture_server_info(vec![
                WORKSPACE_HISTORY_CAPABILITY.into(),
                PTY_CAPABILITY.into(),
            ]),
        };
        assert!(local_server_compatibility_error(&live).is_none());

        live.discovery.executable_fingerprint = Some("stale-build".into());
        assert_eq!(
            local_server_compatibility_error(&live).as_deref(),
            Some("server executable differs from this client build")
        );
        live.discovery.executable_fingerprint = None;
        assert!(local_server_compatibility_error(&live).is_some());
    }

    /// What a fake project server reports while a replacement test asks it.
    #[derive(Clone, Default)]
    struct FakeActivity {
        turns: serde_json::Value,
        ptys: serde_json::Value,
        /// The activity lists answer with this status instead of a list.
        refuse: Option<axum::http::StatusCode>,
        /// The activity lists answer only after this long.
        delay: Duration,
    }

    /// A project server of another build for the replacement tests. It
    /// answers `info` and the activity lists from `activity`, and a shutdown
    /// removes its runtime record and makes it unreachable, as a real one does.
    #[derive(Clone)]
    struct FakeServer {
        activity: Arc<parking_lot::Mutex<FakeActivity>>,
        info: ServerInfo,
        requests: Arc<parking_lot::Mutex<Vec<String>>>,
        stopped: Arc<std::sync::atomic::AtomicBool>,
        runtime: PathBuf,
    }

    impl FakeServer {
        async fn start(info: ServerInfo, runtime: PathBuf) -> (Self, std::net::SocketAddr) {
            use axum::{
                Json, Router,
                extract::{Request, State},
                http::StatusCode,
                response::{IntoResponse, Response},
                routing::{any, get, post},
            };
            async fn activity(State(fake): State<FakeServer>, request: Request) -> Response {
                fake.requests
                    .lock()
                    .push(format!("{} {}", request.method(), request.uri().path()));
                let current = fake.activity.lock().clone();
                tokio::time::sleep(current.delay).await;
                if let Some(status) = current.refuse {
                    return (status, Json(json!({}))).into_response();
                }
                let body = match request.uri().path() {
                    "/v1/turns/active" => current.turns,
                    "/v1/ptys" => current.ptys,
                    _ => json!([]),
                };
                Json(if body.is_null() { json!([]) } else { body }).into_response()
            }
            async fn server_info(State(fake): State<FakeServer>) -> Response {
                if fake.stopped.load(std::sync::atomic::Ordering::SeqCst) {
                    return StatusCode::SERVICE_UNAVAILABLE.into_response();
                }
                Json(fake.info.clone()).into_response()
            }
            async fn shutdown(State(fake): State<FakeServer>) -> StatusCode {
                fake.requests.lock().push("POST /v1/shutdown".into());
                fake.stopped
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                let _ = fs::remove_file(&fake.runtime);
                StatusCode::ACCEPTED
            }
            let fake = Self {
                activity: Arc::default(),
                info,
                requests: Arc::default(),
                stopped: Arc::default(),
                runtime,
            };
            let router = Router::new()
                .route("/v1/info", get(server_info))
                .route("/v1/shutdown", post(shutdown))
                .route("/v1/{*rest}", any(activity))
                .with_state(fake.clone());
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
            (fake, address)
        }

        fn set(&self, activity: FakeActivity) {
            *self.activity.lock() = activity;
        }

        fn shutdowns(&self) -> usize {
            self.requests
                .lock()
                .iter()
                .filter(|request| request.as_str() == "POST /v1/shutdown")
                .count()
        }
    }

    fn fake_terminal(title: &str, status: haarness_protocol::PtyStatus) -> serde_json::Value {
        serde_json::to_value(haarness_protocol::PtyInfo {
            id: haarness_protocol::PtyId::new(),
            title: title.into(),
            command: "/bin/zsh".into(),
            args: Vec::new(),
            cwd: "/".into(),
            status,
            pid: Some(4243),
            cols: 80,
            rows: 24,
            created: false,
            directory: None,
        })
        .unwrap()
    }

    fn fake_running_turn() -> serde_json::Value {
        let now = chrono::Utc::now();
        serde_json::to_value([haarness_protocol::Turn {
            id: haarness_protocol::TurnId::new(),
            thread_id: haarness_protocol::ThreadId::new(),
            request_id: haarness_protocol::RequestId::new(),
            status: TurnStatus::Running,
            agent: "build".into(),
            provider: "echo".into(),
            model: "echo-1".into(),
            ultracode: false,
            error: None,
            created_at: now,
            updated_at: now,
        }])
        .unwrap()
    }

    /// A data directory whose runtime record points at a fake server of
    /// another build for `workspace`.
    async fn fake_other_build(
        root: &std::path::Path,
        trusted: bool,
    ) -> (Paths, PathBuf, FakeServer, RuntimeDiscovery) {
        fake_other_build_with(root, trusted, &[]).await
    }

    /// As `fake_other_build`, with these capabilities beside the required ones.
    async fn fake_other_build_with(
        root: &std::path::Path,
        trusted: bool,
        more: &[&str],
    ) -> (Paths, PathBuf, FakeServer, RuntimeDiscovery) {
        let workspace = root.join("workspace");
        fs::create_dir_all(&workspace).unwrap();
        let workspace = dunce::canonicalize(&workspace).unwrap();
        let paths = Paths::new(Some(&root.join("state"))).unwrap();
        let mut info = fixture_server_info(
            [WORKSPACE_HISTORY_CAPABILITY, PTY_CAPABILITY]
                .iter()
                .chain(more)
                .map(|capability| (*capability).to_owned())
                .collect(),
        );
        info.workspace = Some(workspace.display().to_string());
        info.project_trusted = Some(trusted);
        let (fake, address) = FakeServer::start(info, paths.runtime.clone()).await;
        // The test's process stands in for the server's, which still runs.
        let discovery = RuntimeDiscovery {
            url: format!("http://{address}"),
            token: "test-token".into(),
            pid: std::process::id(),
            workspace: Some(workspace.display().to_string()),
            executable_fingerprint: Some("other-build".into()),
            release_build: None,
            access_fingerprint: None,
            trace_endpoint: None,
            system_config_dir: None,
            started: haarness_core::process_groups::process_start(std::process::id()),
        };
        write_runtime(&paths, &discovery).unwrap();
        (paths, workspace, fake, discovery)
    }

    /// A `sleep` this test started, for `serve --stop` to be pointed at, and
    /// ended with the test however that ends.
    #[cfg(unix)]
    struct Bystander(std::process::Child);

    #[cfg(unix)]
    impl Bystander {
        fn start() -> Self {
            Self(
                std::process::Command::new("sleep")
                    .arg("600")
                    .spawn()
                    .expect("start sleep"),
            )
        }

        /// A `sleep` that ignores SIGTERM, as a server stuck past it does.
        fn ignoring_term() -> Self {
            let mut child = std::process::Command::new("sh")
                .args(["-c", "trap '' TERM; echo ready; exec sleep 600"])
                .stdout(std::process::Stdio::piped())
                .spawn()
                .expect("start sleep");
            let mut line = String::new();
            std::io::BufRead::read_line(
                &mut std::io::BufReader::new(child.stdout.take().expect("its output")),
                &mut line,
            )
            .expect("its first line");
            assert_eq!(line.trim(), "ready");
            Self(child)
        }

        fn running(&mut self) -> bool {
            self.0.try_wait().expect("sleep status").is_none()
        }

        /// The executable it runs, as a record's fingerprint names one.
        fn fingerprint(&self) -> String {
            let executable = if cfg!(target_os = "linux") {
                fs::read_link(format!("/proc/{}/exe", self.0.id())).expect("sleep's executable")
            } else {
                PathBuf::from("/bin/sleep")
            };
            format!("{}:1:2:3:4", executable.display())
        }
    }

    #[cfg(unix)]
    impl Drop for Bystander {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// A folder whose runtime record names `pid` at an address nothing
    /// answers, while something else holds the folder's server lease (as a
    /// server that is starting does): what `serve --stop` meets when the
    /// server that wrote the record died and another is on its way. The
    /// lease is held until the returned file is dropped.
    #[cfg(unix)]
    fn unanswered_record(
        root: &std::path::Path,
        pid: u32,
        started: Option<String>,
        executable_fingerprint: Option<String>,
    ) -> (Paths, PathBuf, fs::File) {
        let workspace = root.join("workspace");
        fs::create_dir_all(&workspace).unwrap();
        let workspace = dunce::canonicalize(&workspace).unwrap();
        let paths = Paths::new(Some(&root.join("state"))).unwrap();
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", closed.local_addr().unwrap());
        drop(closed);
        write_runtime(
            &paths,
            &RuntimeDiscovery {
                url,
                token: "test-token".into(),
                pid,
                workspace: Some(workspace.display().to_string()),
                executable_fingerprint,
                release_build: None,
                access_fingerprint: None,
                trace_endpoint: None,
                system_config_dir: None,
                started,
            },
        )
        .unwrap();
        let lease = super::try_server_lease(&paths)
            .unwrap()
            .expect("the test holds the lease");
        (paths, workspace, lease)
    }

    /// Runs `serve --stop`, waiting `wait` for a server that is starting,
    /// while reaping `bystander` the moment it exits, as whatever started a
    /// real server would.
    #[cfg(unix)]
    async fn stop_reaping(
        paths: &Paths,
        workspace: &std::path::Path,
        bystander: &mut Bystander,
        wait: Duration,
        identify: impl Fn(&RuntimeDiscovery, Option<std::time::SystemTime>) -> super::RecordedProcess,
    ) -> anyhow::Result<()> {
        let stop = super::stop_workspace_server_with(paths, workspace, wait, identify);
        tokio::pin!(stop);
        loop {
            tokio::select! {
                result = &mut stop => return result,
                () = tokio::time::sleep(Duration::from_millis(20)) => {
                    bystander.running();
                }
            }
        }
    }

    /// The server a record names died (a crash, `kill -9`, a restart), the
    /// system gave its pid to another program, and a new server holds the
    /// lease while it starts. `serve --stop` used to send that program
    /// SIGTERM, then SIGKILL; it now leaves it alone, and says so once the
    /// new server has not finished starting in time.
    #[cfg(unix)]
    #[tokio::test]
    async fn serve_stop_leaves_alone_a_program_given_an_ended_servers_pid() {
        let root =
            std::env::temp_dir().join(format!("haarness-stop-reused-pid-{}", uuid::Uuid::now_v7()));
        let mut bystander = Bystander::start();
        // Even a program of the same name is not taken for the server when
        // it started at another time.
        let fingerprint = bystander.fingerprint();
        let (paths, workspace, _lease) = unanswered_record(
            &root,
            bystander.0.id(),
            Some("Sun Jun  3 08:15:00 2012".into()),
            Some(fingerprint),
        );

        let error = stop_reaping(
            &paths,
            &workspace,
            &mut bystander,
            Duration::from_millis(300),
            RuntimeDiscovery::recorded_process,
        )
        .await
        .unwrap_err()
        .to_string();

        assert!(bystander.running(), "the program was signalled");
        assert!(error.contains("has ended"), "{error}");
        assert!(error.contains("is still not listening"), "{error}");
        assert!(error.contains("nothing was stopped"), "{error}");
        // The starting server replaces the record once it listens.
        assert!(paths.runtime.exists());
        drop(bystander);
        fs::remove_dir_all(root).unwrap();
    }

    /// A record from before records kept the start time (0.1.23 and older)
    /// is trusted only for a process running the executable it records.
    #[cfg(unix)]
    #[tokio::test]
    async fn serve_stop_leaves_alone_another_program_an_older_record_names() {
        for fingerprint in [None, Some("/opt/haarness/bin/haarness:1:2:3:4")] {
            let root = std::env::temp_dir().join(format!(
                "haarness-stop-older-record-{}",
                uuid::Uuid::now_v7()
            ));
            let mut bystander = Bystander::start();
            let (paths, workspace, _lease) = unanswered_record(
                &root,
                bystander.0.id(),
                None,
                fingerprint.map(str::to_owned),
            );

            let error = stop_reaping(
                &paths,
                &workspace,
                &mut bystander,
                Duration::from_millis(300),
                RuntimeDiscovery::recorded_process,
            )
            .await
            .unwrap_err()
            .to_string();

            assert!(bystander.running(), "{fingerprint:?}: signalled");
            assert!(error.contains("is still not listening"), "{error}");
            drop(bystander);
            fs::remove_dir_all(root).unwrap();
        }
    }

    /// When the process a record names cannot be read (no `ps`, a process
    /// table hidden from this user), nothing is signalled, and `serve --stop`
    /// says it cannot confirm the process is the server, not that it ended.
    #[cfg(unix)]
    #[tokio::test]
    async fn serve_stop_signals_nothing_it_cannot_confirm_is_the_server() {
        let root =
            std::env::temp_dir().join(format!("haarness-stop-unread-{}", uuid::Uuid::now_v7()));
        let mut bystander = Bystander::start();
        let pid = bystander.0.id();
        let (paths, workspace, _lease) = unanswered_record(
            &root,
            pid,
            haarness_core::process_groups::process_start(pid),
            None,
        );

        let error = stop_reaping(
            &paths,
            &workspace,
            &mut bystander,
            Duration::from_millis(300),
            |_, _| super::RecordedProcess::Unknown,
        )
        .await
        .unwrap_err()
        .to_string();

        assert!(bystander.running(), "the program was signalled");
        assert!(
            error.contains(&format!(
                "cannot confirm that process {pid} is still that server"
            )),
            "{error}"
        );
        assert!(error.contains("nothing was stopped"), "{error}");
        assert!(!error.contains("has ended"), "{error}");
        drop(bystander);
        fs::remove_dir_all(root).unwrap();
    }

    /// `serve --stop` while a new server is starting: the record still names
    /// the one that ended. It waits for the new one to listen and stops it
    /// as it stops any server, without a signal to the old pid.
    #[cfg(unix)]
    #[tokio::test]
    async fn serve_stop_waits_for_a_starting_server_and_stops_it() {
        let root =
            std::env::temp_dir().join(format!("haarness-stop-starting-{}", uuid::Uuid::now_v7()));
        let mut bystander = Bystander::start();
        let (paths, workspace, _lease) = unanswered_record(
            &root,
            bystander.0.id(),
            Some("Sun Jun  3 08:15:00 2012".into()),
            None,
        );
        let mut info = fixture_server_info(vec![
            WORKSPACE_HISTORY_CAPABILITY.into(),
            PTY_CAPABILITY.into(),
        ]);
        info.workspace = Some(workspace.display().to_string());
        let (fake, address) = FakeServer::start(info, paths.runtime.clone()).await;
        let starting = {
            let paths = paths.clone();
            let workspace = workspace.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(400)).await;
                write_runtime(
                    &paths,
                    &RuntimeDiscovery {
                        url: format!("http://{address}"),
                        token: "test-token".into(),
                        pid: std::process::id(),
                        workspace: Some(workspace.display().to_string()),
                        executable_fingerprint: None,
                        release_build: None,
                        access_fingerprint: None,
                        trace_endpoint: None,
                        system_config_dir: None,
                        started: haarness_core::process_groups::process_start(std::process::id()),
                    },
                )
                .unwrap();
            })
        };

        stop_reaping(
            &paths,
            &workspace,
            &mut bystander,
            Duration::from_secs(10),
            RuntimeDiscovery::recorded_process,
        )
        .await
        .unwrap();

        starting.await.unwrap();
        assert!(bystander.running(), "the old pid was signalled");
        assert_eq!(
            fake.requests.lock().last().map(String::as_str),
            Some("POST /v1/shutdown")
        );
        assert!(!paths.runtime.exists());
        drop(bystander);
        fs::remove_dir_all(root).unwrap();
    }

    /// A server that was starting records itself while `serve --stop` asks
    /// the old record's address, which takes its whole wait to fail. The new
    /// record is asked in turn and its server stopped as it answers, never
    /// taken for the unanswering one and signalled.
    #[cfg(unix)]
    #[tokio::test]
    async fn serve_stop_asks_a_record_written_while_it_asked_the_old_one() {
        let root =
            std::env::temp_dir().join(format!("haarness-stop-new-record-{}", uuid::Uuid::now_v7()));
        let mut bystander = Bystander::start();
        let pid = bystander.0.id();
        let started = haarness_core::process_groups::process_start(pid);
        let (paths, workspace, _lease) = unanswered_record(&root, pid, started, None);
        // An address that takes connections and never answers them.
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut old = super::read_runtime(&paths).unwrap();
        old.url = format!("http://{}", silent.local_addr().unwrap());
        write_runtime(&paths, &old).unwrap();
        let mut info = fixture_server_info(vec![
            WORKSPACE_HISTORY_CAPABILITY.into(),
            PTY_CAPABILITY.into(),
        ]);
        info.workspace = Some(workspace.display().to_string());
        let (fake, address) = FakeServer::start(info, paths.runtime.clone()).await;
        let new = RuntimeDiscovery {
            url: format!("http://{address}"),
            ..old
        };
        let starting = {
            let paths = paths.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(300)).await;
                write_runtime(&paths, &new).unwrap();
            })
        };

        stop_reaping(
            &paths,
            &workspace,
            &mut bystander,
            Duration::from_secs(10),
            RuntimeDiscovery::recorded_process,
        )
        .await
        .unwrap();

        starting.await.unwrap();
        assert!(bystander.running(), "the answering server was signalled");
        assert_eq!(
            fake.requests.lock().last().map(String::as_str),
            Some("POST /v1/shutdown")
        );
        drop(silent);
        drop(bystander);
        fs::remove_dir_all(root).unwrap();
    }

    /// A server that outlives SIGTERM, and then cannot be read: it is not
    /// taken for ended, its record stays, and nothing more is sent.
    #[cfg(unix)]
    #[tokio::test]
    async fn serve_stop_does_not_call_a_server_it_cannot_read_after_sigterm_ended() {
        let root = std::env::temp_dir().join(format!(
            "haarness-stop-unread-later-{}",
            uuid::Uuid::now_v7()
        ));
        let mut bystander = Bystander::ignoring_term();
        let pid = bystander.0.id();
        let (paths, workspace, _lease) = unanswered_record(&root, pid, None, None);
        let asked = std::cell::Cell::new(0);
        let identify = |_: &RuntimeDiscovery, _: Option<std::time::SystemTime>| {
            asked.set(asked.get() + 1);
            // Before its address is asked, and before SIGTERM.
            if asked.get() <= 2 {
                super::RecordedProcess::Server
            } else {
                super::RecordedProcess::Unknown
            }
        };

        let error = stop_reaping(
            &paths,
            &workspace,
            &mut bystander,
            Duration::from_millis(300),
            identify,
        )
        .await
        .unwrap_err()
        .to_string();

        assert!(bystander.running(), "it was sent SIGKILL");
        assert!(
            error.contains(&format!(
                "cannot confirm that process {pid} is still that server"
            )),
            "{error}"
        );
        assert!(error.contains(&format!("`kill {pid}`")), "{error}");
        assert!(paths.runtime.exists());
        assert_eq!(asked.get(), 3);
        drop(bystander);
        fs::remove_dir_all(root).unwrap();
    }

    /// The process a record names is still its server, alive but not
    /// answering: `serve --stop` ends it as before, whether the record says
    /// when it started or, from an older server, only what it runs.
    #[cfg(unix)]
    #[tokio::test]
    async fn serve_stop_ends_the_unanswering_server_its_record_names() {
        use std::os::unix::process::ExitStatusExt as _;
        for newer in [true, false] {
            let root = std::env::temp_dir().join(format!(
                "haarness-stop-unanswering-{}",
                uuid::Uuid::now_v7()
            ));
            let mut bystander = Bystander::start();
            let pid = bystander.0.id();
            let started = newer
                .then(|| haarness_core::process_groups::process_start(pid))
                .flatten();
            assert_eq!(started.is_some(), newer);
            let fingerprint = bystander.fingerprint();
            let (paths, workspace, _lease) =
                unanswered_record(&root, pid, started, Some(fingerprint));

            stop_reaping(
                &paths,
                &workspace,
                &mut bystander,
                Duration::from_millis(300),
                RuntimeDiscovery::recorded_process,
            )
            .await
            .unwrap();

            let status = bystander.0.try_wait().unwrap();
            assert_eq!(
                status.and_then(|status| status.signal()),
                Some(15),
                "newer record: {newer}"
            );
            assert!(!paths.runtime.exists());
            drop(bystander);
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[tokio::test]
    async fn incompatible_idle_workspace_server_is_stopped_before_replacement() {
        let root = std::env::temp_dir().join(format!(
            "haarness-stale-server-test-{}",
            uuid::Uuid::now_v7()
        ));
        let (paths, workspace, fake, discovery) = fake_other_build(&root, true).await;
        // A terminal that already exited holds nothing open.
        fake.set(FakeActivity {
            ptys: json!([fake_terminal(
                "old shell",
                haarness_protocol::PtyStatus::Exited
            )]),
            ..FakeActivity::default()
        });
        replace_incompatible_workspace_server(
            &paths,
            &workspace,
            LiveWorkspaceServer {
                discovery,
                info: fixture_server_info(Vec::new()),
            },
            "missing history capability",
        )
        .await
        .unwrap();

        assert!(!paths.runtime.exists());
        let requests = fake.requests.lock().clone();
        for asked in [
            "GET /v1/turns/active",
            "GET /v1/ptys",
            "GET /v1/permissions",
            "GET /v1/questions",
            "GET /v1/workflows/runs",
        ] {
            assert!(
                requests.iter().any(|request| request == asked),
                "{requests:?}"
            );
        }
        assert_eq!(
            requests.last().map(String::as_str),
            Some("POST /v1/shutdown")
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn incompatible_busy_workspace_server_is_kept_and_reported_as_busy() {
        let root = std::env::temp_dir().join(format!(
            "haarness-busy-server-test-{}",
            uuid::Uuid::now_v7()
        ));
        let (paths, workspace, fake, discovery) = fake_other_build(&root, true).await;
        let info = fixture_server_info(vec![
            WORKSPACE_HISTORY_CAPABILITY.into(),
            PTY_CAPABILITY.into(),
        ]);
        let this_build = RuntimeDiscovery {
            executable_fingerprint: current_executable_fingerprint().ok(),
            ..discovery.clone()
        };
        let running = FakeActivity {
            turns: fake_running_turn(),
            ..FakeActivity::default()
        };
        let terminals = FakeActivity {
            ptys: json!([
                fake_terminal("npm run dev", haarness_protocol::PtyStatus::Running),
                fake_terminal("old shell", haarness_protocol::PtyStatus::Exited),
            ]),
            ..FakeActivity::default()
        };
        // A server that is working, one with a terminal open, one whose
        // activity is unknown, one too busy to say in time, and a server of
        // this build that is working with the other project configuration
        // setting.
        let cases = [
            (
                &discovery,
                running.clone(),
                ProjectBusy::OtherBuild,
                "1 active turn",
            ),
            (
                &discovery,
                terminals,
                ProjectBusy::OtherBuild,
                "1 open terminal (npm run dev)",
            ),
            (
                &discovery,
                FakeActivity {
                    refuse: Some(axum::http::StatusCode::INTERNAL_SERVER_ERROR),
                    ..FakeActivity::default()
                },
                ProjectBusy::OtherBuild,
                "activity endpoint is unavailable",
            ),
            (
                &discovery,
                FakeActivity {
                    delay: Duration::from_millis(1500),
                    ..FakeActivity::default()
                },
                ProjectBusy::OtherBuild,
                "did not say in time",
            ),
            (
                &this_build,
                running,
                ProjectBusy::OtherSetting,
                "1 active turn",
            ),
        ];
        for (live, activity, busy, says) in cases {
            fake.set(activity);
            let reason = if busy == ProjectBusy::OtherBuild {
                "server executable differs from this client build"
            } else {
                "project configuration setting changed"
            };
            let error = replace_incompatible_workspace_server(
                &paths,
                &workspace,
                LiveWorkspaceServer {
                    discovery: live.clone(),
                    info: info.clone(),
                },
                reason,
            )
            .await
            .unwrap_err();
            // The host gateway answers remote clients from the marker alone.
            assert_eq!(
                error.downcast_ref::<ProjectBusy>(),
                Some(&busy),
                "{error:#}"
            );
            // The person at the computer still gets what holds the server, its
            // pid and the command.
            let local = error.to_string();
            assert!(
                local.contains(says)
                    && local.contains(&std::process::id().to_string())
                    && local.contains("serve --stop"),
                "{local}"
            );
            assert!(paths.runtime.exists(), "a busy server is never replaced");
        }
        assert_eq!(fake.shutdowns(), 0);
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn a_busy_server_of_another_build_is_used_as_it_is_from_here_and_from_cloud() {
        let root =
            std::env::temp_dir().join(format!("haarness-busy-reuse-test-{}", uuid::Uuid::now_v7()));
        let (paths, workspace, fake, discovery) =
            fake_other_build_with(&root, true, &["remote-chat-scope.v1"]).await;
        fake.set(FakeActivity {
            ptys: json!([fake_terminal(
                "npm run dev",
                haarness_protocol::PtyStatus::Running
            )]),
            ..FakeActivity::default()
        });
        // The person at this computer keeps the server and its terminal, and
        // so do Cloud's requests: a phone sends to it as Desktop does.
        let reused = super::ensure_workspace_server(&paths, &workspace, true)
            .await
            .unwrap();
        assert_eq!(reused.url, discovery.url);
        let reused = super::ensure_workspace_server_for_remote(&paths, &workspace, true)
            .await
            .unwrap();
        assert_eq!(reused.url, discovery.url);
        // Nor is one running with the other project configuration setting.
        let error = super::ensure_workspace_server(&paths, &workspace, false)
            .await
            .unwrap_err();
        assert!(
            error.downcast_ref::<ProjectBusy>().is_some()
                && error.to_string().contains("1 open terminal (npm run dev)"),
            "{error:#}"
        );
        assert_eq!(fake.shutdowns(), 0);
        assert!(paths.runtime.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn cloud_is_refused_only_a_busy_server_that_cannot_keep_a_shared_chat_to_itself() {
        let root = std::env::temp_dir().join(format!(
            "haarness-busy-unscoped-test-{}",
            uuid::Uuid::now_v7()
        ));
        let (paths, workspace, fake, discovery) = fake_other_build(&root, true).await;
        fake.set(FakeActivity {
            turns: fake_running_turn(),
            ..FakeActivity::default()
        });
        let error = super::ensure_workspace_server_for_remote(&paths, &workspace, true)
            .await
            .unwrap_err();
        assert_eq!(
            error.downcast_ref::<ProjectBusy>(),
            Some(&ProjectBusy::OtherBuild),
            "{error:#}"
        );
        // The person at the computer keeps using it.
        let reused = super::ensure_workspace_server(&paths, &workspace, true)
            .await
            .unwrap();
        assert_eq!(reused.url, discovery.url);
        assert_eq!(fake.shutdowns(), 0);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn copies_of_one_release_build_are_one_build_and_an_update_in_place_is_another() {
        let record = |file: &str, release: Option<&str>| RuntimeDiscovery {
            url: "http://127.0.0.1:1".into(),
            token: "test".into(),
            pid: 1,
            workspace: None,
            executable_fingerprint: Some(file.into()),
            release_build: release.map(str::to_owned),
            access_fingerprint: None,
            trace_endpoint: None,
            system_config_dir: None,
            started: None,
        };
        let release = Some("0.1.22+abc");
        // Started from the executable on disk: the same build, named or not.
        assert!(super::same_build_as(
            &record("cli", None),
            "cli",
            Some("cli"),
            None
        ));
        // Desktop's copy of the release the CLI is.
        assert!(super::same_build_as(
            &record("desktop", release),
            "cli",
            Some("cli"),
            release
        ));
        // Another release, or a build without a name (a development build).
        assert!(!super::same_build_as(
            &record("desktop", Some("0.1.21+def")),
            "cli",
            Some("cli"),
            release
        ));
        assert!(!super::same_build_as(
            &record("desktop", None),
            "cli",
            Some("cli"),
            release
        ));
        assert!(!super::same_build_as(
            &record("desktop", release),
            "cli",
            Some("cli"),
            None
        ));
        // The executable was updated in place under this process: a server of
        // the release this process is was started before the update, and one
        // started from the file now is the same build as what this client
        // would start.
        assert!(!super::same_build_as(
            &record("desktop", release),
            "cli-updated",
            Some("cli"),
            release
        ));
        assert!(super::same_build_as(
            &record("cli-updated", Some("0.1.23+fed")),
            "cli-updated",
            Some("cli"),
            release
        ));
    }

    #[test]
    fn server_activity_names_what_keeps_a_server_busy() {
        let activity = super::ServerActivity {
            turns: 1,
            terminals: vec!["zsh".into(), "npm run dev".into(), "a".into(), "b".into()],
            approvals: 2,
            questions: 1,
            workflows: 0,
        };
        assert!(!activity.idle());
        assert_eq!(
            activity.to_string(),
            "1 active turn, 4 open terminals (zsh, npm run dev, a and 1 more), 2 pending approvals, 1 unanswered question"
        );
        assert!(super::ServerActivity::default().idle());
        // A shell's name is whatever a program last set: it is printed
        // without the sequences that would drive the terminal.
        let activity = super::ServerActivity {
            terminals: vec!["\u{1b}]0;owned\u{7}vim\u{1b}]52;c;aGk=\u{7}\nnotes.md".into()],
            ..Default::default()
        };
        assert_eq!(activity.to_string(), "1 open terminal (vim notes.md)");
    }

    #[test]
    fn schedule_rows_print_the_name_without_escape_sequences() {
        let schedule: haarness_scheduler::Schedule = serde_json::from_value(json!({
            "id": "018f0000-1111-7222-8333-444455556666",
            "backend": "launchd",
            "name": "\u{1b}]0;owned\u{7}\u{1b}]52;c;aGk=\u{7}Nightly\naudit",
            "workspace": "/repo",
            "prompt": "Audit",
            "trustProject": false,
            "enabled": true,
            "trigger": {"type": "interval", "seconds": 3600},
            "createdAt": "2026-11-07T00:00:00Z",
            "updatedAt": "2026-11-07T00:00:00Z",
        }))
        .unwrap();
        let line = super::schedule_line(&schedule);
        assert!(
            line.starts_with("018f0000-1111-7222-8333-444455556666 Nightly audit | "),
            "{line:?}"
        );
        assert!(!line.contains(char::is_control), "{line:?}");
    }

    #[test]
    fn chat_titles_print_without_what_would_drive_the_terminal() {
        for (title, printed) in [
            ("\u{1b}]0;owned\u{7}\u{1b}]52;c;aGk=\u{7}x", "x"),
            ("\u{1b}[31mred\u{1b}[0m title", "red title"),
            ("\u{9b}2Jclear\u{7f}ed", "2Jcleared"),
            ("Fix bug\nin\tparser\r\n", "Fix bug in parser"),
            (
                "alpha\u{85}beta\u{b}gamma\u{c}delta",
                "alpha beta gamma delta",
            ),
            ("Plain title", "Plain title"),
        ] {
            assert_eq!(super::printed_title(title), printed, "{title:?}");
        }

        let session = serde_json::json!({"title": "a\u{9b}2J\u{7f}\u{85}b\u{1b}c", "n": 1});
        let printed = super::printed_json(&session).unwrap();
        assert!(
            !printed.contains(|c: char| c.is_control() && c != '\n'),
            "{printed:?}"
        );
        assert!(
            printed.contains(r"a\u009b2J\u007f\u0085b\u001bc"),
            "{printed}"
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&printed).unwrap(),
            session
        );
        let plain = serde_json::json!({"title": "Release notes ✓"});
        assert_eq!(
            super::printed_json(&plain).unwrap(),
            serde_json::to_string_pretty(&plain).unwrap()
        );
    }

    #[test]
    fn run_accepts_a_goal_objective() {
        let cli = Cli::try_parse_from([
            "haarness",
            "run",
            "--goal",
            "finish",
            "the",
            "migration",
            "--provider",
            "anthropic",
            "--model",
            "claude-sonnet-4-6",
        ])
        .unwrap();
        let Some(Command::Run(args)) = cli.command else {
            panic!("expected run command");
        };
        assert!(args.goal);
        assert_eq!(args.provider.as_deref(), Some("anthropic"));
        assert_eq!(args.model.as_deref(), Some("claude-sonnet-4-6"));
        assert_eq!(args.prompt.join(" "), "finish the migration");
    }

    #[test]
    fn run_accepts_session_fork_for_a_multi_token_goal() {
        let session = uuid::Uuid::now_v7();
        let cli = Cli::try_parse_from([
            "haarness",
            "run",
            "--session",
            &session.to_string(),
            "--goal",
            "finish",
            "the",
            "migration",
            "--fork",
        ])
        .unwrap();
        let Some(Command::Run(args)) = cli.command else {
            panic!("expected run command");
        };
        assert_eq!(cli.thread, Some(session));
        assert!(args.fork);
        assert_eq!(args.prompt.join(" "), "finish the migration");
    }

    #[test]
    fn run_goal_rejects_other_orchestration_modes() {
        for conflicting in [["--ultracode", ""], ["--workflow", "release"]] {
            let mut argv = vec!["haarness", "run", "--goal", "finish the migration"];
            argv.push(conflicting[0]);
            if !conflicting[1].is_empty() {
                argv.push(conflicting[1]);
            }
            assert!(
                Cli::try_parse_from(argv).is_err(),
                "{} should conflict with --goal",
                conflicting[0]
            );
        }
    }

    #[test]
    fn goal_idle_watchdog_is_bounded_and_rejects_invalid_overrides() {
        assert_eq!(goal_idle_timeout_from(Some("1250")).as_millis(), 1_250);
        assert_eq!(goal_idle_timeout_from(Some("0")).as_secs(), 45);
        assert_eq!(goal_idle_timeout_from(Some("invalid")).as_secs(), 45);
        assert_eq!(goal_idle_timeout_from(None).as_secs(), 45);
    }

    #[test]
    fn goal_run_only_succeeds_for_complete_state() {
        let mut state = haarness_core::new_goal_state("finish migration", None).unwrap();
        state.status = GoalStatus::Complete;
        assert!(finish_goal_run(&state).is_ok());

        for status in [
            GoalStatus::Paused,
            GoalStatus::Blocked,
            GoalStatus::UsageLimited,
            GoalStatus::BudgetLimited,
            GoalStatus::Cleared,
        ] {
            state.status = status;
            assert!(
                finish_goal_run(&state).is_err(),
                "{status:?} must be a non-successful goal exit"
            );
        }
    }

    #[tokio::test]
    async fn goal_watcher_follows_updates_until_complete() {
        let (runtime, thread_id, root) = goal_test_runtime().await;
        let (client, server) = run_client(&runtime, &root).await;
        runtime
            .goal_action(
                thread_id,
                GoalActionRequest::Set {
                    goal: "finish migration".into(),
                    token_budget: None,
                },
            )
            .await
            .unwrap();
        let completing = Arc::clone(&runtime);
        let task = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(10)).await;
            completing
                .goal_action(thread_id, GoalActionRequest::Complete)
                .await
                .unwrap();
        });

        wait_for_goal_client(
            &client,
            thread_id,
            Duration::from_millis(250),
            &RunWatch::scheduled(),
        )
        .await
        .unwrap();
        task.await.unwrap();
        server.shutdown().await.unwrap();
        drop(runtime);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn goal_watcher_bounds_idle_active_goals() {
        let (runtime, thread_id, root) = goal_test_runtime().await;
        let (client, server) = run_client(&runtime, &root).await;
        runtime
            .goal_action(
                thread_id,
                GoalActionRequest::Set {
                    goal: "finish migration".into(),
                    token_budget: None,
                },
            )
            .await
            .unwrap();

        let error = wait_for_goal_client(
            &client,
            thread_id,
            Duration::from_millis(20),
            &RunWatch::scheduled(),
        )
        .await
        .unwrap_err();
        assert!(
            error.to_string().contains("without a goal update"),
            "{error}"
        );
        server.shutdown().await.unwrap();
        drop(runtime);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn goal_watcher_resolves_criteria_questions_without_hanging() {
        let (runtime, thread_id, root) = question_test_runtime().await;
        let (client, server) = run_client(&runtime, &root).await;
        runtime
            .goal_action(
                thread_id,
                GoalActionRequest::Set {
                    goal: "finish migration".into(),
                    token_budget: None,
                },
            )
            .await
            .unwrap();
        runtime
            .start_turn(
                thread_id,
                StartTurnRequest {
                    request_id: RequestId::new(),
                    text: "finish migration".into(),
                    attachments: Vec::new(),
                    resources: Vec::new(),
                    synthetic: false,
                    auto_approve: false,
                    agent: Some("build".into()),
                    provider: Some("question-test".into()),
                    model: Some("question-test-1".into()),
                    reasoning_effort: None,
                    tools: None,
                    command: None,
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        // The watcher polls every 250 ms; a few polls answer the question and
        // see the goal complete. Hanging would mean waiting for a person.
        tokio::time::timeout(
            Duration::from_secs(5),
            wait_for_goal_client(
                &client,
                thread_id,
                Duration::from_millis(100),
                &RunWatch::scheduled(),
            ),
        )
        .await
        .expect("the goal watcher hung on an interactive question")
        .unwrap();
        let criteria_result = runtime
            .items(thread_id, None)
            .await
            .unwrap()
            .into_iter()
            .find_map(|item| match item.data {
                ItemData::ToolResult {
                    name,
                    output,
                    is_error,
                    ..
                } if name == "propose_goal_criteria" => Some((output, is_error)),
                _ => None,
            })
            .expect("criteria tool result");
        assert!(
            !criteria_result.1,
            "headless criteria fallback must approve cleanly"
        );
        assert!(criteria_result.0.contains("The change is implemented"));
        assert!(criteria_result.0.contains("Focused tests pass"));
        let state = runtime.goal_state(thread_id).await.unwrap().unwrap();
        assert_eq!(state.status, GoalStatus::Complete);
        assert_eq!(
            state
                .criteria
                .iter()
                .map(|criterion| criterion.text.as_str())
                .collect::<Vec<_>>(),
            ["The change is implemented", "Focused tests pass"]
        );
        assert!(
            !state
                .criteria
                .iter()
                .any(|criterion| criterion.text.contains("rejected")),
            "the refusal must never become a completion criterion"
        );
        assert!(runtime.pending_questions().is_empty());
        tokio::time::timeout(Duration::from_secs(1), async {
            while runtime.active_turn(thread_id).await.unwrap().is_some() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("goal turn did not settle after completion");
        server.shutdown().await.unwrap();
        drop(runtime);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reused_run_output_contains_only_the_new_turn() {
        let thread_id = ThreadId::new();
        let old_turn = TurnId::new();
        let current_turn = TurnId::new();
        let item = |sequence, turn_id, data| Item {
            id: ItemId::new(),
            thread_id,
            turn_id: Some(turn_id),
            sequence,
            data,
            created_at: chrono::Utc::now(),
        };
        let messages = output_for_turn(
            vec![
                item(
                    1,
                    old_turn,
                    ItemData::AssistantMessage {
                        text: "historical answer".into(),
                        note: false,
                    },
                ),
                item(
                    2,
                    current_turn,
                    ItemData::UserMessage {
                        text: "new objective".into(),
                        attachments: Vec::new(),
                        synthetic: false,
                        command_line: None,
                        queued: false,
                        hook: None,
                    },
                ),
                item(
                    3,
                    current_turn,
                    ItemData::AssistantMessage {
                        text: "new answer".into(),
                        note: false,
                    },
                ),
            ],
            current_turn,
        );
        assert_eq!(messages, [TurnOutput::Reply("new answer".into())]);
    }

    /// A Stop hook that sent the agent back shows as one line between the
    /// replies, its feedback on that line.
    #[test]
    fn run_output_says_when_a_stop_hook_sent_the_agent_back() {
        let turn = TurnId::new();
        let item = |sequence, data| Item {
            id: ItemId::new(),
            thread_id: ThreadId::new(),
            turn_id: Some(turn),
            sequence,
            data,
            created_at: chrono::Utc::now(),
        };
        let reply = |text: &str| ItemData::AssistantMessage {
            text: text.into(),
            note: false,
        };
        let hook = ItemData::UserMessage {
            text: "For the model.\n\n<hook-feedback>\nrun the tests\n  then lint\n</hook-feedback>"
                .into(),
            attachments: Vec::new(),
            synthetic: true,
            command_line: None,
            queued: false,
            hook: Some("Stop".into()),
        };
        assert_eq!(
            output_for_turn(
                vec![
                    item(1, reply("Fixed.")),
                    item(2, hook),
                    item(3, reply("Tests pass."))
                ],
                turn
            ),
            [
                TurnOutput::Reply("Fixed.".into()),
                TurnOutput::Hook("Stop hook: run the tests then lint".into()),
                TurnOutput::Reply("Tests pass.".into()),
            ]
        );
        let long = ItemData::UserMessage {
            text: "x".repeat(250),
            attachments: Vec::new(),
            synthetic: true,
            command_line: None,
            queued: false,
            hook: Some("Stop".into()),
        };
        assert_eq!(
            hook_line(&long),
            Some(format!("Stop hook: {}…", "x".repeat(200)))
        );
        // A coloured output, cut in the middle of a sequence, leaves nothing
        // that could colour or redraw the terminal: the cut sequence loses
        // its escape byte, and what is left of it is text.
        let coloured = ItemData::UserMessage {
            text: "<hook-feedback>\n\u{1b}[31mFAIL\u{1b}[0m parse\n\u{1b}]0;title\u{7}two \u{202e}x\u{1b}[3\n</hook-feedback>".into(),
            attachments: Vec::new(),
            synthetic: true,
            command_line: None,
            queued: false,
            hook: Some("Stop".into()),
        };
        assert_eq!(
            hook_line(&coloured),
            Some("Stop hook: FAIL parse two \\u{202e}x[3".into())
        );
    }

    #[tokio::test]
    async fn run_thread_selection_honors_session_continue_and_fork() {
        let (runtime, thread_id, root) = goal_test_runtime().await;
        let (client, server) = run_client(&runtime, &root).await;

        let explicit = select_run_thread_client(&client, Some(thread_id.0), false, false)
            .await
            .unwrap();
        assert_eq!(explicit.map(|thread| thread.id), Some(thread_id));

        let continued = select_run_thread_client(&client, None, true, false)
            .await
            .unwrap();
        assert_eq!(continued.map(|thread| thread.id), Some(thread_id));

        let forked = select_run_thread_client(&client, Some(thread_id.0), false, true)
            .await
            .unwrap()
            .unwrap();
        assert_ne!(forked.id, thread_id);
        assert_eq!(forked.parent_id, Some(thread_id));

        // A run with neither starts a chat of its own.
        let fresh = select_run_thread_client(&client, None, false, false)
            .await
            .unwrap();
        assert!(fresh.is_none());

        let error = select_run_thread_client(&client, None, false, true)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("--fork requires"));
        server.shutdown().await.unwrap();
        drop(runtime);
        std::fs::remove_dir_all(root).unwrap();
    }

    fn provider(id: &str, authenticated: bool, models: &[&str]) -> ProviderInfo {
        ProviderInfo {
            id: id.into(),
            name: id.into(),
            authenticated,
            models: models
                .iter()
                .map(|model| ModelInfo {
                    id: (*model).into(),
                    display_name: (*model).into(),
                    reasoning: false,
                    reasoning_efforts: Vec::new(),
                    images: false,
                    video: false,
                    tools: true,
                    context_window: None,
                    max_output_tokens: None,
                    pricing: None,
                })
                .collect(),
        }
    }

    #[test]
    fn run_models_resolve_against_the_providers_the_server_offers() {
        let providers = [
            provider("openai", true, &["gpt-5.6"]),
            provider("echo", true, &["echo-1", "echo-2"]),
            provider("haarness", true, &["openai/gpt-6-sol"]),
        ];
        let chosen = |provider: Option<&str>, model: Option<&str>| {
            requested_run_model(provider, model, &providers, &BTreeMap::new())
                .map_err(|error| error.to_string())
        };
        assert_eq!(
            chosen(None, Some("echo/echo-2")),
            Ok(("echo".into(), "echo-2".into()))
        );
        assert_eq!(
            chosen(None, Some("gpt-5.6")),
            Ok(("openai".into(), "gpt-5.6".into()))
        );
        // A provider's name alone is its first model, not `openai/echo`.
        assert_eq!(
            chosen(None, Some("echo")),
            Ok(("echo".into(), "echo-1".into()))
        );
        assert_eq!(
            chosen(Some("echo"), None),
            Ok(("echo".into(), "echo-1".into()))
        );
        assert_eq!(
            chosen(Some("echo"), Some("echo-2")),
            Ok(("echo".into(), "echo-2".into()))
        );
        assert_eq!(
            chosen(Some("haarness-cloud"), Some("openai/gpt-6-sol")),
            Ok(("haarness".into(), "openai/gpt-6-sol".into()))
        );
        assert_eq!(
            chosen(None, Some("nope/x")),
            Err(
                "Provider nope is not available. `haarness providers` lists the ones you can use."
                    .into()
            )
        );
        assert!(
            chosen(Some("nope"), None)
                .unwrap_err()
                .starts_with("Provider nope is not")
        );
        assert!(
            chosen(None, Some("mystery"))
                .unwrap_err()
                .starts_with("No provider offers a model called mystery.")
        );
    }

    #[test]
    fn a_run_names_a_preset_by_any_of_its_ids_and_refuses_one_not_connected() {
        let mut together = provider("togetherai", true, &["zai-org/GLM-5.1"]);
        together.name = "Together AI".into();
        let mut cloud = provider("haarness", false, &["openai/gpt-6-sol"]);
        cloud.name = "Haarness Cloud".into();
        let mut openai = provider("openai", false, &["gpt-5.6"]);
        openai.name = "OpenAI".into();
        let providers = [
            together,
            provider("fireworks-ai", true, &["kimi"]),
            openai,
            cloud,
        ];
        let chosen = |provider: Option<&str>, model: Option<&str>| {
            requested_run_model(provider, model, &providers, &BTreeMap::new())
                .map_err(|error| error.to_string())
        };
        assert_eq!(
            chosen(Some("together"), None),
            Ok(("togetherai".into(), "zai-org/GLM-5.1".into()))
        );
        assert_eq!(
            chosen(None, Some("together/zai-org/GLM-5.1")),
            Ok(("togetherai".into(), "zai-org/GLM-5.1".into()))
        );
        assert_eq!(
            chosen(Some("together"), Some("x")),
            Ok(("togetherai".into(), "x".into()))
        );
        assert_eq!(
            chosen(None, Some("together")),
            Ok(("togetherai".into(), "zai-org/GLM-5.1".into()))
        );
        assert_eq!(
            chosen(None, Some("fireworks/kimi")),
            Ok(("fireworks-ai".into(), "kimi".into()))
        );
        // The chosen provider's own ids may hold a slash.
        assert_eq!(
            chosen(Some("together"), Some("zai-org/GLM-5.1")),
            Ok(("togetherai".into(), "zai-org/GLM-5.1".into()))
        );
        assert_eq!(
            chosen(Some("together"), Some("meta-llama/Unlisted-70B")),
            Ok(("togetherai".into(), "meta-llama/Unlisted-70B".into()))
        );
        // A prefix naming another provider still names that provider.
        assert_eq!(
            chosen(Some("together"), Some("fireworks/kimi")),
            Ok(("fireworks-ai".into(), "kimi".into()))
        );
        assert_eq!(
            chosen(Some("together"), Some("openai/gpt-5.6")),
            Err("OpenAI is not connected. Connect it with `haarness auth login openai`, then run this again.".into())
        );
        assert_eq!(
            chosen(Some("openai"), None),
            Err("OpenAI is not connected. Connect it with `haarness auth login openai`, then run this again.".into())
        );
        assert_eq!(
            chosen(None, Some("gpt-5.6")),
            Err("OpenAI is not connected. Connect it with `haarness auth login openai`, then run this again.".into())
        );
        // Where the project points a provider away from its saved key's
        // address, the refusal says so.
        let withheld = BTreeMap::from([(
            "openai".to_owned(),
            "The saved key is for https://a.example/v1, so it was not sent to https://b.example/v1.".to_owned(),
        )]);
        assert_eq!(
            requested_run_model(Some("openai"), None, &providers, &withheld)
                .map_err(|error| error.to_string()),
            Err("OpenAI is not connected here: the saved key is for https://a.example/v1, so it was not sent to https://b.example/v1. Connect it with `haarness auth login openai` in this project, then run this again.".into())
        );
        assert_eq!(
            requested_run_model(
                Some("haarness-cloud"),
                None,
                &[ProviderInfo {
                    models: Vec::new(),
                    ..providers[3].clone()
                }],
                &BTreeMap::new(),
            )
            .map_err(|error| error.to_string()),
            Err("Haarness Cloud is not connected. Sign in with `haarness login`, then run this again.".into())
        );
        assert_eq!(
            chosen(None, Some("haarness-cloud/openai/gpt-6-sol")),
            Err("Haarness Cloud is not connected. Sign in with `haarness login`, then run this again.".into())
        );
    }

    /// A run's automatic model passes over a Haarness Cloud account that
    /// cannot pay for another connected provider, asks about billing only
    /// when the choice depends on it, and keeps Cloud when nothing else can
    /// answer.
    #[tokio::test]
    async fn a_run_passes_over_a_cloud_account_that_cannot_pay() {
        let provider = |id: &str, model: &str| ProviderInfo {
            id: id.into(),
            name: id.into(),
            authenticated: true,
            models: vec![haarness_protocol::ModelInfo {
                id: model.into(),
                display_name: model.into(),
                reasoning: false,
                reasoning_efforts: Vec::new(),
                images: false,
                video: false,
                tools: true,
                context_window: None,
                max_output_tokens: None,
                pricing: None,
            }],
        };
        let cloud = provider("haarness", "openai/gpt-6.1-sol");
        let ollama = provider("ollama", "qwen3:8b");
        let both = [cloud.clone(), ollama.clone()];
        let asked = std::sync::atomic::AtomicUsize::new(0);
        let answer = |pays: bool| {
            let asked = &asked;
            move || async move {
                asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                pays
            }
        };
        assert_eq!(
            automatic_run_model(&both, answer(false)).await,
            Some(("ollama".into(), "qwen3:8b".into()))
        );
        assert_eq!(
            automatic_run_model(&both, answer(true)).await,
            Some(("haarness".into(), "openai/gpt-6.1-sol".into()))
        );
        assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 2);
        // Cloud alone: kept, and billing is not asked.
        assert_eq!(
            automatic_run_model(std::slice::from_ref(&cloud), answer(false)).await,
            Some(("haarness".into(), "openai/gpt-6.1-sol".into()))
        );
        // Another provider chosen anyway: billing is not asked either.
        let openai = provider("openai", "gpt-6.1-sol");
        assert_eq!(
            automatic_run_model(&[cloud, openai], answer(false)).await,
            Some(("openai".into(), "gpt-6.1-sol".into()))
        );
        assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_new_run_uses_a_connected_model_or_says_how_to_connect_one() {
        let (runtime, _, root) = question_test_runtime().await;
        let (client, server) = run_client(&runtime, &root).await;
        assert_eq!(
            default_run_model_client(&client).await.unwrap(),
            Some(("question-test".into(), "question-test-1".into()))
        );
        server.shutdown().await.unwrap();
        drop(runtime);
        std::fs::remove_dir_all(root).unwrap();

        // Nothing connected: no chat, and the next step in words.
        let (runtime, _, root) = goal_test_runtime().await;
        let (client, server) = run_client(&runtime, &root).await;
        let error = default_run_model_client(&client).await.unwrap_err();
        assert_eq!(error.to_string(), NO_MODEL_CONNECTED);
        server.shutdown().await.unwrap();
        drop(runtime);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn run_titles_stay_on_one_line_and_folders_are_not_attachments() {
        assert_eq!(
            run_title(None, "Review this\npiped\tcontext"),
            "Review this piped context"
        );
        assert_eq!(run_title(Some(" Nightly\naudit "), "x"), "Nightly audit");
        let folder = std::env::temp_dir();
        let error = run_attachments(&[folder]).unwrap_err().to_string();
        assert!(error.contains("it is a folder"), "{error}");
    }

    #[tokio::test]
    async fn refused_runs_read_as_the_server_says_and_leave_no_empty_chat() {
        let (runtime, thread_id, root) = goal_test_runtime().await;
        let (client, server) = run_client(&runtime, &root).await;
        let error = client
            .create_thread(CreateThreadRequest {
                agent: Some("nope".into()),
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "Unknown agent: nope");

        let thread = client.thread(thread_id).await.unwrap();
        let refused = client
            .start_turn(
                thread_id,
                StartTurnRequest {
                    request_id: RequestId::new(),
                    text: "x".into(),
                    attachments: Vec::new(),
                    resources: Vec::new(),
                    synthetic: false,
                    auto_approve: false,
                    agent: None,
                    provider: None,
                    model: None,
                    reasoning_effort: None,
                    tools: None,
                    command: Some("nope".into()),
                    ..Default::default()
                },
            )
            .await;
        let error = discard_refused_chat(&client, &thread, true, refused)
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "not found: command /nope");
        assert!(client.thread(thread_id).await.unwrap().archived);
        server.shutdown().await.unwrap();
        drop(runtime);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Asks to write outside its workspace, then answers whatever came back.
    struct OutsideWriteProvider(PathBuf);

    #[async_trait]
    impl ModelProvider for OutsideWriteProvider {
        fn id(&self) -> &str {
            "outside-test"
        }

        fn info(&self) -> ProviderInfo {
            provider("outside-test", true, &["outside-test-1"])
        }

        async fn stream(
            &self,
            request: ProviderRequest,
            _cancel: CancellationToken,
        ) -> CoreResult<ProviderStream> {
            // Auto's reviewer, asked here, takes its time: never answers.
            if request
                .output_schema
                .as_ref()
                .and_then(|schema| schema.get("description"))
                .and_then(serde_json::Value::as_str)
                == Some(haarness_core::auto_review::VERDICT_SCHEMA_DESCRIPTION)
            {
                return Ok(Box::pin(stream::pending()));
            }
            let answered = request
                .messages
                .iter()
                .any(|message| matches!(message, ProviderMessage::ToolResult { .. }));
            let events = if answered {
                vec![
                    Ok(ProviderEvent::TextDelta("carried on".into())),
                    Ok(ProviderEvent::Finished {
                        reason: "done".into(),
                    }),
                ]
            } else {
                vec![
                    Ok(ProviderEvent::ToolCall {
                        call_id: "write-1".into(),
                        name: "write".into(),
                        arguments: serde_json::json!({
                            "path": self.0.display().to_string(),
                            "content": "x",
                        }),
                        provider_metadata: serde_json::Value::Null,
                    }),
                    Ok(ProviderEvent::Finished {
                        reason: "tool_calls".into(),
                    }),
                ]
            };
            Ok(Box::pin(stream::iter(events)))
        }
    }

    /// Stop while Claude 5.5's thinking waits to be told from a note keeps
    /// the thinking that was shown and nothing else: the text that waited was
    /// never shown, so no thought, note or reply holds it. Claude is a stand-in
    /// that thinks once, starts a second thought and then says nothing more.
    #[tokio::test]
    async fn stop_while_thinking_waits_keeps_what_was_shown() {
        use futures::StreamExt as _;
        async fn messages(
            axum::Json(body): axum::Json<serde_json::Value>,
        ) -> axum::response::Response {
            let events: Vec<String> = if body["tools"].as_array().is_none_or(Vec::is_empty) {
                // A title or another side request.
                vec![
                    r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#.into(),
                    r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Title"}}"#.into(),
                    r#"{"type":"content_block_stop","index":0}"#.into(),
                    r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}"#.into(),
                    r#"{"type":"message_stop"}"#.into(),
                ]
            } else {
                vec![
                    r#"{"type":"message_start","message":{"id":"msg_1","usage":{"input_tokens":12,"output_tokens":1}}}"#.into(),
                    r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}"#.into(),
                    r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Checked the parser."}}"#.into(),
                    r#"{"type":"content_block_stop","index":0}"#.into(),
                    r#"{"type":"content_block_start","index":1,"content_block":{"type":"thinking","thinking":""}}"#.into(),
                    r#"{"type":"content_block_delta","index":1,"delta":{"type":"thinking_delta","thinking":"I'll run the"}}"#.into(),
                ]
            };
            let frames = futures::stream::iter(
                events
                    .into_iter()
                    .map(|event| Ok::<_, std::convert::Infallible>(format!("data: {event}\n\n"))),
            );
            let body = if body["tools"].as_array().is_none_or(Vec::is_empty) {
                axum::body::Body::from_stream(frames)
            } else {
                axum::body::Body::from_stream(frames.chain(futures::stream::pending()))
            };
            axum::response::Response::builder()
                .header("content-type", "text/event-stream")
                .body(body)
                .unwrap()
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(
                listener,
                axum::Router::new().route("/v1/messages", axum::routing::post(messages)),
            )
            .await
            .unwrap()
        });
        let root = std::env::temp_dir().join(format!("haarness-cli-held-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&root).unwrap();
        let provider =
            haarness_providers::AnthropicProvider::new(haarness_providers::NativeInstance {
                id: "anthropic".into(),
                name: "Anthropic".into(),
                base_url: format!("http://{address}/v1"),
                api_key: Some("fixture-key".into()),
                models: vec!["claude-opus-5-5".into()],
                discover_models: false,
                model_defaults: haarness_providers::CompatibleModelDefaults::default(),
                assume_authenticated: true,
                headers: haarness_providers::ProviderHeaders::default(),
            });
        let runtime = haarness_core::AgentRuntime::new(
            std::sync::Arc::new(haarness_store::SqliteStore::in_memory().unwrap()),
            std::sync::Arc::new(haarness_core::StaticProviderRegistry::new(vec![
                std::sync::Arc::new(provider) as std::sync::Arc<dyn haarness_core::ModelProvider>,
            ])),
            std::sync::Arc::new(haarness_server::NativeToolRegistry::new(root.clone())),
            haarness_core::EventBus::new(64),
        );
        let thread = runtime
            .create_thread(haarness_protocol::CreateThreadRequest {
                provider: Some("anthropic".into()),
                model: Some("claude-opus-5-5".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        let turn = runtime
            .start_turn(
                thread.id,
                haarness_protocol::StartTurnRequest {
                    request_id: haarness_protocol::RequestId::new(),
                    text: "why do the tests fail?".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        // The first thought ended and showed; the second waits.
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while !runtime
                .events()
                .subscribe(None)
                .replay
                .iter()
                .any(|event| event.event_type == "turn.reasoning_delta")
            {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the first thought");
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        runtime.interrupt(turn.id).await.unwrap();
        // Its end is published once what it wrote is saved.
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while !runtime
                .events()
                .subscribe(None)
                .replay
                .iter()
                .any(|event| event.event_type == "turn.finished")
            {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the turn stopped");
        assert_eq!(
            runtime.turn(turn.id).await.unwrap().status,
            haarness_protocol::TurnStatus::Interrupted
        );
        let written: Vec<_> = runtime
            .items(thread.id, None)
            .await
            .unwrap()
            .into_iter()
            .filter_map(|item| match item.data {
                haarness_protocol::ItemData::Reasoning { text, .. } => Some(("reasoning", text)),
                haarness_protocol::ItemData::AssistantMessage { text, .. } => Some(("reply", text)),
                _ => None,
            })
            .collect();
        assert_eq!(written, [("reasoning", "Checked the parser.".to_owned())]);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn an_unattended_run_refuses_a_permission_prompt_and_stops() {
        let root =
            std::env::temp_dir().join(format!("haarness-cli-run-perm-{}", uuid::Uuid::now_v7()));
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let outside = root.join("outside.txt");
        let store = Arc::new(haarness_store::SqliteStore::open(root.join("haarness.db")).unwrap());
        let provider: Arc<dyn ModelProvider> = Arc::new(OutsideWriteProvider(outside.clone()));
        let runtime = Arc::new(AgentRuntime::new(
            store,
            Arc::new(haarness_core::StaticProviderRegistry::new(vec![provider])),
            Arc::new(haarness_server::NativeToolRegistry::new(workspace.clone())),
            haarness_core::EventBus::new(32),
        ));
        let (client, server) = run_client(&runtime, &workspace).await;
        let thread = client
            .create_thread(CreateThreadRequest {
                provider: Some("outside-test".into()),
                model: Some("outside-test-1".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        in_review(&client, thread.id).await;
        let turn = client
            .start_turn(
                thread.id,
                StartTurnRequest {
                    request_id: RequestId::new(),
                    text: "write outside".into(),
                    attachments: Vec::new(),
                    resources: Vec::new(),
                    synthetic: false,
                    auto_approve: false,
                    agent: None,
                    provider: None,
                    model: None,
                    reasoning_effort: None,
                    tools: None,
                    command: None,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let watch = RunWatch {
            approver: Approver::Nobody,
            yolo: false,
            auto: false,
            json: false,
            refusals: std::sync::Mutex::default(),
            progress: std::sync::OnceLock::new(),
            activity: None,
        };
        let error = tokio::time::timeout(
            Duration::from_secs(10),
            wait_for_turn_client(&client, turn.id, &watch),
        )
        .await
        .expect("the run waited for an approval nobody can give")
        .unwrap_err()
        .to_string();
        assert!(
            error.starts_with("Stopped: the agent asked to reach outside the project ("),
            "{error}"
        );
        assert!(error.contains("--yolo"), "{error}");
        // It names the rule that would allow it, and where it goes.
        let folder = dunce::canonicalize(&root).unwrap();
        // The folder as JSON writes it (Windows' backslashes doubled).
        let pattern = serde_json::to_string(&format!("{}/*", folder.display())).unwrap();
        assert!(
            error.contains(&format!(
                r#"by adding {{"permission":{{"external_directory":{{{pattern}:"allow"}}}}}} to haarness.json in the project or ~/.config/haarness/haarness.json"#
            )),
            "{error}"
        );
        assert!(!outside.exists());
        assert!(client.pending_permissions().await.unwrap().is_empty());
        let stopped = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let turn = client.turn(turn.id).await.unwrap();
                if !matches!(turn.status, TurnStatus::Queued | TurnStatus::Running) {
                    break turn.status;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        assert_ne!(stopped, TurnStatus::Completed);
        server.shutdown().await.unwrap();
        drop(runtime);
        // Windows will not remove the store's files while a closing turn
        // still holds them: what is left is in the temporary folder.
        let _ = std::fs::remove_dir_all(root);
    }

    /// `run --yolo` on a server that is not a yolo server: a request its own
    /// flagged turn does not cover (a workflow's, a queued turn's) is
    /// approved once by the run, and the next chat still asks.
    #[tokio::test]
    async fn a_yolo_run_approves_its_own_requests_once_and_teaches_no_rule() {
        let root =
            std::env::temp_dir().join(format!("haarness-cli-run-yolo-{}", uuid::Uuid::now_v7()));
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let outside = root.join("outside.txt");
        let store = Arc::new(haarness_store::SqliteStore::open(root.join("haarness.db")).unwrap());
        let provider: Arc<dyn ModelProvider> = Arc::new(OutsideWriteProvider(outside.clone()));
        let runtime = Arc::new(AgentRuntime::new(
            store,
            Arc::new(haarness_core::StaticProviderRegistry::new(vec![provider])),
            Arc::new(haarness_server::NativeToolRegistry::new(workspace.clone())),
            haarness_core::EventBus::new(32),
        ));
        let (client, server) = run_client(&runtime, &workspace).await;
        let start = |thread: ThreadId| {
            let client = client.clone();
            async move {
                client
                    .start_turn(
                        thread,
                        StartTurnRequest {
                            request_id: RequestId::new(),
                            text: "write outside".into(),
                            attachments: Vec::new(),
                            resources: Vec::new(),
                            synthetic: false,
                            auto_approve: false,
                            agent: None,
                            provider: None,
                            model: None,
                            reasoning_effort: None,
                            tools: None,
                            command: None,
                            ..Default::default()
                        },
                    )
                    .await
                    .unwrap()
            }
        };
        let new_chat = || async {
            let chat = client
                .create_thread(CreateThreadRequest {
                    provider: Some("outside-test".into()),
                    model: Some("outside-test-1".into()),
                    ..Default::default()
                })
                .await
                .unwrap()
                .id;
            in_review(&client, chat).await;
            chat
        };

        let chat = new_chat().await;
        let turn = start(chat).await;
        let yolo = RunWatch {
            approver: Approver::Nobody,
            yolo: true,
            auto: false,
            json: false,
            refusals: std::sync::Mutex::default(),
            progress: std::sync::OnceLock::new(),
            activity: None,
        };
        tokio::time::timeout(
            Duration::from_secs(10),
            wait_for_turn_client(&client, turn.id, &yolo),
        )
        .await
        .expect("a --yolo run answers its own request")
        .unwrap();
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "x");
        assert_eq!(
            client.turn(turn.id).await.unwrap().status,
            TurnStatus::Completed
        );

        // Another chat on the same server still asks: nothing was remembered.
        std::fs::remove_file(&outside).unwrap();
        let other = new_chat().await;
        let turn = start(other).await;
        let nobody = RunWatch {
            approver: Approver::Nobody,
            yolo: false,
            auto: false,
            json: false,
            refusals: std::sync::Mutex::default(),
            progress: std::sync::OnceLock::new(),
            activity: None,
        };
        let error = tokio::time::timeout(
            Duration::from_secs(10),
            wait_for_turn_client(&client, turn.id, &nobody),
        )
        .await
        .expect("the plain run waited for an approval nobody can give")
        .unwrap_err()
        .to_string();
        assert!(error.starts_with("Stopped: the agent asked to"), "{error}");
        assert!(!outside.exists());

        // An --auto run refuses what still needs a person, with its reason,
        // and goes on: the turn ends, nothing was written.
        let auto = new_chat().await;
        let turn = start(auto).await;
        let headless = RunWatch {
            approver: Approver::Nobody,
            yolo: false,
            auto: true,
            json: false,
            refusals: std::sync::Mutex::default(),
            progress: std::sync::OnceLock::new(),
            activity: None,
        };
        tokio::time::timeout(
            Duration::from_secs(10),
            wait_for_turn_client(&client, turn.id, &headless),
        )
        .await
        .expect("an --auto run goes on")
        .unwrap();
        assert_eq!(
            client.turn(turn.id).await.unwrap().status,
            TurnStatus::Completed
        );
        assert!(!outside.exists());
        assert_eq!(headless.refused(), 1, "it exits with EXIT_REFUSED");
        server.shutdown().await.unwrap();
        drop(runtime);
        // Windows will not remove the store's files while a closing turn
        // still holds them: what is left is in the temporary folder.
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn an_unattended_auto_run_leaves_a_request_the_reviewer_is_deciding_to_it() {
        let root =
            std::env::temp_dir().join(format!("haarness-cli-run-review-{}", uuid::Uuid::now_v7()));
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let outside = root.join("outside.txt");
        let store = Arc::new(haarness_store::SqliteStore::open(root.join("haarness.db")).unwrap());
        let provider: Arc<dyn ModelProvider> = Arc::new(OutsideWriteProvider(outside.clone()));
        let runtime = Arc::new(AgentRuntime::new(
            store,
            Arc::new(haarness_core::StaticProviderRegistry::new(vec![provider])),
            Arc::new(haarness_server::NativeToolRegistry::new(workspace.clone())),
            haarness_core::EventBus::new(32),
        ));
        let (client, server) = run_client(&runtime, &workspace).await;
        let chat = client
            .create_thread(CreateThreadRequest {
                provider: Some("outside-test".into()),
                model: Some("outside-test-1".into()),
                ..Default::default()
            })
            .await
            .unwrap()
            .id;
        in_review(&client, chat).await;
        let turn = client
            .start_turn(
                chat,
                StartTurnRequest {
                    request_id: RequestId::new(),
                    text: "write outside".into(),
                    attachments: Vec::new(),
                    synthetic: false,
                    auto_approve: false,
                    agent: None,
                    provider: None,
                    model: None,
                    reasoning_effort: None,
                    tools: None,
                    command: None,
                    resources: Vec::new(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let review = || async {
            client
                .pending_permissions()
                .await
                .unwrap()
                .first()
                .map(|pending| pending.review.as_ref().map(|review| review.status))
        };
        let until = |wanted: Option<Option<haarness_protocol::PermissionReviewStatus>>| async move {
            for _ in 0..500 {
                if review().await == wanted {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("the request never read {wanted:?}");
        };
        until(Some(None)).await;
        // Auto turns on with the request shown: the reviewer decides it.
        let mode = |mode| haarness_protocol::SetApprovalModeRequest {
            mode,
            revision: None,
        };
        client
            .set_approval_mode(chat, &mode(haarness_protocol::ApprovalModeSetting::Auto))
            .await
            .unwrap();
        until(Some(Some(
            haarness_protocol::PermissionReviewStatus::Reviewing,
        )))
        .await;
        let headless = RunWatch {
            approver: Approver::Nobody,
            yolo: false,
            auto: true,
            json: false,
            refusals: std::sync::Mutex::default(),
            progress: std::sync::OnceLock::new(),
            activity: None,
        };
        headless.answer(&client, chat).await.unwrap();
        assert_eq!(headless.refused(), 0, "the reviewer's to answer");
        assert_eq!(
            review().await,
            Some(Some(haarness_protocol::PermissionReviewStatus::Reviewing))
        );
        // Back in Review the request is plain again, and nobody can answer it.
        client
            .set_approval_mode(chat, &mode(haarness_protocol::ApprovalModeSetting::Review))
            .await
            .unwrap();
        until(Some(None)).await;
        headless.answer(&client, chat).await.unwrap();
        assert_eq!(headless.refused(), 1);
        tokio::time::timeout(
            Duration::from_secs(10),
            wait_for_turn_client(&client, turn.id, &headless),
        )
        .await
        .expect("the run goes on")
        .unwrap();
        assert!(!outside.exists());
        server.shutdown().await.unwrap();
        drop(runtime);
        // Windows will not remove the store's files while a closing turn
        // still holds them: what is left is in the temporary folder.
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_refusal_says_why_in_haarnesss_words_and_five_in_a_row_stop_the_run() {
        use haarness_protocol::{PermissionReview, PermissionReviewStatus};
        let review = |status, rule: Option<&str>, rationale: Option<&str>| PermissionReview {
            status,
            risk: None,
            rule: rule.map(str::to_owned),
            rationale: rationale.map(str::to_owned),
            reason: None,
        };
        assert_eq!(
            refusal_feedback(Some(&review(
                PermissionReviewStatus::Asked,
                Some("Shared state"),
                Some("It pushes to main.")
            ))),
            "Auto review left this to a person and nobody can answer in this run: Shared state: It pushes to main"
        );
        assert_eq!(
            refusal_feedback(Some(&review(
                PermissionReviewStatus::Failed,
                None,
                Some("It took longer than 60 seconds.")
            ))),
            "Auto review was unavailable, so this needs a person, and nobody can answer in this run: It took longer than 60 seconds"
        );
        assert_eq!(
            refusal_feedback(None),
            "A permission rule leaves this to a person and nobody can answer in this run"
        );
        for feedback in [
            refusal_feedback(None),
            refusal_feedback(Some(&review(PermissionReviewStatus::Paused, None, None))),
        ] {
            assert!(!feedback.contains("user"), "{feedback}");
        }

        // Five refusals with nothing succeeding anywhere in the run in
        // between stop it; a call that succeeded anywhere starts the count
        // again. The run reads its transcripts as it starts following.
        let mut refusals = Refusals {
            transcripts: Some(0),
            ..Refusals::default()
        };
        assert!(!refusals.count(Some(3), None), "progress the stream saw");
        assert_eq!(refusals.in_a_row, 1);
        // The stream sees nothing: the transcripts confirm it.
        for expected in 2..=4 {
            assert!(!refusals.count(Some(3), Some(0)));
            assert_eq!(refusals.in_a_row, expected);
        }
        assert!(refusals.count(Some(3), Some(0)));
        assert_eq!(refusals.total, 5);

        // A stream stalled silently: the transcripts show the progress, so
        // the run goes on.
        let mut refusals = Refusals {
            transcripts: Some(0),
            ..Refusals::default()
        };
        for done in 1..=6 {
            assert!(!refusals.count(Some(0), Some(done)));
            assert_eq!(refusals.in_a_row, 1);
        }
        // With nothing to confirm with, a refusal neither moves the run
        // toward a stop nor starts the streak over.
        assert!(!refusals.count(Some(0), None));
        assert!(!refusals.count(None, None));
        assert_eq!(refusals.in_a_row, 1);
        // A stream that keeps failing counts on the transcripts alone.
        assert!(!refusals.count(None, Some(6)));
        assert_eq!(refusals.in_a_row, 2);
        assert!(
            !refusals.count(None, Some(7)),
            "progress in the transcripts"
        );
        assert_eq!(refusals.in_a_row, 1);
        for _ in 0..3 {
            assert!(!refusals.count(None, Some(7)));
        }
        assert!(refusals.count(None, Some(7)));

        // Five agents side by side, each refused once while the others get
        // work done: never five in a row.
        let mut refusals = Refusals::default();
        for done in 1..=5 {
            assert!(!refusals.count(Some(done), None));
        }
        assert_eq!(refusals.in_a_row, 1);

        // The run's chats: the root, its agents and theirs, not another run's.
        let thread = |id: ThreadId, parent: Option<ThreadId>| {
            let mut thread: haarness_protocol::Thread = serde_json::from_value(json!({
                "id": id, "title": "t", "parentId": parent, "archived": false,
                "agent": "build", "provider": "echo", "model": "echo-1",
                "createdAt": "2026-10-23T12:00:00Z", "updatedAt": "2026-10-23T12:00:00Z",
            }))
            .unwrap();
            thread.parent_id = parent;
            thread
        };
        let (root, child, grandchild, other) = (
            ThreadId::new(),
            ThreadId::new(),
            ThreadId::new(),
            ThreadId::new(),
        );
        let threads = [
            thread(other, None),
            thread(grandchild, Some(child)),
            thread(child, Some(root)),
            thread(root, None),
        ];
        let tree = run_tree(root, &threads);
        assert_eq!(tree.len(), 3, "{tree:?}");
        for chat in [root, child, grandchild] {
            assert!(tree.contains(&chat));
        }
        assert!(!tree.contains(&other));
    }

    #[test]
    fn a_run_says_why_auto_review_left_a_request_to_a_person() {
        use haarness_protocol::{PermissionReview, PermissionReviewStatus};
        let note = |status, rule: Option<&str>, rationale: Option<&str>| {
            review_note(&PermissionReview {
                status,
                risk: None,
                rule: rule.map(str::to_owned),
                rationale: rationale.map(str::to_owned),
                reason: None,
            })
        };
        assert_eq!(
            note(
                PermissionReviewStatus::Asked,
                Some("Destructive action"),
                Some("This deletes /tmp/cache, outside the project.")
            ),
            "Auto review left it to a person (Destructive action): This deletes /tmp/cache, outside the project."
        );
        assert_eq!(
            note(
                PermissionReviewStatus::Failed,
                None,
                Some("It took longer than 60 seconds.")
            ),
            "Auto review was unavailable: It took longer than 60 seconds."
        );
        assert_eq!(
            note(PermissionReviewStatus::Paused, None, None),
            "Auto review paused for this turn."
        );
        // A reason without its stop still ends the sentence.
        assert_eq!(
            note(
                PermissionReviewStatus::Asked,
                None,
                Some("It pushes to main")
            ),
            "Auto review left it to a person: It pushes to main."
        );
        let mut layers = super::jsonconfig::JsonLayers::default();
        assert_eq!(
            auto_review_line(&layers),
            "auto review: each chat's own model, timeout 60s"
        );
        // A project's small_model is not the reviewer's.
        layers.small_model = Some("openai/gpt-5".into());
        assert_eq!(
            auto_review_line(&layers),
            "auto review: each chat's own model, timeout 60s"
        );
        layers.auto_review.small_model = Some("anthropic/claude-haiku".into());
        assert_eq!(
            auto_review_line(&layers),
            "auto review: anthropic/claude-haiku (small_model) for chats on its provider, then each chat's own model, timeout 60s"
        );
        layers.auto_review.model = Some("openai/gpt-mini".into());
        assert_eq!(
            auto_review_line(&layers),
            "auto review: openai/gpt-mini (auto_review.model), timeout 60s"
        );
        layers.auto_review.enabled = false;
        assert_eq!(
            auto_review_line(&layers),
            "auto review: off (Auto approves eligible requests once)"
        );
        // Whatever the reviewer wrote, the note is one line and safe to print.
        assert_eq!(
            note(
                PermissionReviewStatus::Asked,
                Some("Shared\u{202e}state"),
                Some("It deletes\n~/x\u{061c}\u{1b}[2J.")
            ),
            "Auto review left it to a person (Shared\\u{202e}state): It deletes\\u{a}~/x\\u{61c}\\u{1b}[2J."
        );
    }

    #[test]
    fn yolo_leaves_requests_that_always_ask_to_a_person() {
        let pending = |allow_always| haarness_protocol::PendingPermissionInfo {
            allow_always,
            explicit: false,
            repository_scope: None,
            permission_id: "p".into(),
            operation: "cloud:workspace_create".into(),
            detail: serde_json::Value::Null,
            script: None,
            permission: "cloud".into(),
            patterns: Vec::new(),
            always_patterns: Vec::new(),
            thread_id: ThreadId::new(),
            root_thread_id: None,
            turn_id: None,
            agent: None,
            call_id: None,
            created_at: chrono::Utc::now(),
            review: None,
            hook_asked: false,
            hook_reason: None,
        };
        assert!(super::yolo_answers(&pending(None)));
        assert!(super::yolo_answers(&pending(Some(true))));
        assert!(!super::yolo_answers(&pending(Some(false))));
        let mut chrome = pending(None);
        chrome.explicit = true;
        assert!(!super::yolo_answers(&chrome));
        // A request a hook asked about, which the server marks only where
        // nothing else makes it a person's alone, offers no Always, yet
        // --yolo answers it once.
        let mut hook = pending(Some(false));
        hook.hook_asked = true;
        hook.hook_reason = Some("Deploys need a second look".into());
        assert!(super::yolo_answers(&hook));
        // One that always asks, where a hook asked too, carries the hook's
        // reason and no mark: it stays a person's.
        let mut forced = pending(Some(false));
        forced.hook_reason = Some("Deploys need a second look".into());
        assert!(!super::yolo_answers(&forced));
        chrome.hook_asked = true;
        assert!(!super::yolo_answers(&chrome));
    }

    /// `--yolo` never answers a site in the user's Chrome; with nobody at the
    /// terminal the run stops and says who can.
    #[tokio::test]
    async fn a_yolo_run_leaves_chrome_sites_to_a_person() {
        use axum::{Json, Router, extract::Path, routing::get};

        let root = ThreadId::new();
        let request = haarness_protocol::PendingPermissionInfo {
            allow_always: None,
            explicit: true,
            repository_scope: None,
            permission_id: "chrome".into(),
            operation: format!("browser_site:chrome-browsing:{root}:https://mail.example.test"),
            detail: serde_json::Value::Null,
            script: None,
            permission: "browser_site".into(),
            patterns: vec![format!("chrome-browsing:{root}:https://mail.example.test")],
            always_patterns: vec![format!(
                "browser_site:chrome-browsing:{root}:https://mail.example.test"
            )],
            thread_id: root,
            root_thread_id: Some(root),
            turn_id: None,
            agent: None,
            call_id: None,
            created_at: chrono::Utc::now(),
            review: None,
            hook_asked: false,
            hook_reason: None,
        };
        let replies = Arc::new(std::sync::Mutex::new(
            Vec::<(String, serde_json::Value)>::new(),
        ));
        let app = Router::new()
            .route(
                "/v1/questions",
                get(|| async { Json(serde_json::json!([])) }),
            )
            .route(
                "/v1/permissions",
                get(move || {
                    let request = request.clone();
                    async move { Json(vec![request]) }
                }),
            )
            .route(
                "/v1/permissions/{id}",
                axum::routing::post({
                    let replies = replies.clone();
                    move |Path(id): Path<String>, Json(body): Json<serde_json::Value>| async move {
                        replies.lock().unwrap().push((id, body));
                        axum::http::StatusCode::NO_CONTENT
                    }
                }),
            )
            .fallback(|| async { axum::http::StatusCode::NO_CONTENT });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = haarness_tui::api::ApiClient::new(&url, "token").unwrap();
        // Another client may answer: a scheduled run waits for it.
        RunWatch {
            approver: Approver::OtherClients,
            yolo: true,
            auto: false,
            json: false,
            refusals: std::sync::Mutex::default(),
            progress: std::sync::OnceLock::new(),
            activity: None,
        }
        .answer(&client, root)
        .await
        .unwrap();
        assert!(replies.lock().unwrap().is_empty());
        let error = RunWatch {
            approver: Approver::Nobody,
            yolo: true,
            auto: false,
            json: false,
            refusals: std::sync::Mutex::default(),
            progress: std::sync::OnceLock::new(),
            activity: None,
        }
        .answer(&client, root)
        .await
        .unwrap_err()
        .to_string();
        assert_eq!(
            error,
            "Stopped: the agent asked to use https://mail.example.test in Chrome, which always needs a person. Answer in the TUI or Desktop, or allow the site under Settings → Browser → Chrome."
        );
        let replies = replies.lock().unwrap().clone();
        assert_eq!(replies.len(), 1, "{replies:?}");
        assert_eq!(
            replies[0].1["decision"],
            serde_json::to_value(haarness_protocol::PermissionReplyDecision::Reject).unwrap()
        );
        server.abort();
    }

    #[test]
    fn computer_use_approvals_say_what_the_agent_would_do_without_the_plumbing() {
        let thread = haarness_protocol::ThreadId::new();
        let mut pending: haarness_protocol::PendingPermissionInfo =
            serde_json::from_value(serde_json::json!({
                "permissionId": "p1",
                "operation": format!("computer:act:{thread}:com.apple.TextEdit"),
                "permission": "computer",
                "explicit": true,
                "detail": {"ref": "e1", "__mac": {"summary": "Click button \"Save\" in TextEdit", "asks": ["x"]}},
                "patterns": [format!("act:{thread}:com.apple.TextEdit")],
                "threadId": thread,
                "createdAt": "2026-11-07T00:00:00Z",
            }))
            .unwrap();
        assert_eq!(
            describe_permission(&pending),
            "click button \"Save\" in TextEdit"
        );
        assert_eq!(super::permission_arguments(&pending), vec!["  ref: e1"]);
        pending.detail = serde_json::json!({});
        assert_eq!(describe_permission(&pending), "use this Mac");
    }

    #[test]
    fn chrome_approvals_read_per_site_and_answer_for_this_chat_once_or_not() {
        let thread = ThreadId::new();
        let mut pending: haarness_protocol::PendingPermissionInfo =
            serde_json::from_value(serde_json::json!({
                "permissionId": "p",
                "operation": "multiple: …",
                "permission": "multiple",
                "explicit": true,
                "patterns": [
                    "browser:navigate:https://mail.example.test",
                    format!("browser_site:chrome-browsing:{thread}:https://mail.example.test"),
                    format!("browser_site:chrome-browsing:{thread}:https://www.mail.example.test"),
                ],
                "threadId": thread,
                "createdAt": "2026-10-12T00:00:00Z",
            }))
            .unwrap();
        assert_eq!(
            describe_permission(&pending),
            "use https://mail.example.test in Chrome and use https://www.mail.example.test in Chrome"
        );
        pending.permission = "browser_site".into();
        pending.patterns = vec![
            format!("chrome-scripts:{thread}:https://app.example.test"),
            format!("chrome-downloads:{thread}:https://app.example.test"),
            format!("chrome-uploads:{thread}:https://app.example.test"),
        ];
        assert_eq!(
            describe_permission(&pending),
            "run scripts on https://app.example.test in Chrome and send downloads from https://app.example.test in Chrome to the agent and upload files to https://app.example.test in Chrome"
        );
        assert_eq!(
            super::chrome_sites(&pending),
            vec!["https://app.example.test"]
        );
        // The terminal shows the call itself: here a script, after the lines
        // above, and never the server's own preparation.
        pending.detail = serde_json::json!({
            "tabID": "tab_1",
            "script": "fetch('/api/transfer', {method: 'POST'})\n  .then(r => r.json())\u{1b}[2K",
            "__browser": {"lease": "secret"},
        });
        assert_eq!(
            super::permission_arguments(&pending),
            vec![
                "  tabID: tab_1",
                "  script: fetch('/api/transfer', {method: 'POST'})",
                "      .then(r => r.json())\\u{1b}[2K",
            ]
        );
        pending.detail = serde_json::json!({
            "url": "https://bank.example/transfer?to=x&amount=9\u{202e}\u{061c}",
            "paths": ["report.pdf"],
            "text": "x".repeat(2_005),
        });
        let lines = super::permission_arguments(&pending);
        assert_eq!(
            lines[0],
            "  url: https://bank.example/transfer?to=x&amount=9\\u{202e}\\u{61c}"
        );
        assert_eq!(lines[1], "  paths: [\"report.pdf\"]");
        assert!(
            lines[2].ends_with("x… (5 more characters not shown)"),
            "{}",
            lines[2]
        );
        assert_eq!(lines.len(), 3);
        assert!(matches!(
            super::explicit_answer("y\n"),
            super::PermissionReplyDecision::Always
        ));
        assert!(matches!(
            super::explicit_answer(" O "),
            super::PermissionReplyDecision::Once
        ));
        assert!(matches!(
            super::explicit_answer("\n"),
            super::PermissionReplyDecision::Reject
        ));
        assert!(matches!(
            super::explicit_answer("always"),
            super::PermissionReplyDecision::Reject
        ));
    }

    /// A workflow's agents ask at any moment. A request that shows up while
    /// a `--yolo` run with nobody at the terminal is answering must be
    /// approved, never refused with "run again with --yolo".
    #[tokio::test]
    async fn a_yolo_run_approves_a_request_that_arrives_while_it_answers() {
        use axum::{Json, Router, extract::Path, routing::get};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let root = ThreadId::new();
        let request = haarness_protocol::PendingPermissionInfo {
            allow_always: None,
            explicit: false,
            repository_scope: None,
            permission_id: "late".into(),
            operation: "external_directory:/outside".into(),
            detail: serde_json::Value::Null,
            script: None,
            permission: "external_directory".into(),
            patterns: vec!["/outside".into()],
            always_patterns: vec!["/outside".into()],
            thread_id: ThreadId::new(),
            root_thread_id: Some(root),
            turn_id: None,
            agent: Some("w1".into()),
            call_id: None,
            created_at: chrono::Utc::now(),
            review: None,
            hook_asked: false,
            hook_reason: None,
        };
        // The first listing is empty; the agent's request lands right after.
        let listings = Arc::new(AtomicUsize::new(0));
        let replies = Arc::new(std::sync::Mutex::new(
            Vec::<(String, serde_json::Value)>::new(),
        ));
        let app = Router::new()
            .route(
                "/v1/questions",
                get(|| async { Json(serde_json::json!([])) }),
            )
            .route(
                "/v1/permissions",
                get({
                    let listings = listings.clone();
                    move || async move {
                        let first = listings.fetch_add(1, Ordering::SeqCst) == 0;
                        Json(if first {
                            Vec::new()
                        } else {
                            vec![request.clone()]
                        })
                    }
                }),
            )
            .route(
                "/v1/permissions/{id}",
                axum::routing::post({
                    let replies = replies.clone();
                    move |Path(id): Path<String>, Json(body): Json<serde_json::Value>| async move {
                        replies.lock().unwrap().push((id, body));
                        axum::http::StatusCode::NO_CONTENT
                    }
                }),
            )
            .fallback(|| async { axum::http::StatusCode::NO_CONTENT });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = haarness_tui::api::ApiClient::new(&url, "token").unwrap();
        let watch = RunWatch {
            approver: Approver::Nobody,
            yolo: true,
            auto: false,
            json: false,
            refusals: std::sync::Mutex::default(),
            progress: std::sync::OnceLock::new(),
            activity: None,
        };

        watch.answer(&client, root).await.unwrap();
        watch.answer(&client, root).await.unwrap();
        let replies = replies.lock().unwrap().clone();
        assert_eq!(replies.len(), 1, "{replies:?}");
        assert_eq!(replies[0].0, "late");
        assert_eq!(
            replies[0].1["decision"],
            serde_json::to_value(haarness_protocol::PermissionReplyDecision::Once).unwrap()
        );
        server.abort();
    }

    #[test]
    fn cli_errors_name_the_flag_or_value_at_fault() {
        assert_eq!(
            super::parse_listen_host("localhost"),
            Ok(IpAddr::from([127, 0, 0, 1]))
        );
        assert_eq!(super::parse_listen_host("::1"), Ok("::1".parse().unwrap()));
        assert!(super::parse_listen_host("example.test").is_err());
        assert_eq!(
            super::worktree_flag_words(haarness_workspaces::WorkspaceError::Invalid(
                "reset requires confirm=true because it moves the worktree branch".into()
            ))
            .to_string(),
            "reset requires --confirm because it moves the worktree branch"
        );
        let error = super::asset_body(None, None, "agent prompt", "--prompt").unwrap_err();
        assert_eq!(
            error.to_string(),
            "provide the agent prompt with --prompt or --file"
        );
        let missing =
            std::env::temp_dir().join(format!("haarness-missing-{}", uuid::Uuid::now_v7()));
        let error =
            super::remove_managed_asset(&missing.join("x.md"), false, "custom agent named 'x'")
                .unwrap_err()
                .to_string();
        assert!(
            error.starts_with("There is no custom agent named 'x' in "),
            "{error}"
        );
    }

    #[test]
    fn auth_keys_are_trimmed_refused_when_empty_and_tied_to_a_known_provider() {
        assert_eq!(
            super::read_api_key("openai", Some(" sk-test \n".into())).unwrap(),
            "sk-test"
        );
        assert_eq!(
            super::read_api_key("openai", Some("  ".into()))
                .unwrap_err()
                .to_string(),
            "No key entered; nothing was stored."
        );
        let root = std::env::temp_dir().join(format!("haarness-auth-ids-{}", uuid::Uuid::now_v7()));
        let paths = Paths::new(Some(&root)).unwrap();
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let known = |id: &str| {
            super::known_auth_provider(&paths, &workspace, false, id)
                .map_err(|error| error.to_string())
        };
        assert_eq!(known("openai"), Ok("openai".into()));
        assert_eq!(known("together"), Ok("togetherai".into()));
        assert!(
            known("nopeprovider")
                .unwrap_err()
                .starts_with("Unknown provider nopeprovider.")
        );
        std::fs::create_dir_all(paths.config_dir()).unwrap();
        std::fs::write(
            paths.config_dir().join("haarness.json"),
            r#"{"providers":{"company":{"protocol":"anthropic-messages","base_url":"https://models.example.test/v1"}}}"#,
        )
        .unwrap();
        assert_eq!(known("company"), Ok("company".into()));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn permission_prompts_read_as_what_the_agent_wants() {
        let mut pending: haarness_protocol::PendingPermissionInfo =
            serde_json::from_value(serde_json::json!({
                "permissionId": "p",
                "operation": "external_directory:/tmp/x/*",
                "permission": "external_directory",
                "patterns": ["/tmp/x/*"],
                "detail": {"path": "/tmp/x/outside.txt", "content": "secret"},
                "threadId": uuid::Uuid::now_v7(),
                "createdAt": "2026-10-11T00:00:00Z",
            }))
            .unwrap();
        assert_eq!(
            describe_permission(&pending),
            "reach outside the project (/tmp/x/outside.txt)"
        );
        pending.permission = "bash".into();
        pending.detail = serde_json::json!({"command": "git push"});
        assert_eq!(describe_permission(&pending), "run a command (git push)");
        pending.permission = "agent_switch".into();
        pending.patterns = vec!["01a1:706c616e".into()];
        pending.detail =
            serde_json::json!({"agent": "plan", "__agentSwitch": {"threadId": "01a1"}});
        assert_eq!(describe_permission(&pending), "switch agents (plan)");
        pending.permission = "media_generate".into();
        pending.patterns = vec!["image:generate".into()];
        pending.detail = serde_json::json!({"prompt": "a lighthouse"});
        assert_eq!(
            describe_permission(&pending),
            "generate an image or video (image:generate)"
        );
        // What a run prints of the agent's command is safe to print.
        pending.permission = "bash".into();
        pending.patterns = Vec::new();
        pending.detail = serde_json::json!({"command": "rm -rf x\u{1b}[2J\u{202e}\nok"});
        let printed = printed_request(&pending);
        assert!(
            !printed.contains(['\u{1b}', '\u{202e}', '\n']),
            "{printed:?}"
        );
        assert!(
            printed.contains("rm -rf x\\u{1b}[2J\\u{202e}\\u{a}ok"),
            "{printed:?}"
        );
    }

    #[test]
    fn a_refused_run_names_the_rule_that_would_allow_it() {
        let mut pending: haarness_protocol::PendingPermissionInfo =
            serde_json::from_value(serde_json::json!({
                "permissionId": "p",
                "operation": "bash:git push origin main",
                "permission": "bash",
                "patterns": ["git push origin main"],
                "alwaysPatterns": ["bash:git push *"],
                "detail": {"command": "git push origin main"},
                "threadId": uuid::Uuid::now_v7(),
                "createdAt": "2026-10-16T00:00:00Z",
            }))
            .unwrap();
        assert_eq!(
            allow_rule_example(&pending).as_deref(),
            Some(r#"{"permission":{"bash":{"git push *":"allow"}}}"#)
        );
        // Several rules, and quotes, come out as valid configuration.
        pending.always_patterns = vec![
            "external_directory:/data/\"x\"/*".into(),
            "read:/data/\"x\"/a.txt".into(),
        ];
        let rule: serde_json::Value =
            serde_json::from_str(&allow_rule_example(&pending).unwrap()).unwrap();
        assert_eq!(
            rule,
            serde_json::json!({"permission": {
                "external_directory": {"/data/\"x\"/*": "allow"},
                "read": {"/data/\"x\"/a.txt": "allow"},
            }})
        );
        // Without remembered rules, the asked patterns stand in.
        pending.always_patterns.clear();
        assert_eq!(
            allow_rule_example(&pending).as_deref(),
            Some(r#"{"permission":{"bash":{"git push origin main":"allow"}}}"#)
        );
        // An agent switch and the loop guard are not settled by a rule.
        for kind in ["agent_switch", "doom_loop"] {
            pending.always_patterns = vec![format!("{kind}:x")];
            assert_eq!(allow_rule_example(&pending), None, "{kind}");
        }
    }

    #[tokio::test]
    async fn busy_reused_session_does_not_replace_its_goal() {
        let (runtime, thread_id, root) = question_test_runtime().await;
        let (client, server) = run_client(&runtime, &root).await;
        runtime
            .goal_action(
                thread_id,
                GoalActionRequest::Set {
                    goal: "existing goal".into(),
                    token_budget: None,
                },
            )
            .await
            .unwrap();
        let turn = runtime
            .start_turn(
                thread_id,
                StartTurnRequest {
                    request_id: RequestId::new(),
                    text: "keep working".into(),
                    attachments: Vec::new(),
                    resources: Vec::new(),
                    synthetic: false,
                    auto_approve: false,
                    agent: Some("build".into()),
                    provider: Some("question-test".into()),
                    model: Some("question-test-1".into()),
                    reasoning_effort: None,
                    tools: None,
                    command: None,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let question = tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if let Some(question) = runtime.pending_questions().into_iter().next() {
                    break question;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("provider never asked the criteria question");

        let error = set_goal_for_run_client(&client, thread_id, "replacement goal".into())
            .await
            .unwrap_err();
        assert!(error.to_string().contains("current turn is still running"));
        assert_eq!(
            runtime.goal_state(thread_id).await.unwrap().unwrap().goal,
            "existing goal"
        );

        runtime
            .reply_question(
                &question.question_id,
                QuestionReply {
                    answer: "[]".into(),
                },
            )
            .unwrap();
        runtime
            .goal_action(thread_id, GoalActionRequest::Clear)
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if !matches!(
                    runtime.turn(turn.id).await.unwrap().status,
                    haarness_protocol::TurnStatus::Queued | haarness_protocol::TurnStatus::Running
                ) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("turn did not stop after clearing the goal");
        server.shutdown().await.unwrap();
        drop(runtime);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn workflow_commands_accept_model_defaults() {
        let cli = Cli::try_parse_from([
            "haarness",
            "workflow",
            "run",
            "release",
            "--agent",
            "review",
            "--model",
            "anthropic/claude-opus-4-1",
            "--variant",
            "high",
        ])
        .unwrap();
        let Some(Command::Workflow {
            command:
                super::WorkflowCommand::Run {
                    agent,
                    model,
                    variant,
                    ..
                },
        }) = cli.command
        else {
            panic!("expected workflow run command");
        };
        assert_eq!(agent.as_deref(), Some("review"));
        assert_eq!(model.as_deref(), Some("anthropic/claude-opus-4-1"));
        assert_eq!(variant.as_deref(), Some("high"));
    }

    #[test]
    fn run_accepts_direct_workflow_and_repeated_arguments() {
        let cli = Cli::try_parse_from([
            "haarness",
            "run",
            "summarize",
            "changes",
            "--workflow",
            "release",
            "--workflow-arg",
            "base=main",
            "--workflow-arg",
            "dryRun=true",
            "--variant",
            "high",
        ])
        .unwrap();
        let Some(Command::Run(args)) = cli.command else {
            panic!("expected run command");
        };
        assert_eq!(args.workflow.as_deref(), Some("release"));
        assert_eq!(args.workflow_args, ["base=main", "dryRun=true"]);
        assert_eq!(args.variant.as_deref(), Some("high"));
        assert_eq!(args.prompt.join(" "), "summarize changes");
    }

    #[test]
    fn editor_scratch_files_are_not_runtime_sources() {
        let folder = std::path::Path::new(".haarness");
        for name in [
            ".haarness.json.swp",
            ".haarness.json.swo",
            ".haarness.json.swx",
            "haarness.json~",
            "4913",
            ".#haarness.json",
            "#haarness.json#",
            "haarness.json___jb_tmp___",
            "haarness.json___jb_old___",
            ".DS_Store",
            "node_modules",
            // A round of automatic updates reloads nothing by itself.
            "marketplace/.auto-update-checked",
        ] {
            assert!(super::ignored_source(&folder.join(name)), "{name}");
        }
        for name in [
            "haarness.json",
            "AGENTS.md",
            "notes~draft.md",
            "#1 ideas.md",
            "swp.md",
            "marketplace/0193c1de-0000-7000-8000-000000000000.json",
        ] {
            assert!(!super::ignored_source(&folder.join(name)), "{name}");
        }
    }

    #[test]
    fn auth_reload_inputs_ignore_only_oauth_token_refreshes() {
        let inputs =
            |value: serde_json::Value| super::auth_reload_inputs(value.to_string().as_bytes());
        let oauth = |access: &str, account: &str| serde_json::json!({"type":"oauth","access":access,"refresh":format!("{access}-r"),"expires":7,"accountId":account});
        let api = |key: &str| serde_json::json!({"type":"api","key":key});
        let base = serde_json::json!({"openai": api("sk-1"), "anthropic": oauth("a1", "one")});
        let refreshed = serde_json::json!({"openai": api("sk-1"), "anthropic": oauth("a2", "one")});
        assert_eq!(inputs(base.clone()), inputs(refreshed));
        for changed in [
            serde_json::json!({"openai": api("sk-2"), "anthropic": oauth("a1", "one")}),
            serde_json::json!({"openai": api("sk-1"), "anthropic": oauth("a1", "two")}),
            serde_json::json!({"openai": api("sk-1")}),
            serde_json::json!({"openai": api("sk-1"), "anthropic": oauth("a1", "one"), "xai": "legacy"}),
        ] {
            assert_ne!(inputs(base.clone()), inputs(changed));
        }
        assert_eq!(super::auth_reload_inputs(b"{not json"), b"{not json");
    }

    #[test]
    fn claude_code_folders_are_watched_where_they_are_by_whose_toggles_cover_them() {
        let root =
            std::env::temp_dir().join(format!("haarness-claude-watch-{}", uuid::Uuid::now_v7()));
        let home = root.join("home");
        let project = root.join("project");
        fs::create_dir_all(project.join(".git")).unwrap();
        let every = super::ClaudeCodeCompatibility {
            enabled: None,
            instructions: Some(true),
            agents: Some(true),
            skills: Some(true),
            commands: Some(true),
        };
        let person_only = super::ClaudeCompat {
            person: every.clone(),
            project: super::ClaudeCodeCompatibility::default(),
        };
        assert_eq!(
            super::claude_watch_roots(&person_only, Some(&home), &project),
            [
                home.join(".claude/CLAUDE.md"),
                home.join(".claude/agents"),
                home.join(".claude/commands"),
                home.join(".claude/skills"),
            ]
        );
        let project_only = super::ClaudeCompat {
            person: super::ClaudeCodeCompatibility::default(),
            project: every,
        };
        let roots = super::claude_watch_roots(&project_only, Some(&home), &project);
        assert!(
            roots.iter().all(|root| root.starts_with(&project)),
            "{roots:?}"
        );
        for expected in [
            "CLAUDE.md",
            ".claude/CLAUDE.md",
            ".claude/agents",
            ".claude/skills",
        ] {
            assert!(roots.contains(&project.join(expected)), "{expected}");
        }
        assert!(
            super::claude_watch_roots(&super::ClaudeCompat::default(), Some(&home), &project)
                .is_empty()
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn agent_definition_edits_are_told_apart_from_other_sources() {
        let root = std::env::temp_dir().join(format!(
            "haarness-agent-fingerprint-{}",
            uuid::Uuid::now_v7()
        ));
        let config_dir = root.join("config");
        let workspace = root.join("workspace");
        let agents = workspace.join(".haarness/agents");
        fs::create_dir_all(&agents).unwrap();
        fs::create_dir_all(&config_dir).unwrap();
        let paths = Paths {
            root: Some(root.clone()),
            data: root.join("data"),
            cache: root.join("cache"),
            database: root.join("data/haarness.db"),
            auth: config_dir.join("auth.json"),
            runtime: root.join("cache/runtime.json"),
            server_lock: root.join("cache/server.lock"),
            skills: root.join("data/skills"),
            config: config_dir.join("config.toml"),
            workspace_id: None,
        };
        fs::write(
            agents.join("reviewer.md"),
            "---\ndescription: r\n---\nReview.\n",
        )
        .unwrap();
        let watch = super::ReloadWatch::from_layers(&super::asset_layers(&paths, &workspace, true));
        assert!(watch.agent_directories.contains(&agents), "{watch:?}");
        let mut digests = super::SourceDigests::default();
        let mut fingerprint = || {
            super::runtime_source_fingerprint_for(
                &paths,
                &workspace,
                true,
                &root.join("memory"),
                &watch,
                &mut digests,
            )
            .unwrap()
        };
        let baseline = fingerprint();
        // Editing, adding and removing agent files changes only `all`.
        fs::write(
            agents.join("reviewer.md"),
            "---\ndescription: r\n---\nReview more.\n",
        )
        .unwrap();
        fs::write(
            agents.join("writer.md"),
            "---\ndescription: w\n---\nWrite.\n",
        )
        .unwrap();
        let edited = fingerprint();
        assert_ne!(edited.all, baseline.all);
        assert_eq!(edited.without_agents, baseline.without_agents);
        fs::remove_file(agents.join("writer.md")).unwrap();
        assert_eq!(fingerprint().without_agents, baseline.without_agents);
        // Anything else changes both.
        fs::write(workspace.join("AGENTS.md"), "Use tabs.\n").unwrap();
        let instructions = fingerprint();
        assert_ne!(instructions.without_agents, baseline.without_agents);
        fs::create_dir_all(workspace.join(".haarness/skills/s")).unwrap();
        fs::write(
            workspace.join(".haarness/skills/s/SKILL.md"),
            "---\nname: s\ndescription: s\n---\nDo s.\n",
        )
        .unwrap();
        assert_ne!(fingerprint().without_agents, instructions.without_agents);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn source_fingerprint_follows_content_not_metadata_or_scratch_files() {
        let root =
            std::env::temp_dir().join(format!("haarness-fingerprint-{}", uuid::Uuid::now_v7()));
        let config_dir = root.join("config");
        let workspace = root.join("workspace");
        fs::create_dir_all(workspace.join(".haarness")).unwrap();
        fs::create_dir_all(&config_dir).unwrap();
        let paths = Paths {
            root: Some(root.clone()),
            data: root.join("data"),
            cache: root.join("cache"),
            database: root.join("data/haarness.db"),
            auth: config_dir.join("auth.json"),
            runtime: root.join("cache/runtime.json"),
            server_lock: root.join("cache/server.lock"),
            skills: root.join("data/skills"),
            config: config_dir.join("config.toml"),
            workspace_id: None,
        };
        let agents = workspace.join("AGENTS.md");
        fs::write(&agents, "Use tabs.\n").unwrap();
        fs::write(
            workspace.join(".haarness/haarness.json"),
            r#"{"model":"echo/echo-1"}"#,
        )
        .unwrap();
        let auth = |access: &str, account: &str| {
            serde_json::json!({"anthropic":{"type":"oauth","access":access,"refresh":access,"expires":1,"accountId":account}})
                .to_string()
        };
        fs::write(&paths.auth, auth("first", "one")).unwrap();
        let mut digests = super::SourceDigests::default();
        let mut fingerprint = || {
            super::runtime_source_fingerprint_for(
                &paths,
                &workspace,
                true,
                &root.join("memory"),
                &super::ReloadWatch::default(),
                &mut digests,
            )
            .unwrap()
        };
        let baseline = fingerprint();
        // Same content with new timestamps, an editor's scratch files next to
        // the config, and an OAuth token refresh: nothing a reload reads.
        std::thread::sleep(Duration::from_millis(20));
        fs::write(&agents, "Use tabs.\n").unwrap();
        for scratch in [
            ".haarness.json.swp",
            "haarness.json~",
            "4913",
            "#haarness.json#",
        ] {
            fs::write(workspace.join(".haarness").join(scratch), "scratch").unwrap();
        }
        fs::write(&paths.auth, auth("second", "one")).unwrap();
        assert_eq!(fingerprint(), baseline);
        fs::write(&agents, "Use spaces.\n").unwrap();
        let edited = fingerprint();
        assert_ne!(edited, baseline);
        fs::write(&paths.auth, auth("second", "two")).unwrap();
        assert_ne!(fingerprint(), edited);
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn mcp_cli_sees_configured_servers() {
        let root = std::env::temp_dir().join(format!("haarness-mcp-cli-{}", uuid::Uuid::now_v7()));
        let config_dir = root.join("config");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(
            config_dir.join("config.toml"),
            "[mcp.demo]\ntransport = \"stdio\"\ncommand = \"true\"\nenabled = false\n",
        )
        .unwrap();
        let paths = Paths {
            root: Some(root.clone()),
            data: root.join("data"),
            cache: root.join("cache"),
            database: root.join("data/haarness.db"),
            auth: config_dir.join("auth.json"),
            runtime: root.join("cache/runtime.json"),
            server_lock: root.join("cache/server.lock"),
            skills: root.join("data/skills"),
            config: config_dir.join("config.toml"),
            workspace_id: None,
        };

        let registry = configured_mcp(&paths, &root, false).await.unwrap();
        let servers = haarness_core::McpRegistry::list(registry.as_ref())
            .await
            .unwrap();
        assert!(
            servers
                .iter()
                .any(|server| server.name == "demo" && server.status == "disabled"),
            "expected the configured demo server, got {servers:?}"
        );

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn typed_and_legacy_credentials_are_both_resolved() {
        let credentials: BTreeMap<String, serde_json::Value> = serde_json::from_str(
            r#"{
                "openai": {"type": "api", "key": "typed"},
                "anthropic": "legacy",
                "chatgpt": {"type": "oauth", "access": "a", "refresh": "r", "expires": 0}
            }"#,
        )
        .unwrap();

        let resolved = resolved_credentials(&credentials);
        assert_eq!(resolved.get("openai").map(String::as_str), Some("typed"));
        assert_eq!(
            resolved.get("anthropic").map(String::as_str),
            Some("legacy")
        );
        // OAuth records carry no bare API key; adapters consume them directly.
        assert!(!resolved.contains_key("chatgpt"));
    }

    #[test]
    fn new_credentials_use_haarness_style_typed_records() {
        assert_eq!(
            serde_json::to_value(Credential::api("secret".into())).unwrap(),
            serde_json::json!({"type": "api", "key": "secret"})
        );
    }

    #[test]
    fn permission_config_compiles_to_ordered_rules() {
        use haarness_core::PermissionDecision;
        let map: toml::Table = toml::from_str(
            r#"
            edit = "allow"
            "*" = "ask"
            [bash]
            "git status*" = "allow"
            "git push*" = "deny"
        "#,
        )
        .unwrap();
        let rules = super::compile_permissions(&map).unwrap();
        let patterns: Vec<_> = rules.iter().map(|rule| rule.pattern.as_str()).collect();
        // String entries compile first, pattern tables after — so specific
        // patterns win under last-match-wins. The `"*"` catch-all reads
        // first, and the rest in the order written.
        assert_eq!(
            patterns,
            vec!["*", "edit:*", "bash:git status*", "bash:git push*"]
        );
        assert_eq!(rules[0].decision, PermissionDecision::Ask);
        assert_eq!(rules[3].decision, PermissionDecision::Deny);

        let bad: toml::Table = toml::from_str(r#"edit = "maybe""#).unwrap();
        assert!(super::compile_permissions(&bad).is_err());
        let upper: toml::Table = toml::from_str(r#"edit = "Deny""#).unwrap();
        assert_eq!(
            super::compile_permissions(&upper).unwrap()[0].decision,
            PermissionDecision::Deny
        );
    }

    #[test]
    fn an_agent_permission_flag_reads_in_any_letter_case() {
        use haarness_core::PermissionDecision;
        let rules =
            super::parse_agent_permissions(&["edit:*=Deny".into(), "bash:*=ASK".into()]).unwrap();
        let decisions: Vec<_> = rules
            .iter()
            .map(|rule| (rule.pattern.as_str(), rule.decision))
            .collect();
        assert_eq!(
            decisions,
            vec![
                ("edit:*", PermissionDecision::Deny),
                ("bash:*", PermissionDecision::Ask)
            ]
        );
        assert!(super::parse_agent_permissions(&["edit:*=dney".into()]).is_err());
    }

    #[test]
    fn toml_permission_rules_apply_in_the_order_they_are_written() {
        use haarness_core::{PermissionDecision, PermissionEngine};
        let engine = |text: &str| {
            let config: FileConfig = toml::from_str(text).unwrap();
            PermissionEngine::new(
                super::compile_permissions(config.permissions.as_ref().unwrap()).unwrap(),
            )
        };
        // Sorted, `git push --force*` would come first (a space sorts
        // before `*`) and the broader allow after it would win.
        let written = engine(
            r#"
            [permissions.bash]
            "git push*" = "allow"
            "git push --force*" = "deny"
        "#,
        );
        assert_eq!(
            written.evaluate("bash:git push --force origin main"),
            PermissionDecision::Deny
        );
        assert_eq!(
            written.evaluate("bash:git push origin main"),
            PermissionDecision::Allow
        );
        // A `"*"` catch-all reads first wherever it is written, as sorting
        // put it: it never overrides the rules written before it.
        let last = engine(
            r#"
            [permissions.bash]
            "echo secret*" = "deny"
            "*" = "allow"
        "#,
        );
        assert_eq!(
            last.evaluate("bash:echo secret x"),
            PermissionDecision::Deny
        );
        assert_eq!(last.evaluate("bash:echo plain"), PermissionDecision::Allow);
        let tool_wide = engine(
            r#"
            [permissions]
            bash = "ask"
            "*" = "allow"
        "#,
        );
        assert_eq!(tool_wide.evaluate("bash:echo hi"), PermissionDecision::Ask);
        assert_eq!(tool_wide.evaluate("edit:x"), PermissionDecision::Allow);
        let asks = engine(
            r#"
            [permissions.bash]
            "echo hi*" = "allow"
            "*" = "ask"
        "#,
        );
        assert_eq!(
            asks.evaluate("bash:echo hi there"),
            PermissionDecision::Allow
        );
    }

    #[test]
    fn config_merges_global_then_trusted_project() {
        let root = std::env::temp_dir().join(format!("haarness-config-{}", uuid::Uuid::now_v7()));
        let config_dir = root.join("config");
        let workspace = root.join("ws");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::create_dir_all(workspace.join(".haarness")).unwrap();
        std::fs::write(
            config_dir.join("config.toml"),
            "[defaults]\nprovider = \"openai\"\nmodel = \"gpt-5.4\"\nultracode = false\n[permissions]\nedit = \"ask\"\n[tool_availability]\nwebfetch = false\nsession_manage = false\n[lazy_tools]\nmode = \"auto\"\nmin_saved_tokens = 3000\npin = [\"mcp__github__*\"]\n[lsp]\nenabled = true\nbuiltins = true\n[formatter]\nenabled = false\n[experimental.goal_harness]\ntoken_budget = 40000\nmax_turns = 20\n",
        )
        .unwrap();
        std::fs::write(
            workspace.join(".haarness/config.toml"),
            "[defaults]\nmodel = \"gpt-5.4-mini\"\nultracode = true\n[permissions.bash]\n\"ls*\" = \"allow\"\n[tools]\nmax_rounds = 8\n[tool_availability]\nwebfetch = true\nmemory_save = false\n[lazy_tools]\nmode = \"always\"\nmin_saved_tokens = 1000\npin = [\"session_*\"]\n[lsp]\nenabled = false\n[formatter]\nenabled = true\nbuiltins = false\n[experimental.goal_harness]\nmax_turns = 6\n",
        )
        .unwrap();
        let paths = Paths {
            root: Some(root.clone()),
            data: root.join("data"),
            cache: root.join("cache"),
            database: root.join("data/haarness.db"),
            auth: config_dir.join("auth.json"),
            runtime: root.join("cache/runtime.json"),
            server_lock: root.join("cache/server.lock"),
            skills: root.join("data/skills"),
            config: config_dir.join("config.toml"),
            workspace_id: None,
        };

        let trusted = super::load_config(&paths, &workspace, true).unwrap();
        let defaults = trusted.defaults.clone().unwrap();
        assert_eq!(defaults.provider.as_deref(), Some("openai"));
        assert_eq!(
            defaults.model.as_deref(),
            Some("gpt-5.4-mini"),
            "project overrides global per key"
        );
        let runtime_config =
            super::runtime_config(&trusted, Vec::new(), Vec::new(), false).unwrap();
        assert_eq!(runtime_config.max_rounds, Some(8));
        assert_eq!(runtime_config.goal_token_budget, Some(40_000));
        assert_eq!(runtime_config.goal_max_turns, Some(6));
        assert!(runtime_config.default_ultracode);
        assert_eq!(runtime_config.base_rules.len(), 2);
        assert_eq!(
            runtime_config.tool_availability.get("webfetch"),
            Some(&true)
        );
        assert_eq!(
            runtime_config.tool_availability.get("session_manage"),
            Some(&false)
        );
        assert_eq!(
            runtime_config.tool_availability.get("memory_save"),
            Some(&false)
        );
        assert_eq!(
            runtime_config.lazy_tools.mode,
            haarness_protocol::LazyToolMode::Always
        );
        assert_eq!(runtime_config.lazy_tools.min_saved_tokens, 1_000);
        assert_eq!(runtime_config.lazy_tools.pin, ["session_*"]);
        assert!(!trusted.lsp.as_ref().unwrap().enabled);
        assert!(trusted.formatter.as_ref().unwrap().enabled);
        assert!(!trusted.formatter.as_ref().unwrap().builtins);

        let untrusted = super::load_config(&paths, &workspace, false).unwrap();
        assert_eq!(
            untrusted
                .defaults
                .as_ref()
                .and_then(|defaults| defaults.model.as_deref()),
            Some("gpt-5.4"),
            "untrusted project config must be ignored"
        );
        assert!(untrusted.tools.is_none());
        let untrusted_runtime =
            super::runtime_config(&untrusted, Vec::new(), Vec::new(), false).unwrap();
        assert_eq!(untrusted_runtime.goal_token_budget, Some(40_000));
        assert_eq!(untrusted_runtime.goal_max_turns, Some(20));
        assert_eq!(
            untrusted_runtime.tool_availability.get("webfetch"),
            Some(&false)
        );
        assert_eq!(
            untrusted_runtime.lazy_tools.mode,
            haarness_protocol::LazyToolMode::Auto
        );
        assert_eq!(untrusted_runtime.lazy_tools.min_saved_tokens, 3_000);
        assert_eq!(untrusted_runtime.lazy_tools.pin, ["mcp__github__*"]);
        assert!(untrusted.lsp.as_ref().unwrap().enabled);
        assert!(!untrusted.formatter.as_ref().unwrap().enabled);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn language_tooling_toml_supports_custom_and_per_entry_disable_controls() {
        let config: super::FileConfig = toml::from_str(
            r#"
            [lsp]
            enabled = true
            builtins = true

            [lsp.servers.rust]
            enabled = false

            [lsp.servers.acme]
            command = ["acme-lsp", "--stdio"]
            extensions = [".acme"]

            [lsp.servers.acme.language_ids]
            acme = "acme-language"

            [formatter]
            enabled = true
            builtins = true

            [formatter.formatters.prettier]
            enabled = false

            [formatter.formatters.acme]
            command = ["acme-format", "$FILE"]
            extensions = [".acme"]
            "#,
        )
        .unwrap();
        let lsp = config.lsp.unwrap();
        assert!(!lsp.servers["rust"].enabled);
        assert_eq!(lsp.servers["acme"].command[0], "acme-lsp");
        assert_eq!(lsp.servers["acme"].language_ids["acme"], "acme-language");
        let formatter = config.formatter.unwrap();
        assert!(formatter.enabled);
        assert!(!formatter.formatters["prettier"].enabled);
        assert_eq!(formatter.formatters["acme"].command[0], "acme-format");
    }

    #[test]
    fn goal_harness_toml_rejects_zero_limits() {
        let config: super::FileConfig =
            toml::from_str("[experimental.goal_harness]\ntoken_budget = 0\nmax_turns = 1\n")
                .unwrap();
        assert!(super::runtime_config(&config, Vec::new(), Vec::new(), false).is_err());
    }

    #[test]
    fn lazy_tool_toml_rejects_zero_threshold() {
        let config: super::FileConfig =
            toml::from_str("[lazy_tools]\nmin_saved_tokens = 0\n").unwrap();
        assert!(super::runtime_config(&config, Vec::new(), Vec::new(), false).is_err());
    }

    #[test]
    fn compaction_toml_validates_threshold_and_retained_turns() {
        for source in [
            "[compaction]\nthreshold = 0\n",
            "[compaction]\nthreshold = 1.01\n",
            "[compaction]\ntail_turns = 0\n",
            "[compaction]\npreserve_recent_tokens = 0\n",
        ] {
            let config: super::FileConfig = toml::from_str(source).unwrap();
            assert!(
                super::runtime_config(&config, Vec::new(), Vec::new(), false).is_err(),
                "accepted unsafe compaction config: {source}"
            );
        }
        let config: super::FileConfig = toml::from_str(
            "[compaction]\nenabled = false\nthreshold = 0.9\nreserve_output = 4096\ntail_turns = 3\npreserve_recent_tokens = 12000\n",
        )
        .unwrap();
        let runtime = super::runtime_config(&config, Vec::new(), Vec::new(), false).unwrap();
        assert!(!runtime.compaction.enabled);
        assert!((runtime.compaction.threshold - 0.9).abs() < f64::EPSILON);
        assert_eq!(runtime.compaction.reserve_output, Some(4096));
        assert_eq!(runtime.compaction.tail_turns, 3);
        assert_eq!(runtime.compaction.preserve_recent_tokens, 12_000);
    }

    #[test]
    fn json_goal_harness_defaults_feed_runtime_config() {
        let mut config = super::FileConfig::default();
        let layers = super::jsonconfig::JsonLayers {
            goal_token_budget: Some(24_000),
            goal_max_turns: Some(9),
            ..Default::default()
        };
        super::apply_json_goal_config(&mut config, &layers);
        let runtime = super::runtime_config(&config, Vec::new(), Vec::new(), false).unwrap();
        assert_eq!(runtime.goal_token_budget, Some(24_000));
        assert_eq!(runtime.goal_max_turns, Some(9));
    }

    #[test]
    fn a_provider_s_context_window_of_0_counts_as_unknown() {
        let config: super::FileConfig = toml::from_str(
            r#"
            [providers.zero]
            base_url = "http://127.0.0.1:9999/v1"
            requires_auth = false
            context_window = 0

            [providers.given]
            base_url = "http://127.0.0.1:9998/v1"
            requires_auth = false
            context_window = 65536
        "#,
        )
        .unwrap();
        let (instances, _) = super::provider_instances(
            &config,
            &std::collections::HashMap::new(),
            &crate::key_addresses::KeyFence::default(),
        );
        let window = |id: &str| {
            let Some(haarness_providers::ProviderInstance::OpenAiChatCompletions(instance)) =
                instances.iter().find(|instance| instance.id() == id)
            else {
                panic!("{id} must use Chat Completions")
            };
            instance.model_defaults.context_window
        };
        assert_eq!(window("zero"), None);
        assert_eq!(window("given"), Some(65_536));
    }

    #[tokio::test]
    async fn a_provider_s_output_limit_of_0_is_never_listed_or_sent_as_0() {
        use futures::StreamExt as _;
        use haarness_providers::ProviderInstance;
        // Each endpoint keeps what it was sent and refuses it.
        let bodies = std::sync::Arc::new(std::sync::Mutex::new(Vec::<serde_json::Value>::new()));
        let record = {
            let bodies = bodies.clone();
            move |axum::Json(body): axum::Json<serde_json::Value>| async move {
                bodies.lock().unwrap().push(body);
                axum::http::StatusCode::BAD_REQUEST
            }
        };
        let app = axum::Router::new()
            .route("/v1/chat/completions", axum::routing::post(record.clone()))
            .route("/gateway/v1/messages", axum::routing::post(record));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let config: super::FileConfig = toml::from_str(&format!(
            r#"
            [providers.zero]
            base_url = "http://{address}/v1"
            requires_auth = false
            models = ["local-model"]
            max_output_tokens = 0

            [providers.given]
            base_url = "http://{address}/v1"
            requires_auth = false
            models = ["local-model"]
            max_output_tokens = 4096

            [providers.catalogued]
            base_url = "http://{address}/v1"
            requires_auth = false
            models = ["gpt-5.4"]
            max_output_tokens = 0

            [providers.catalogued-plain]
            base_url = "http://{address}/v1"
            requires_auth = false
            models = ["gpt-5.4"]

            [providers.gateway]
            protocol = "anthropic-messages"
            base_url = "http://{address}/gateway/v1"
            requires_auth = false
            models = ["gateway-model"]
            max_output_tokens = 0
        "#
        ))
        .unwrap();
        let (instances, _) = super::provider_instances(
            &config,
            &std::collections::HashMap::new(),
            &crate::key_addresses::KeyFence::default(),
        );
        let provider = |id: &str| -> std::sync::Arc<dyn haarness_core::ModelProvider> {
            match instances
                .iter()
                .find(|instance| instance.id() == id)
                .cloned()
            {
                Some(ProviderInstance::OpenAiChatCompletions(instance)) => {
                    std::sync::Arc::new(haarness_providers::OpenAiCompatibleProvider::new(instance))
                }
                Some(ProviderInstance::AnthropicMessages(instance)) => {
                    std::sync::Arc::new(haarness_providers::AnthropicProvider::new(instance))
                }
                _ => panic!("{id} must be configured"),
            }
        };
        // The body of the request the provider `id` sends for one message.
        let sent = async |id: &str, effort: Option<&str>| {
            let provider = provider(id);
            let request = haarness_core::ProviderRequest {
                model: provider.info().models[0].id.clone(),
                system: "Be brief.".into(),
                messages: vec![haarness_core::ProviderMessage::Text {
                    role: "user".into(),
                    content: "hi".into(),
                }],
                tools: Vec::new(),
                reasoning_effort: effort.map(str::to_owned),
                parameters: haarness_core::RequestParameters::default(),
                output_schema: None,
            };
            if let Ok(stream) = provider
                .stream(request, tokio_util::sync::CancellationToken::new())
                .await
            {
                stream.collect::<Vec<_>>().await;
            }
            bodies.lock().unwrap().drain(..).next().unwrap()
        };
        // No app shows an output limit of 0, and a Chat Completions request
        // then carries none, even for a model the catalog gives a limit.
        let limit = |id: &str| provider(id).info().models[0].max_output_tokens;
        assert_eq!(limit("zero"), None);
        assert!(sent("zero", None).await.get("max_tokens").is_none());
        assert_eq!(limit("given"), Some(4096));
        assert_eq!(sent("given", None).await["max_tokens"], 4096);
        let catalogued = limit("catalogued-plain").expect("the catalog lists a limit");
        assert_eq!(
            sent("catalogued-plain", None).await["max_tokens"],
            catalogued
        );
        assert_eq!(limit("catalogued"), None);
        assert!(sent("catalogued", None).await.get("max_tokens").is_none());
        // Claude always gets a limit: thinking keeps the usual room for the
        // answer after it, not the least Claude allows.
        assert_eq!(limit("gateway"), None);
        assert_eq!(sent("gateway", Some("low")).await["max_tokens"], 8192);
        server.abort();
    }

    #[test]
    fn provider_sections_compile_to_instances_and_suppressions() {
        let config: super::FileConfig = toml::from_str(
            r#"
            [providers.groq]
            models = ["llama-3.3-70b"]

            [providers.together]
            models = ["zai-org/GLM-5.1"]

            [providers.mylocal]
            kind = "openai-compatible"
            base_url = "http://127.0.0.1:9999/v1"
            name = "My Local"
            requires_auth = false
            images = true
            tools = false
            context_window = 131072

            [providers.ollama]
            enabled = false

            [providers.broken]
            # no base_url and not a preset

            [providers.claude-gateway]
            protocol = "anthropic-messages"
            base_url = "https://models.example.test/anthropic/v1"
            models = ["claude-compatible-model"]
            headers = { X-Tenant = "commercial" }

            [providers.gemini-gateway]
            protocol = "gemini-generate-content"
            base_url = "https://models.example.test/gemini/v1beta"
            models = ["gemini-compatible-model"]
            video = true

            [providers.azure-gateway]
            protocol = "azure-openai"
            base_url = "https://example.openai.azure.com/openai/v1"
            models = ["deployment-name"]

            [providers.vertex-gateway]
            protocol = "google-vertex"
            base_url = "https://us-central1-aiplatform.googleapis.com/v1/projects/test/locations/us-central1/publishers/google"
            models = ["gemini-test"]

            [providers.copilot-gateway]
            protocol = "github-copilot"
            base_url = "https://api.githubcopilot.com"
            models = ["gpt-test"]

            [providers.bedrock-gateway]
            protocol = "amazon-bedrock"
            base_url = "https://bedrock-runtime.us-east-1.amazonaws.com"
            models = ["amazon.nova-test-v1:0"]

            [providers.badwire]
            protocol = "vendor-private-wire"
            base_url = "https://example.invalid"

            [providers.disconnected]
            base_url = "https://example.invalid/v1"

            [providers.autodiscover]
            base_url = "https://models.example.test/v1"
            server_output_limit = true

            [providers.badvideo]
            base_url = "https://example.invalid/v1"
            video = true
        "#,
        )
        .unwrap();
        let credentials =
            std::collections::HashMap::from([("autodiscover".to_owned(), "stored-key".to_owned())]);
        let (instances, disabled) = super::provider_instances(
            &config,
            &credentials,
            &crate::key_addresses::KeyFence::default(),
        );

        assert!(disabled.contains("ollama"));
        let groq = instances
            .iter()
            .find(|instance| instance.id() == "groq")
            .unwrap();
        let haarness_providers::ProviderInstance::OpenAiChatCompletions(groq) = groq else {
            panic!("Groq must use Chat Completions")
        };
        assert_eq!(groq.base_url, "https://api.groq.com/openai/v1");
        assert_eq!(groq.name, "Groq");
        assert_eq!(groq.models, vec!["llama-3.3-70b".to_owned()]);
        assert!(!groq.discover_models, "explicit model list is an allowlist");
        assert!(
            !groq.server_output_limit,
            "ordinary providers retain client defaults"
        );
        let haarness_providers::ProviderInstance::OpenAiChatCompletions(managed) = instances
            .iter()
            .find(|instance| instance.id() == "autodiscover")
            .unwrap()
        else {
            panic!("managed gateway must use Chat Completions")
        };
        assert!(managed.server_output_limit);
        assert!(managed.discover_models);
        assert!(
            groq.api_key.is_none(),
            "stored auth stays live in CredentialStore"
        );
        let together = instances
            .iter()
            .find(|instance| instance.id() == "together")
            .unwrap();
        let haarness_providers::ProviderInstance::OpenAiChatCompletions(together) = together else {
            panic!("Together must use Chat Completions")
        };
        assert_eq!(together.name, "Together AI");
        assert!(together.api_key.is_none());
        let local = instances
            .iter()
            .find(|instance| instance.id() == "mylocal")
            .unwrap();
        let haarness_providers::ProviderInstance::OpenAiChatCompletions(local) = local else {
            panic!("local endpoint must use Chat Completions")
        };
        assert_eq!(local.name, "My Local");
        assert!(local.api_key.is_none());
        assert!(local.assume_authenticated);
        assert!(local.discover_models);
        assert_eq!(local.model_defaults.images, Some(true));
        assert_eq!(local.model_defaults.tools, Some(false));
        assert_eq!(local.model_defaults.context_window, Some(131_072));
        let disconnected = instances
            .iter()
            .find(|instance| instance.id() == "disconnected")
            .unwrap();
        let haarness_providers::ProviderInstance::OpenAiChatCompletions(disconnected) =
            disconnected
        else {
            panic!("disconnected endpoint must use Chat Completions")
        };
        assert!(disconnected.api_key.is_none());
        assert!(
            !disconnected.discover_models,
            "keyless authenticated remotes must not make startup requests"
        );
        let autodiscover = instances
            .iter()
            .find(|instance| instance.id() == "autodiscover")
            .unwrap();
        let haarness_providers::ProviderInstance::OpenAiChatCompletions(autodiscover) =
            autodiscover
        else {
            panic!("autodiscovery endpoint must use Chat Completions")
        };
        assert!(autodiscover.api_key.is_none(), "stored auth stays live");
        assert!(
            autodiscover.discover_models,
            "stored auth enables startup discovery without freezing the credential"
        );
        assert!(
            !instances.iter().any(|instance| instance.id() == "broken"),
            "sections without a resolvable base_url are skipped"
        );
        assert!(!instances.iter().any(|instance| instance.id() == "badwire"));
        assert!(!instances.iter().any(|instance| instance.id() == "badvideo"));

        let anthropic = instances
            .iter()
            .find(|instance| instance.id() == "claude-gateway")
            .unwrap();
        let haarness_providers::ProviderInstance::AnthropicMessages(anthropic) = anthropic else {
            panic!("custom Anthropic transport was not retained")
        };
        assert_eq!(anthropic.models, ["claude-compatible-model"]);
        assert!(!anthropic.headers.is_empty());

        let gemini = instances
            .iter()
            .find(|instance| instance.id() == "gemini-gateway")
            .unwrap();
        let haarness_providers::ProviderInstance::GeminiGenerateContent(gemini) = gemini else {
            panic!("custom Gemini transport was not retained")
        };
        assert_eq!(gemini.model_defaults.video, Some(true));

        assert!(matches!(
            instances
                .iter()
                .find(|instance| instance.id() == "azure-gateway"),
            Some(haarness_providers::ProviderInstance::AzureOpenAi(_))
        ));
        assert!(matches!(
            instances
                .iter()
                .find(|instance| instance.id() == "vertex-gateway"),
            Some(haarness_providers::ProviderInstance::GoogleVertex(_))
        ));
        assert!(matches!(
            instances
                .iter()
                .find(|instance| instance.id() == "copilot-gateway"),
            Some(haarness_providers::ProviderInstance::GithubCopilot(_))
        ));
        assert!(matches!(
            instances
                .iter()
                .find(|instance| instance.id() == "bedrock-gateway"),
            Some(haarness_providers::ProviderInstance::AmazonBedrock(_))
        ));
    }

    #[test]
    fn unknown_credential_records_survive_round_trips() {
        let root = std::env::temp_dir().join(format!("haarness-auth-{}", uuid::Uuid::now_v7()));
        let config_dir = root.join("config");
        std::fs::create_dir_all(&config_dir).unwrap();
        let paths = Paths {
            root: Some(root.clone()),
            data: root.join("data"),
            cache: root.join("cache"),
            database: root.join("data/haarness.db"),
            auth: config_dir.join("auth.json"),
            runtime: root.join("cache/runtime.json"),
            server_lock: root.join("cache/server.lock"),
            skills: root.join("data/skills"),
            config: config_dir.join("config.toml"),
            workspace_id: None,
        };
        std::fs::write(
            &paths.auth,
            r#"{"future": {"type": "quantum", "blob": "opaque"}, "openai": {"type": "api", "key": "sk"}}"#,
        )
        .unwrap();

        let mut auth = super::read_auth(&paths).unwrap();
        auth.insert(
            "anthropic".into(),
            serde_json::to_value(Credential::api("k2".into())).unwrap(),
        );
        super::write_auth(&paths, &auth).unwrap();

        let reread = super::read_auth(&paths).unwrap();
        assert_eq!(
            reread.get("future"),
            Some(&serde_json::json!({"type": "quantum", "blob": "opaque"})),
            "unknown record types must survive a read-modify-write cycle"
        );
        assert!(reread.contains_key("anthropic"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn legacy_database_migration_is_consistent_and_never_overwrites() {
        let root =
            std::env::temp_dir().join(format!("haarness-db-migrate-{}", uuid::Uuid::now_v7()));
        let paths = Paths::new(Some(&root)).unwrap();
        let legacy = paths.data.join("haarness.db");
        {
            let connection = rusqlite::Connection::open(&legacy).unwrap();
            connection
                .pragma_update(None, "journal_mode", "WAL")
                .unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE proof(value TEXT); INSERT INTO proof VALUES('preserved');",
                )
                .unwrap();
        }
        let destination = root.join("data/workspaces/test/haarness.db");
        std::fs::create_dir_all(destination.parent().unwrap()).unwrap();
        migrate_legacy_workspace_database(&paths, &destination).unwrap();
        assert!(!legacy.exists());
        let value = rusqlite::Connection::open(&destination)
            .unwrap()
            .query_row("SELECT value FROM proof", [], |row| row.get::<_, String>(0))
            .unwrap();
        assert_eq!(value, "preserved");

        let second_legacy = rusqlite::Connection::open(&legacy).unwrap();
        second_legacy
            .execute_batch("CREATE TABLE retry(value TEXT); INSERT INTO retry VALUES('source');")
            .unwrap();
        drop(second_legacy);
        let error = migrate_legacy_workspace_database(&paths, &destination).unwrap_err();
        assert!(error.to_string().contains("refusing to overwrite"));
        assert!(legacy.exists(), "the retry source remains authoritative");
        let original = rusqlite::Connection::open(&destination)
            .unwrap()
            .query_row("SELECT value FROM proof", [], |row| row.get::<_, String>(0))
            .unwrap();
        assert_eq!(original, "preserved");
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn execution_settings_merge_per_field_and_validate() {
        let mut base: FileConfig =
            toml::from_str("[execution]\nshell_timeout_ms=0\nsubagent_concurrency=6\n").unwrap();
        let project: FileConfig = toml::from_str("[execution]\nsubagent_depth=3\n").unwrap();
        super::merge_file_config(&mut base, project);
        let config = super::runtime_config(&base, Vec::new(), Vec::new(), false).unwrap();
        assert_eq!(config.execution.shell_timeout_ms, 0);
        assert_eq!(config.execution.subagent_concurrency, 6);
        assert_eq!(config.execution.subagent_depth, 3);
    }

    /// A notice about the server goes to a person's terminal, but never while
    /// this process's TUI draws on it: the TUI restarts its server while open.
    #[test]
    fn server_notices_stay_off_a_terminal_the_tui_draws_on() {
        assert!(crate::notices_on_stderr(true, false));
        assert!(!crate::notices_on_stderr(true, true));
        assert!(!crate::notices_on_stderr(false, false));
    }

    #[test]
    fn a_server_reads_the_same_system_folder_whatever_way_it_is_written() {
        let root =
            std::env::temp_dir().join(format!("haarness-system-change-{}", uuid::Uuid::now_v7()));
        let team = root.join("team");
        std::fs::create_dir_all(&team).unwrap();
        let discovery = |base: Option<String>| crate::RuntimeDiscovery {
            url: "http://127.0.0.1:1".into(),
            token: "t".into(),
            pid: 7,
            workspace: None,
            executable_fingerprint: None,
            release_build: None,
            access_fingerprint: None,
            trace_endpoint: None,
            system_config_dir: base,
            started: None,
        };
        let same = Some(format!("{}/", team.display()));
        assert_eq!(
            crate::system_folder_change_from(Some(&team), &discovery(same)),
            None
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&team, root.join("link")).unwrap();
            let linked = Some(root.join("link").display().to_string());
            assert_eq!(
                crate::system_folder_change_from(Some(&team), &discovery(linked)),
                None
            );
        }
        assert_eq!(
            crate::system_folder_change_from(Some(&team), &discovery(None)).as_deref(),
            Some("reads no system folder")
        );
        let other = root.join("other").display().to_string();
        assert_eq!(
            crate::system_folder_change_from(Some(&team), &discovery(Some(other.clone()))),
            Some(format!("reads the system folder {other}"))
        );
        // A client without the variable never asks for a change.
        assert_eq!(
            crate::system_folder_change_from(None, &discovery(Some(other))),
            None
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_scheduled_run_ends_as_its_wait_and_its_last_turn_say() {
        use super::{RunCut, schedule_background_limit_from, schedule_outcome, wait_length};
        let turn = |status, error: Option<&str>| haarness_protocol::Turn {
            id: TurnId::new(),
            thread_id: ThreadId::new(),
            request_id: RequestId::new(),
            status,
            agent: "build".into(),
            provider: "echo".into(),
            model: "echo-1".into(),
            ultracode: false,
            error: error.map(str::to_owned),
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };
        let limit = Duration::from_secs(30 * 60);
        let completed = turn(TurnStatus::Completed, None);
        assert_eq!(schedule_outcome(None, Some(&completed), &[]), Ok(()));
        // A server that does not say which turn came last.
        assert_eq!(schedule_outcome(None, None, &[]), Ok(()));
        let stopped = [
            "subagent \u{201c}Index the docs\u{201d}".to_owned(),
            "command \u{201c}sleep 600\u{201d}".to_owned(),
        ];
        let at_limit = RunCut::Limit(limit).line(&stopped);
        assert_eq!(
            at_limit,
            "Background work was still going after 30 minutes and was stopped: subagent \u{201c}Index the docs\u{201d}, command \u{201c}sleep 600\u{201d}."
        );
        assert_eq!(
            RunCut::Ceiling(Duration::from_secs(12 * 3600)).line(&stopped[1..]),
            "The run was stopped after 12 hours, the longest a scheduled run may last: command \u{201c}sleep 600\u{201d}."
        );
        let failed_turn = turn(TurnStatus::Failed, Some("provider error: overloaded"));
        // What the wait stopped is the reason, whatever came after it.
        assert_eq!(
            schedule_outcome(Some(&at_limit), Some(&failed_turn), &[]),
            Err(at_limit.clone())
        );
        assert_eq!(
            schedule_outcome(None, Some(&failed_turn), &["bg".into()]),
            Err("provider error: overloaded".into())
        );
        assert_eq!(
            schedule_outcome(None, Some(&turn(TurnStatus::Failed, Some(" "))), &[]),
            Err("The run's last turn failed.".into())
        );
        assert_eq!(
            schedule_outcome(None, Some(&turn(TurnStatus::Interrupted, None)), &[]),
            Err("The run's last turn was stopped.".into())
        );
        assert_eq!(
            schedule_outcome(None, Some(&completed), &["bg".into()]),
            Err("The background subagent \u{201c}bg\u{201d} failed.".into())
        );
        assert_eq!(
            schedule_outcome(None, Some(&completed), &["a".into(), "b".into()]),
            Err("The background subagents \u{201c}a\u{201d}, \u{201c}b\u{201d} failed.".into())
        );
        for (limit, words) in [
            (Duration::from_secs(12 * 3600), "12 hours"),
            (Duration::from_secs(3600), "1 hour"),
            (Duration::from_secs(90 * 60), "90 minutes"),
            (Duration::from_secs(30 * 60), "30 minutes"),
            (Duration::from_secs(60), "1 minute"),
            (Duration::from_secs(90), "90 seconds"),
            (Duration::from_millis(1_000), "1 second"),
            (Duration::from_millis(1_500), "1.5 seconds"),
        ] {
            assert_eq!(wait_length(limit), words);
        }
        // Only the test provider shortens the limit.
        assert_eq!(schedule_background_limit_from(false, Some("1000")), limit);
        assert_eq!(
            schedule_background_limit_from(true, Some("1000")),
            Duration::from_secs(1)
        );
        for value in [None, Some("0"), Some("soon")] {
            assert_eq!(schedule_background_limit_from(true, value), limit);
        }
        assert_eq!(super::SCHEDULE_RUN_CEILING, Duration::from_secs(12 * 3600));
        assert_eq!(super::test_milliseconds(false, Some("2000")), None);
        assert_eq!(
            super::test_milliseconds(true, Some("2000")),
            Some(Duration::from_secs(2))
        );
    }

    /// What a scheduled run counts as its own: its first turn, the turns
    /// the results of its own work start, and what they started; a turn a
    /// person starts in the chat, and the result of their work, are not.
    #[test]
    fn a_scheduled_run_tells_its_own_work_from_a_persons() {
        let thread = ThreadId::new();
        let first = TurnId::new();
        let mut work = super::RunWork::new(thread, first);
        let mut sequence = 0;
        let mut item = |turn: TurnId, data: ItemData| {
            sequence += 1;
            Item {
                id: ItemId::new(),
                thread_id: thread,
                turn_id: Some(turn),
                sequence,
                data,
                created_at: chrono::Utc::now(),
            }
        };
        let message = |text: &str, synthetic| ItemData::UserMessage {
            text: text.into(),
            attachments: Vec::new(),
            queued: false,
            synthetic,
            command_line: None,
            hook: None,
        };
        let call = |call_id: &str, description: &str| ItemData::ToolCall {
            call_id: call_id.into(),
            name: "task".into(),
            arguments: json!({"description": description, "prompt": "x", "background": true}),
            provider_metadata: serde_json::Value::Null,
        };
        let state = |call_id: &str, child, state: &str| ItemData::TaskState {
            call_id: call_id.into(),
            child_thread_id: child,
            child_turn_id: TurnId::new(),
            state: state.into(),
        };
        let said = |text: &str| ItemData::AssistantMessage {
            text: text.into(),
            note: false,
        };
        let tool = |call_id: &str, name: &str, arguments: serde_json::Value| ItemData::ToolCall {
            call_id: call_id.into(),
            name: name.into(),
            arguments,
            provider_metadata: serde_json::Value::Null,
        };
        let result =
            |call_id: &str, name: &str, metadata: serde_json::Value| ItemData::ToolResult {
                call_id: call_id.into(),
                name: name.into(),
                output: "Done.".into(),
                is_error: false,
                metadata,
            };
        let (own_child, person_child, unnamed, foreground) = (
            ThreadId::new(),
            ThreadId::new(),
            ThreadId::new(),
            ThreadId::new(),
        );
        let (result_turn, person_turn, person_result, steered) =
            (TurnId::new(), TurnId::new(), TurnId::new(), TurnId::new());
        let (workflow, persons_workflow) = (super::WorkflowId::new(), super::WorkflowId::new());
        let items = [
            item(first, message("launch", false)),
            item(first, call("a", "Index the docs")),
            item(first, state("a", own_child, "background")),
            item(first, call("c", " ")),
            item(first, state("c", unnamed, "background")),
            // A subagent in the foreground: only its link says whose it is.
            item(first, call("f", "Look around")),
            item(
                first,
                ItemData::TaskLink {
                    call_id: "f".into(),
                    child_thread_id: foreground,
                },
            ),
            // The run of a workflow the turn starts is in the result's
            // metadata, whatever its words.
            item(
                first,
                tool(
                    "w",
                    "workflow",
                    json!({"action": "start", "name": "nightly"}),
                ),
            ),
            item(first, result("w", "workflow", json!({"runID": workflow}))),
            // Reading a workflow, or a command, does not make it the run's.
            item(
                first,
                tool(
                    "i",
                    "workflow",
                    json!({"action": "inspect", "runID": persons_workflow}),
                ),
            ),
            item(
                first,
                result("i", "workflow", json!({"runID": persons_workflow})),
            ),
            item(
                first,
                tool(
                    "b",
                    "bash",
                    json!({"command": "sleep 9", "run_in_background": true}),
                ),
            ),
            item(
                first,
                result("b", "bash", json!({"command": {"id": "cmd-own"}})),
            ),
            item(
                first,
                tool("o", "bash_output", json!({"id": "cmd-persons"})),
            ),
            item(
                first,
                result(
                    "o",
                    "bash_output",
                    json!({"command": {"id": "cmd-persons"}}),
                ),
            ),
            item(first, said("Started it.")),
            // A person's turn in the run's chat, and the subagent it starts.
            item(person_turn, message("check the build", false)),
            item(person_turn, call("p", "Person's check")),
            item(person_turn, state("p", person_child, "background")),
            item(person_turn, said("Checking.")),
            // The run's subagent ends: its result starts a turn of the run.
            item(first, state("a", own_child, "failed")),
            item(
                result_turn,
                message(&format!("<task id=\"{own_child}\" state=\"error\">"), true),
            ),
            item(result_turn, said("Done: failed")),
            // The person's subagent ends: not the run's.
            item(
                person_result,
                message(
                    &format!("<task id=\"{person_child}\" state=\"completed\">"),
                    true,
                ),
            ),
            item(person_result, said("Person's result.")),
            item(first, state("c", unnamed, "failed")),
            // A result steered into a turn already running starts none.
            item(steered, message("still going", false)),
            item(
                steered,
                message(
                    &format!("<workflow id=\"{workflow}\" name=\"nightly\">"),
                    true,
                ),
            ),
        ];
        for item in &items {
            work.read_item(item);
        }
        assert_eq!(work.turns, [first, result_turn]);
        assert_eq!(work.said, ["Started it.", "Done: failed"]);
        assert_eq!(
            work.failed,
            ["Index the docs".to_owned(), unnamed.to_string()]
        );
        assert_eq!(
            work.workflows.get(&workflow).map(String::as_str),
            Some("nightly")
        );
        assert!(!work.workflows.contains_key(&persons_workflow));
        assert!(work.told.contains(&workflow.to_string()));
        assert_eq!(
            work.commands,
            std::collections::HashSet::from(["cmd-own".to_owned()])
        );
        assert_eq!(
            work.subagents.get(&foreground).map(|(turn, _)| *turn),
            Some(first)
        );
        assert_eq!(
            super::delivered("<command id=\"c-1\" state=\"exited\">"),
            Some("c-1")
        );
        assert_eq!(super::delivered("plain text"), None);

        // A turn that began after the chat was read holds the run until a
        // look tells whose it is; a person's, once read, holds nothing.
        work.active = Some(TurnId::new());
        assert_eq!(work.left().held, ["a turn that has just begun"]);
        work.active = Some(person_turn);
        assert!(work.left().held.is_empty(), "{:?}", work.left());
        work.active = Some(result_turn);
        assert_eq!(work.left().held, ["the turn in progress"]);
    }

    /// A workflow of the run whose result a `wait` took has ended for the
    /// run, however much else the chat is owed: no message of its end
    /// follows. One the agent only looked at still has its message to come.
    #[test]
    fn a_workflow_the_agent_waited_for_holds_the_run_no_more() {
        let thread = ThreadId::new();
        let first = TurnId::new();
        let mut work = super::RunWork::new(thread, first);
        let (waited, inspected) = (super::WorkflowId::new(), super::WorkflowId::new());
        let mut sequence = 0;
        let mut item = |data: ItemData| {
            sequence += 1;
            Item {
                id: ItemId::new(),
                thread_id: thread,
                turn_id: Some(first),
                sequence,
                data,
                created_at: chrono::Utc::now(),
            }
        };
        let call = |call_id: &str, arguments: serde_json::Value| ItemData::ToolCall {
            call_id: call_id.into(),
            name: "workflow".into(),
            arguments,
            provider_metadata: serde_json::Value::Null,
        };
        let result = |call_id: &str, metadata: serde_json::Value| ItemData::ToolResult {
            call_id: call_id.into(),
            name: "workflow".into(),
            output: "{}".into(),
            is_error: false,
            metadata,
        };
        let items = [
            item(call("s1", json!({"action": "start", "name": "nightly"}))),
            item(result("s1", json!({"runID": waited}))),
            item(call("s2", json!({"action": "start", "name": "weekly"}))),
            item(result("s2", json!({"runID": inspected}))),
            item(call("w", json!({"action": "wait", "runID": waited}))),
            item(result(
                "w",
                json!({"runID": waited, "workflowStatus": "completed", "handedOver": true}),
            )),
            item(call("i", json!({"action": "inspect", "runID": inspected}))),
            item(result(
                "i",
                json!({"runID": inspected, "workflowStatus": "completed"}),
            )),
        ];
        for item in &items {
            work.read_item(item);
        }
        // What the chat is owed is a person's background subagent.
        work.owed = 1;
        assert_eq!(
            work.left().held,
            ["the result of workflow \u{201c}weekly\u{201d}"]
        );
        assert_eq!(work.untold_workflows(), [inspected]);
    }

    /// A person's message written into a turn of the run makes the rest of
    /// that turn theirs once its agent reads it: what it says is not the
    /// run's record, and what it starts is not the run's to wait for or stop.
    #[test]
    fn what_a_run_turn_does_after_reading_a_persons_message_is_theirs() {
        let thread = ThreadId::new();
        let first = TurnId::new();
        let mut work = super::RunWork::new(thread, first);
        let mut sequence = 0;
        let mut item = |data: ItemData| {
            sequence += 1;
            Item {
                id: ItemId::new(),
                thread_id: thread,
                turn_id: Some(first),
                sequence,
                data,
                created_at: chrono::Utc::now(),
            }
        };
        let message = |text: &str, queued| ItemData::UserMessage {
            text: text.into(),
            attachments: Vec::new(),
            queued,
            synthetic: false,
            command_line: None,
            hook: None,
        };
        let task = |call_id: &str, description: &str| ItemData::ToolCall {
            call_id: call_id.into(),
            name: "task".into(),
            arguments: json!({"description": description, "prompt": "x", "background": true}),
            provider_metadata: serde_json::Value::Null,
        };
        let state = |call_id: &str, child| ItemData::TaskState {
            call_id: call_id.into(),
            child_thread_id: child,
            child_turn_id: TurnId::new(),
            state: "background".into(),
        };
        let said = |text: &str| ItemData::AssistantMessage {
            text: text.into(),
            note: false,
        };
        let (own_child, persons_child) = (ThreadId::new(), ThreadId::new());
        let steer = item(message("Also check the docs.", true));
        let items = [
            item(message("launch", false)),
            item(task("a", "Index the docs")),
            item(state("a", own_child)),
            steer.clone(),
            // Said before the agent read the message: still the run's.
            item(said("Started it.")),
            item(ItemData::QueueConsumed { item_id: steer.id }),
            item(said("Checking the docs too.")),
            item(task("p", "Docs check")),
            item(state("p", persons_child)),
            item(ItemData::ToolCall {
                call_id: "b".into(),
                name: "bash".into(),
                arguments: json!({"command": "sleep 30", "run_in_background": true}),
                provider_metadata: serde_json::Value::Null,
            }),
            item(ItemData::ToolResult {
                call_id: "b".into(),
                name: "bash".into(),
                output: "Started.".into(),
                is_error: false,
                metadata: json!({"command": {"id": "cmd-persons"}}),
            }),
        ];
        for item in &items {
            work.read_item(item);
        }
        assert_eq!(work.turns, [first]);
        assert_eq!(work.said, ["Started it."]);
        assert!(work.subagents.contains_key(&own_child));
        assert!(!work.subagents.contains_key(&persons_child));
        assert!(work.commands.is_empty(), "{:?}", work.commands);
        assert_eq!(
            work.persons_calls,
            std::collections::HashSet::from(["p".to_owned(), "b".to_owned()])
        );
        // Listed by the server under the run's turn, the person's subagent
        // holds nothing and is not stopped.
        let listed =
            |call_id: &str, child, description: &str| haarness_protocol::BackgroundTaskInfo {
                parent_thread_id: thread,
                parent_turn_id: first,
                call_id: call_id.into(),
                child_thread_id: child,
                child_turn_id: TurnId::new(),
                agent: "general".into(),
                description: description.into(),
                background: true,
                started_at: chrono::Utc::now(),
            };
        work.tasks = vec![listed("p", persons_child, "Docs check")];
        assert!(work.left().held.is_empty(), "{:?}", work.left());
        assert!(work.going().is_empty());
        work.tasks.push(listed("a", own_child, "Index the docs"));
        assert_eq!(work.going(), ["subagent \u{201c}Index the docs\u{201d}"]);
    }

    /// The result of a person's own work that comes into a turn of the run
    /// is not a message of theirs: the rest of that turn is still the
    /// run's, so what its agent says there is in the run's record, and what
    /// it starts there is the run's to wait for and stop.
    #[test]
    fn the_result_of_a_persons_work_leaves_a_run_turn_the_runs() {
        let thread = ThreadId::new();
        let (first, second) = (TurnId::new(), TurnId::new());
        let mut work = super::RunWork::new(thread, first);
        let mut sequence = 0;
        let mut item = |turn: TurnId, data: ItemData| {
            sequence += 1;
            Item {
                id: ItemId::new(),
                thread_id: thread,
                turn_id: Some(turn),
                sequence,
                data,
                created_at: chrono::Utc::now(),
            }
        };
        let notice = |text: String, queued| ItemData::UserMessage {
            text,
            attachments: Vec::new(),
            queued,
            synthetic: true,
            command_line: None,
            hook: None,
        };
        let task = |call_id: &str, description: &str| ItemData::ToolCall {
            call_id: call_id.into(),
            name: "task".into(),
            arguments: json!({"description": description, "prompt": "x", "background": true}),
            provider_metadata: serde_json::Value::Null,
        };
        let state = |call_id: &str, child| ItemData::TaskState {
            call_id: call_id.into(),
            child_thread_id: child,
            child_turn_id: TurnId::new(),
            state: "background".into(),
        };
        let said = |text: &str| ItemData::AssistantMessage {
            text: text.into(),
            note: false,
        };
        let (own_child, follow_up) = (ThreadId::new(), ThreadId::new());
        let persons_result = item(
            second,
            notice(
                "<command id=\"cmd-dev\" state=\"exited\" exit=\"0\">".into(),
                true,
            ),
        );
        let items = [
            item(
                first,
                ItemData::UserMessage {
                    text: "launch".into(),
                    attachments: Vec::new(),
                    queued: false,
                    synthetic: false,
                    command_line: None,
                    hook: None,
                },
            ),
            item(first, task("a", "Index the docs")),
            item(first, state("a", own_child)),
            item(first, said("Started it.")),
            // The run's subagent ends: a turn of the run, into which the
            // end of a person's dev server then comes.
            item(
                second,
                notice(
                    format!("<task id=\"{own_child}\" state=\"completed\">"),
                    false,
                ),
            ),
            persons_result.clone(),
            item(
                second,
                ItemData::QueueConsumed {
                    item_id: persons_result.id,
                },
            ),
            item(second, said("The index is ready.")),
            item(second, task("f", "Check the index")),
            item(second, state("f", follow_up)),
            item(
                second,
                ItemData::ToolCall {
                    call_id: "b".into(),
                    name: "bash".into(),
                    arguments: json!({"command": "sleep 30", "run_in_background": true}),
                    provider_metadata: serde_json::Value::Null,
                },
            ),
            item(
                second,
                ItemData::ToolResult {
                    call_id: "b".into(),
                    name: "bash".into(),
                    output: "Started.".into(),
                    is_error: false,
                    metadata: json!({"command": {"id": "cmd-run"}}),
                },
            ),
        ];
        for item in &items {
            work.read_item(item);
        }
        assert_eq!(work.turns, [first, second]);
        assert_eq!(work.said, ["Started it.", "The index is ready."]);
        assert!(work.persons_calls.is_empty(), "{:?}", work.persons_calls);
        assert!(work.answering.is_empty());
        assert_eq!(
            work.subagents.get(&follow_up),
            Some(&(second, "Check the index".to_owned()))
        );
        assert_eq!(
            work.commands,
            std::collections::HashSet::from(["cmd-run".to_owned()])
        );
        assert!(work.told.contains("cmd-dev"));
        work.tasks = vec![haarness_protocol::BackgroundTaskInfo {
            parent_thread_id: thread,
            parent_turn_id: second,
            call_id: "f".into(),
            child_thread_id: follow_up,
            child_turn_id: TurnId::new(),
            agent: "general".into(),
            description: "Check the index".into(),
            background: true,
            started_at: chrono::Utc::now(),
        }];
        assert_eq!(
            work.left().held,
            ["subagent \u{201c}Check the index\u{201d}"]
        );
        assert_eq!(work.going(), ["subagent \u{201c}Check the index\u{201d}"]);
    }

    /// Scripts scheduled runs, from the last thing the chat was told. A
    /// prompt `launch: <child>` starts a subagent in the background with
    /// the prompt `<child>` (`launch-then-fail:` then fails the turn), and
    /// its result is answered `Done: <how it ended>`, or with `then fail` in
    /// the prompt by a failed turn; `delegate: <child>` runs one in the
    /// foreground, then answers `Delegated.`. `command: <line>` (with
    /// ` within <ms>`) runs the line in the background, and its end is
    /// answered `Command done.` (after `<ms>` when the notice ends
    /// `linger <ms>`; a workflow's
    /// end is answered `Workflow done.` the same way). A person's
    /// `person: command <line>` does the same;
    /// `person: linger <ms>` answers after that long, and `person: ask
    /// <prompt>` asks it with the question tool. A child told `wait <ms>`
    /// answers after that long, and one told `fail` fails. A message
    /// written into a running turn is read as if it came alone.
    struct ScheduledWorkProvider;

    #[async_trait]
    impl ModelProvider for ScheduledWorkProvider {
        fn id(&self) -> &str {
            "scheduled-test"
        }

        fn info(&self) -> ProviderInfo {
            provider("scheduled-test", true, &["scheduled-test-1"])
        }

        async fn stream(
            &self,
            request: ProviderRequest,
            cancel: CancellationToken,
        ) -> CoreResult<ProviderStream> {
            let said = request
                .messages
                .iter()
                .filter_map(|message| match message {
                    ProviderMessage::Text { role, content }
                        if role == "user" && !haarness_core::is_turn_reminder(content) =>
                    {
                        Some(content.as_str())
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            let first = said.first().copied().unwrap_or_default();
            let last = said.last().copied().unwrap_or_default();
            // A message written into a running turn comes wrapped.
            let last = last
                .split_once("while you were working:\n")
                .and_then(|(_, rest)| rest.split_once("\n\nAddress it"))
                .map_or(last, |(message, _)| message);
            let answered = matches!(
                request.messages.last(),
                Some(ProviderMessage::ToolResult { .. })
            );
            let reply = |text: &str| -> CoreResult<ProviderStream> {
                Ok(Box::pin(stream::iter(vec![
                    Ok(ProviderEvent::TextDelta(text.into())),
                    Ok(ProviderEvent::Finished {
                        reason: "completed".into(),
                    }),
                ])))
            };
            let call = |name: &str, arguments: serde_json::Value| -> CoreResult<ProviderStream> {
                Ok(Box::pin(stream::iter(vec![
                    Ok(ProviderEvent::ToolCall {
                        call_id: format!("call-{}", uuid::Uuid::now_v7()),
                        name: name.into(),
                        arguments,
                        provider_metadata: serde_json::Value::Null,
                    }),
                    Ok(ProviderEvent::Finished {
                        reason: "tool_calls".into(),
                    }),
                ])))
            };
            let command = |line: &str| {
                let (line, within) = line
                    .split_once(" within ")
                    .map_or((line, None), |(line, ms)| (line, ms.parse::<u64>().ok()));
                let mut arguments = json!({"command": line, "run_in_background": true});
                if let Some(within) = within {
                    arguments["timeout"] = json!(within);
                }
                arguments
            };
            if last.contains("<task id=") {
                if first.ends_with(" then fail") {
                    return Err(haarness_core::CoreError::ProviderBlocked("refusal".into()));
                }
                return reply(if last.contains(r#"state="completed""#) {
                    "Done: completed"
                } else {
                    "Done: failed"
                });
            }
            if last.starts_with("<command id=") || last.starts_with("<workflow id=") {
                // A notice saying `linger <ms>` keeps its turn that long.
                if let Some(milliseconds) = last.rsplit_once("linger ").and_then(|(_, rest)| {
                    rest.split(|character: char| !character.is_ascii_digit())
                        .next()?
                        .parse()
                        .ok()
                }) {
                    tokio::select! {
                        () = cancel.cancelled() => return Err(haarness_core::CoreError::Cancelled),
                        () = tokio::time::sleep(Duration::from_millis(milliseconds)) => {}
                    }
                }
                return reply(if last.starts_with("<workflow") {
                    "Workflow done."
                } else {
                    "Command done."
                });
            }
            if let Some(child) = last
                .strip_prefix("launch: ")
                .or_else(|| last.strip_prefix("launch-then-fail: "))
            {
                if answered && last.starts_with("launch-then-fail: ") {
                    return Err(haarness_core::CoreError::ProviderBlocked("refusal".into()));
                }
                if answered {
                    return reply("Started it.");
                }
                return call(
                    "task",
                    json!({
                        "description": "Background check",
                        "prompt": child.trim_end_matches(" then fail"),
                        "agent": "general",
                        "background": true,
                    }),
                );
            }
            if let Some(child) = last.strip_prefix("delegate: ") {
                if answered {
                    return reply("Delegated.");
                }
                return call(
                    "task",
                    json!({
                        "description": "Foreground check",
                        "prompt": child,
                        "agent": "general",
                    }),
                );
            }
            if let Some(line) = last
                .strip_prefix("command: ")
                .or_else(|| last.strip_prefix("person: command "))
            {
                if answered {
                    return reply("Started it.");
                }
                return call("bash", command(line));
            }
            if let Some(prompt) = last.strip_prefix("person: ask ") {
                if answered {
                    return reply("Answered.");
                }
                return call(
                    "question",
                    json!({"prompt": prompt, "choices": ["Yes", "No"]}),
                );
            }
            if let Some(milliseconds) = last
                .strip_prefix("wait ")
                .or_else(|| last.strip_prefix("person: linger "))
            {
                let pause = Duration::from_millis(milliseconds.trim().parse().unwrap_or(0));
                tokio::select! {
                    () = cancel.cancelled() => return Err(haarness_core::CoreError::Cancelled),
                    () = tokio::time::sleep(pause) => {}
                }
                return reply(if last.starts_with("person: ") {
                    "Person done."
                } else {
                    "child answer"
                });
            }
            if last == "fail" {
                return Err(haarness_core::CoreError::ProviderBlocked("refusal".into()));
            }
            reply("ok")
        }
    }

    /// A server for scheduled runs, with `shell_timeout_ms` as given.
    async fn scheduled_client(
        shell_timeout_ms: u64,
    ) -> (
        haarness_tui::api::ApiClient,
        haarness_server::ServerHandle,
        Arc<AgentRuntime>,
        PathBuf,
    ) {
        let root = std::env::temp_dir().join(format!(
            "haarness-cli-schedule-wait-{}",
            uuid::Uuid::now_v7()
        ));
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let store = Arc::new(haarness_store::SqliteStore::open(root.join("haarness.db")).unwrap());
        let provider: Arc<dyn ModelProvider> = Arc::new(ScheduledWorkProvider);
        let mut config = haarness_core::RuntimeConfig::default();
        config.execution.shell_timeout_ms = shell_timeout_ms;
        config.execution.shell_stop_grace_ms = 200;
        let runtime = Arc::new(AgentRuntime::with_config(
            store,
            Arc::new(haarness_core::StaticProviderRegistry::new(vec![provider])),
            Arc::new(haarness_server::NativeToolRegistry::new(workspace.clone())),
            haarness_core::EventBus::new(64),
            workspace.clone(),
            String::new(),
            config,
        ));
        let (client, server) = run_client(&runtime, &workspace).await;
        (client, server, runtime, root)
    }

    async fn scheduled_chat(client: &haarness_tui::api::ApiClient) -> ThreadId {
        client
            .create_thread(CreateThreadRequest {
                provider: Some("scheduled-test".into()),
                model: Some("scheduled-test-1".into()),
                ..Default::default()
            })
            .await
            .unwrap()
            .id
    }

    async fn start(client: &haarness_tui::api::ApiClient, thread: ThreadId, text: &str) -> TurnId {
        client
            .start_turn(
                thread,
                StartTurnRequest {
                    request_id: RequestId::new(),
                    text: text.into(),
                    auto_approve: true,
                    tools: Some(HashMap::from([("question".into(), false)])),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .id
    }

    /// The ceiling of a scheduled run in tests that do not reach it.
    const CEILING: Duration = Duration::from_secs(12 * 3600);

    /// Follow a scheduled run of `prompt` with `limit`, as `execute_schedule`
    /// does: its chat, its first turn, and how it ended.
    async fn follow(
        client: &haarness_tui::api::ApiClient,
        prompt: &str,
        limit: Duration,
    ) -> (ThreadId, TurnId, anyhow::Result<super::ScheduledEnd>) {
        let thread = scheduled_chat(client).await;
        let turn = start(client, thread, prompt).await;
        let end = tokio::time::timeout(
            Duration::from_secs(40),
            super::follow_scheduled_run(client, thread, turn, limit, CEILING),
        )
        .await
        .expect("the run waited past its limit");
        (thread, turn, end)
    }

    async fn settles(client: &haarness_tui::api::ApiClient, turn: TurnId) -> TurnStatus {
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let turn = client.turn(turn).await.unwrap();
                if !matches!(turn.status, TurnStatus::Queued | TurnStatus::Running) {
                    break turn.status;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the turn never ended")
    }

    /// A scheduled run waits for the subagent its turn left in the
    /// background and for the turn its result starts, records what that
    /// turn said, and fails when the subagent or that turn fails. At its
    /// limit it stops what is left, so no turn starts after it.
    #[tokio::test]
    async fn a_scheduled_run_follows_its_background_subagents_to_the_end() {
        let (client, server, runtime, root) = scheduled_client(120_000).await;
        let long = Duration::from_secs(60);

        let (_, _, end) = follow(&client, "launch: wait 300", long).await;
        let end = end.unwrap();
        assert_eq!(end.error, None);
        assert_eq!(end.response, "Started it.\nDone: completed");

        let (_, _, end) = follow(&client, "launch: fail", long).await;
        let end = end.unwrap();
        assert_eq!(
            end.error.as_deref(),
            Some("The background subagent \u{201c}Background check\u{201d} failed.")
        );
        assert_eq!(end.response, "Started it.\nDone: failed");

        let (_, _, end) = follow(&client, "launch: wait 300 then fail", long).await;
        let error = end.unwrap().error.unwrap();
        assert_eq!(
            haarness_core::CoreError::provider_blocked_reason(&error),
            Some("refusal"),
            "{error}"
        );

        let began = std::time::Instant::now();
        let (thread, turn, end) =
            follow(&client, "launch: wait 60000", Duration::from_secs(1)).await;
        assert!(began.elapsed() < Duration::from_secs(20));
        let end = end.unwrap();
        assert_eq!(
            end.error.as_deref(),
            Some(
                "Background work was still going after 1 second and was stopped: subagent \u{201c}Background check\u{201d}."
            )
        );
        assert_eq!(end.response, "Started it.");
        // Nothing it stopped tells the chat: no turn starts after the run.
        tokio::time::sleep(Duration::from_millis(700)).await;
        let activity = client.thread_activity(thread).await.unwrap();
        assert!(activity.active_turn.is_none());
        assert_eq!(activity.background, 0);
        assert_eq!(activity.last_turn.map(|last| last.id), Some(turn));
        assert!(client.background_tasks(thread).await.unwrap().is_empty());

        server.shutdown().await.unwrap();
        drop(runtime);
        let _ = std::fs::remove_dir_all(root);
    }

    /// What a person does in a scheduled run's chat is theirs: the run
    /// neither waits for it nor stops it, at its limit or when its own work
    /// ends first.
    #[tokio::test]
    async fn a_scheduled_run_leaves_a_persons_turn_and_command_alone() {
        let (client, server, runtime, root) = scheduled_client(120_000).await;
        let thread = scheduled_chat(&client).await;
        let first = start(&client, thread, "launch: wait 60000").await;
        let run = {
            let client = client.clone();
            tokio::spawn(async move {
                super::follow_scheduled_run(&client, thread, first, Duration::from_secs(2), CEILING)
                    .await
            })
        };
        settles(&client, first).await;
        // A person starts a dev server in the chat, then a turn that is
        // still going when the run reaches its limit.
        let server_turn = start(&client, thread, "person: command sleep 30").await;
        assert_eq!(settles(&client, server_turn).await, TurnStatus::Completed);
        let dev_server = client.shell_commands(thread).await.unwrap()[0].clone();
        let lingering = start(&client, thread, "person: linger 4000").await;
        let end = tokio::time::timeout(Duration::from_secs(20), run)
            .await
            .expect("the run waited for the person")
            .unwrap()
            .unwrap();
        assert_eq!(
            end.error.as_deref(),
            Some(
                "Background work was still going after 2 seconds and was stopped: subagent \u{201c}Background check\u{201d}."
            )
        );
        assert_eq!(end.response, "Started it.");
        assert_eq!(settles(&client, lingering).await, TurnStatus::Completed);
        let command = client
            .shell_commands(thread)
            .await
            .unwrap()
            .into_iter()
            .find(|command| command.id == dev_server.id)
            .unwrap();
        assert!(command.state.is_live(), "{command:?}");
        client
            .stop_shell_command(thread, &dev_server.id)
            .await
            .unwrap();

        // Its own work done, the run ends while a person's turn goes on.
        let thread = scheduled_chat(&client).await;
        let first = start(&client, thread, "launch: wait 600").await;
        let run = {
            let client = client.clone();
            tokio::spawn(async move {
                super::follow_scheduled_run(
                    &client,
                    thread,
                    first,
                    Duration::from_secs(60),
                    CEILING,
                )
                .await
            })
        };
        settles(&client, first).await;
        let lingering = start(&client, thread, "person: linger 5000").await;
        let began = std::time::Instant::now();
        let end = tokio::time::timeout(Duration::from_secs(20), run)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(
            began.elapsed() < Duration::from_secs(4),
            "the run waited for the person"
        );
        assert_eq!(end.error, None);
        assert_eq!(
            client.turn(lingering).await.unwrap().status,
            TurnStatus::Running
        );
        assert_eq!(settles(&client, lingering).await, TurnStatus::Completed);

        server.shutdown().await.unwrap();
        drop(runtime);
        let _ = std::fs::remove_dir_all(root);
    }

    /// A first turn that fails stops what it started, and the run's error
    /// names it.
    #[tokio::test]
    async fn a_scheduled_run_whose_first_turn_fails_stops_what_it_started() {
        let (client, server, runtime, root) = scheduled_client(120_000).await;
        let (thread, _, end) = follow(
            &client,
            "launch-then-fail: wait 60000",
            Duration::from_secs(60),
        )
        .await;
        let error = format!("{:#}", end.unwrap_err());
        assert_eq!(
            haarness_core::CoreError::provider_blocked_reason(&error),
            Some("refusal"),
            "{error}"
        );
        assert!(
            error.ends_with(
                ". What the run had started was stopped: subagent \u{201c}Background check\u{201d}."
            ),
            "{error}"
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(client.background_tasks(thread).await.unwrap().is_empty());
        let activity = client.thread_activity(thread).await.unwrap();
        assert!(activity.active_turn.is_none() && activity.background == 0);
        server.shutdown().await.unwrap();
        drop(runtime);
        let _ = std::fs::remove_dir_all(root);
    }

    /// A command with a time limit of its own holds the run until it ends,
    /// past the run's limit, and so does the turn its end starts; one with
    /// no time limit holds nothing, and ends with the run, named in its note.
    #[tokio::test]
    async fn a_scheduled_run_waits_out_a_commands_own_limit_and_ends_one_with_none() {
        let (client, server, runtime, root) = scheduled_client(0).await;
        let began = std::time::Instant::now();
        let (_, _, end) = follow(
            &client,
            "command: sleep 2; echo late within 8000",
            Duration::from_secs(1),
        )
        .await;
        let end = end.unwrap();
        assert!(began.elapsed() >= Duration::from_secs(2));
        assert_eq!(end.error, None);
        assert_eq!(end.note, None);
        assert_eq!(end.response, "Started it.\nCommand done.");

        let began = std::time::Instant::now();
        let (thread, turn, end) =
            follow(&client, "command: sleep 30", Duration::from_secs(60)).await;
        let end = end.unwrap();
        assert!(began.elapsed() < Duration::from_secs(15));
        assert_eq!(end.error, None);
        assert_eq!(
            end.note.as_deref(),
            Some(
                "Stopped as the run ended, having no time limit: command \u{201c}sleep 30\u{201d}."
            )
        );
        assert_eq!(end.response, "Started it.");
        let command = client.shell_commands(thread).await.unwrap()[0].clone();
        assert!(!command.state.is_live(), "{command:?}");
        assert_eq!(
            command.ended_by,
            Some(haarness_protocol::ShellCommandEndedBy::TurnEnded)
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
        let activity = client.thread_activity(thread).await.unwrap();
        assert_eq!(activity.last_turn.map(|last| last.id), Some(turn));
        server.shutdown().await.unwrap();
        drop(runtime);
        let _ = std::fs::remove_dir_all(root);
    }

    /// Nothing of a scheduled run outlasts its ceiling: not a command with
    /// a time limit of its own past it, nor a first turn that runs on.
    #[tokio::test]
    async fn a_scheduled_run_stops_at_its_ceiling_whatever_holds_it() {
        let (client, server, runtime, root) = scheduled_client(0).await;
        let thread = scheduled_chat(&client).await;
        let turn = start(&client, thread, "command: sleep 30 within 60000").await;
        let began = std::time::Instant::now();
        let end = tokio::time::timeout(
            Duration::from_secs(40),
            super::follow_scheduled_run(
                &client,
                thread,
                turn,
                Duration::from_secs(1),
                Duration::from_secs(2),
            ),
        )
        .await
        .expect("a command with a time limit held the run past its ceiling")
        .unwrap();
        assert!(began.elapsed() < Duration::from_secs(15));
        assert_eq!(
            end.error.as_deref(),
            Some(
                "The run was stopped after 2 seconds, the longest a scheduled run may last: command \u{201c}sleep 30\u{201d}."
            )
        );
        assert_eq!(end.note, None);
        let command = client.shell_commands(thread).await.unwrap()[0].clone();
        assert!(!command.state.is_live(), "{command:?}");

        let thread = scheduled_chat(&client).await;
        let turn = start(&client, thread, "person: linger 30000").await;
        let end = tokio::time::timeout(
            Duration::from_secs(20),
            super::follow_scheduled_run(
                &client,
                thread,
                turn,
                Duration::from_secs(60),
                Duration::from_secs(1),
            ),
        )
        .await
        .expect("the first turn held the run past its ceiling")
        .unwrap();
        assert_eq!(
            end.error.as_deref(),
            Some(
                "The run was stopped after 1 second, the longest a scheduled run may last: the turn in progress."
            )
        );
        assert_eq!(settles(&client, turn).await, TurnStatus::Interrupted);
        server.shutdown().await.unwrap();
        drop(runtime);
        let _ = std::fs::remove_dir_all(root);
    }

    /// While the first turn runs, a question a person asks in a chat under
    /// the run's is theirs: the run does not decline it.
    #[tokio::test]
    async fn a_scheduled_runs_first_turn_leaves_a_persons_question_alone() {
        let (client, server, runtime, root) = scheduled_client(120_000).await;
        let thread = scheduled_chat(&client).await;
        let first = start(&client, thread, "person: linger 2500").await;
        let side = client
            .create_thread(CreateThreadRequest {
                parent_id: Some(thread),
                provider: Some("scheduled-test".into()),
                model: Some("scheduled-test-1".into()),
                ..Default::default()
            })
            .await
            .unwrap()
            .id;
        let asking = client
            .start_turn(
                side,
                StartTurnRequest {
                    request_id: RequestId::new(),
                    text: "person: ask Ship it now?".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .id;
        let question = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(question) = client
                    .pending_questions()
                    .await
                    .unwrap()
                    .into_iter()
                    .find(|question| question.thread_id == side)
                {
                    break question;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the person's question never came");
        assert_eq!(question.root_thread_id, Some(thread));
        let end = tokio::time::timeout(
            Duration::from_secs(20),
            super::follow_scheduled_run(&client, thread, first, Duration::from_secs(60), CEILING),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(end.error, None);
        assert_eq!(end.response, "Person done.");
        assert!(
            client
                .pending_questions()
                .await
                .unwrap()
                .iter()
                .any(|pending| pending.question_id == question.question_id),
            "the run declined a person's question"
        );
        assert_eq!(
            client.turn(asking).await.unwrap().status,
            TurnStatus::Running
        );
        client
            .reply_question(
                &question.question_id,
                QuestionReply {
                    answer: "Yes".into(),
                },
            )
            .await
            .unwrap();
        assert_eq!(settles(&client, asking).await, TurnStatus::Completed);
        server.shutdown().await.unwrap();
        drop(runtime);
        let _ = std::fs::remove_dir_all(root);
    }

    /// The end of a run stops its commands with no time limit, and nothing
    /// else: a turn of the run that runs at that moment (one a result just
    /// started) goes on, and is waited for.
    #[tokio::test]
    async fn a_scheduled_runs_end_stops_only_its_commands_with_no_time_limit() {
        let (client, server, runtime, root) = scheduled_client(0).await;
        let thread = scheduled_chat(&client).await;
        let first = start(&client, thread, "command: sleep 30").await;
        assert_eq!(settles(&client, first).await, TurnStatus::Completed);
        let late = start(&client, thread, "person: linger 3000").await;
        let mut work = super::RunWork::new(thread, first);
        work.turns.push(late);
        work.look(&client).await.unwrap();
        let mut loose = Vec::new();
        assert!(
            super::end_loose_commands(&client, &mut work, &mut loose)
                .await
                .unwrap()
        );
        assert_eq!(loose, ["command \u{201c}sleep 30\u{201d}"]);
        assert_eq!(client.turn(late).await.unwrap().status, TurnStatus::Running);
        let command = client.shell_commands(thread).await.unwrap()[0].clone();
        assert!(!command.state.is_live(), "{command:?}");
        assert_eq!(
            command.ended_by,
            Some(haarness_protocol::ShellCommandEndedBy::TurnEnded)
        );
        // Asked once, it is not asked again.
        assert!(
            !super::end_loose_commands(&client, &mut work, &mut loose)
                .await
                .unwrap()
        );
        assert_eq!(settles(&client, late).await, TurnStatus::Completed);
        server.shutdown().await.unwrap();
        drop(runtime);
        let _ = std::fs::remove_dir_all(root);
    }

    /// A turn that begins just as the run's work is stopped, after the chat
    /// was read, is looked at before the run ends: one the result of the
    /// run's own work started is stopped with the rest.
    #[tokio::test]
    async fn a_result_turn_that_begins_as_a_run_ends_is_stopped_with_it() {
        let (client, server, runtime, root) = scheduled_client(0).await;
        let thread = scheduled_chat(&client).await;
        let first = start(&client, thread, "hello").await;
        assert_eq!(settles(&client, first).await, TurnStatus::Completed);
        let mut work = super::RunWork::new(thread, first);
        work.look(&client).await.unwrap();
        // A command of the run whose end the chat is told of.
        work.commands.insert("cmd-run".into());
        let result = client
            .start_turn(
                thread,
                StartTurnRequest {
                    request_id: RequestId::new(),
                    text: "<command id=\"cmd-run\" state=\"exited\">linger 30000".into(),
                    synthetic: true,
                    auto_approve: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .id;
        // As a look whose read of the chat came just before the turn began.
        work.active = Some(result);
        let stopped = super::end_run_work(&client, &mut work).await.unwrap();
        assert_eq!(stopped, ["the turn in progress"]);
        assert_eq!(work.last_turn(), Some(result));
        assert_eq!(settles(&client, result).await, TurnStatus::Interrupted);
        server.shutdown().await.unwrap();
        drop(runtime);
        let _ = std::fs::remove_dir_all(root);
    }

    /// A server that cannot stop a run's work (one older than this client)
    /// fails the run, naming what goes on, and leaves it running.
    #[tokio::test]
    async fn a_scheduled_run_on_a_server_that_cannot_stop_its_work_leaves_it() {
        let (client, server, runtime, root) = scheduled_client(120_000).await;
        assert!(
            client
                .info()
                .await
                .unwrap()
                .capabilities
                .iter()
                .any(|capability| capability == haarness_protocol::TURN_WORK_STOP_CAPABILITY)
        );
        let thread = scheduled_chat(&client).await;
        let first = start(&client, thread, "launch: wait 60000").await;
        assert_eq!(settles(&client, first).await, TurnStatus::Completed);
        let mut work = super::RunWork::new(thread, first);
        work.look(&client).await.unwrap();
        // As an older server's capabilities read.
        work.can_stop = Some(false);
        let error = super::end_run_work(&client, &mut work).await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "The server is older than this haarness and cannot stop a scheduled run's work, so it was left running: subagent \u{201c}Background check\u{201d}."
        );
        assert_eq!(client.background_tasks(thread).await.unwrap().len(), 1);
        client
            .stop_turn_work(
                thread,
                &haarness_protocol::StopTurnWorkRequest {
                    turns: vec![first],
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        server.shutdown().await.unwrap();
        drop(runtime);
        let _ = std::fs::remove_dir_all(root);
    }

    /// A scheduled run's server with workflows, beside the runtime (`None`
    /// where Bun, which runs them, is missing).
    async fn scheduled_client_with_workflows() -> Option<(
        haarness_tui::api::ApiClient,
        haarness_server::ServerHandle,
        Arc<AgentRuntime>,
        PathBuf,
    )> {
        let executor = haarness_workflows::WorkflowExecutor::new(
            haarness_workflows::ExecutorConfig::default(),
        );
        if !executor.capability().executable {
            eprintln!("skipping a workflow fixture: Bun is unavailable");
            return None;
        }
        let root = std::env::temp_dir().join(format!(
            "haarness-cli-schedule-workflows-{}",
            uuid::Uuid::now_v7()
        ));
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let store = Arc::new(haarness_store::SqliteStore::open(root.join("haarness.db")).unwrap());
        let provider: Arc<dyn ModelProvider> = Arc::new(ScheduledWorkProvider);
        let mut config = haarness_core::RuntimeConfig::default();
        config.execution.shell_stop_grace_ms = 200;
        let events = haarness_core::EventBus::new(64);
        let runtime = Arc::new(AgentRuntime::with_config(
            store.clone(),
            Arc::new(haarness_core::StaticProviderRegistry::new(vec![provider])),
            Arc::new(haarness_server::NativeToolRegistry::new(workspace.clone())),
            events.clone(),
            workspace.clone(),
            String::new(),
            config,
        ));
        let host = haarness_server::WorkflowRuntimeAdapter::new();
        host.attach(&runtime);
        let workflows = Arc::new(super::WorkflowCoordinator::new(
            store,
            Arc::new(super::WorkflowCatalog::for_workspace(&workspace)),
            executor,
            host,
            events,
            workspace.clone(),
            true,
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        // The test is the server's own client.
        haarness_server::request_origin::hear_this_process_as_a_person();
        let server = haarness_server::serve(
            listener,
            "run-test-token",
            haarness_server::ServerState {
                browser: None,
                management: None,
                runtime: runtime.clone(),
                mcp: Arc::new(haarness_mcp::NativeMcpRegistry::default()),
                skills: Arc::new(haarness_server::FilesystemSkillRegistry::new(Vec::new())),
                plugins: None,
                workflows: Some(workflows),
                workspaces: None,
                workspace_id: None,
                workspace: workspace.clone(),
                project_trusted: true,
                language: None,
            },
        )
        .await
        .unwrap();
        let client = haarness_tui::api::ApiClient::new(
            &format!("http://{}", server.address),
            "run-test-token",
        )
        .unwrap();
        Some((client, server, runtime, root))
    }

    /// Start a workflow in the background from `chat`, as its agent's
    /// `workflow` call does: one that waits `milliseconds`, then returns
    /// `result`.
    async fn background_workflow(
        client: &haarness_tui::api::ApiClient,
        chat: ThreadId,
        name: &str,
        milliseconds: u64,
        result: &str,
    ) -> super::WorkflowId {
        let source = format!(
            "import {{ workflow }} from \"@haarness-ai/plugin\"\nexport default workflow({{\n  name: {name:?},\n  async run() {{\n    await new Promise((done) => setTimeout(done, {milliseconds}))\n    return {result:?}\n  }},\n}})\n"
        );
        client
            .start_workflow(haarness_protocol::WorkflowStartRequest {
                source: Some(source),
                thread_id: Some(chat),
                ..Default::default()
            })
            .await
            .unwrap()
            .id
    }

    /// A workflow of the run that is deleted (with `/workflow delete`, the
    /// tool's `delete` or the API) has ended: the run neither fails on it
    /// nor asks about it again, and goes on waiting for the rest.
    #[tokio::test]
    async fn a_scheduled_run_takes_a_deleted_workflow_for_one_that_ended() {
        let Some((client, server, runtime, root)) = scheduled_client_with_workflows().await else {
            return;
        };
        let thread = scheduled_chat(&client).await;
        let first = start(&client, thread, "launch: wait 60000").await;
        assert_eq!(settles(&client, first).await, TurnStatus::Completed);
        let slow = background_workflow(&client, thread, "slow", 60_000, "never").await;
        let mut work = super::RunWork::new(thread, first);
        work.workflows.insert(slow, "slow".into());
        work.look(&client).await.unwrap();
        assert_eq!(work.running, [slow]);
        client.delete_workflow(slow).await.unwrap();
        work.look(&client).await.unwrap();
        assert!(work.running.is_empty(), "{:?}", work.running);
        assert!(work.deleted.contains(&slow));
        // Whatever else the run has going is still its own to stop.
        assert_eq!(
            super::end_run_work(&client, &mut work).await.unwrap(),
            ["subagent \u{201c}Background check\u{201d}"]
        );
        server.shutdown().await.unwrap();
        drop(runtime);
        let _ = std::fs::remove_dir_all(root);
    }

    /// The subagent of the run that `chat` is, once it runs.
    async fn subagent_chat(client: &haarness_tui::api::ApiClient, chat: ThreadId) -> ThreadId {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(task) = client.background_tasks(chat).await.unwrap().first() {
                    break task.child_thread_id;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the run's subagent never started")
    }

    /// A workflow one of the run's subagents starts is the run's: it holds
    /// the run, and at the limit it is cancelled with the rest, telling
    /// nobody, so nothing starts in the subagent's chat after the run.
    #[tokio::test]
    async fn a_scheduled_run_waits_for_and_stops_a_workflow_its_subagent_started() {
        let Some((client, server, runtime, root)) = scheduled_client_with_workflows().await else {
            return;
        };
        let thread = scheduled_chat(&client).await;
        let first = start(&client, thread, "launch: wait 800").await;
        let run = {
            let client = client.clone();
            tokio::spawn(async move {
                super::follow_scheduled_run(&client, thread, first, Duration::from_secs(4), CEILING)
                    .await
            })
        };
        let child = subagent_chat(&client, thread).await;
        let nested = background_workflow(&client, child, "nested-slow", 60_000, "never").await;
        let end = tokio::time::timeout(Duration::from_secs(30), run)
            .await
            .expect("the run waited past its limit")
            .unwrap()
            .unwrap();
        let run = client.workflow_run(nested, None).await.unwrap();
        assert_eq!(
            end.error,
            Some(format!(
                "Background work was still going after 4 seconds and was stopped: workflow \u{201c}{}\u{201d}.",
                run.workflow_name
            ))
        );
        assert_eq!(end.response, "Started it.\nDone: completed");
        assert_eq!(run.status, haarness_protocol::WorkflowRunStatus::Cancelled);
        tokio::time::sleep(Duration::from_millis(700)).await;
        let activity = client.thread_activity(child).await.unwrap();
        assert!(activity.active_turn.is_none() && activity.background == 0);
        server.shutdown().await.unwrap();
        drop(runtime);
        let _ = std::fs::remove_dir_all(root);
    }

    /// The result of a workflow a subagent of the run started comes into
    /// the subagent's chat, and the turn it starts there holds the run too.
    /// A stop of a subagent cancels what was launched from its chat, named
    /// or not.
    #[tokio::test]
    async fn the_result_of_a_workflow_a_subagent_started_holds_the_run_to_its_end() {
        let Some((client, server, runtime, root)) = scheduled_client_with_workflows().await else {
            return;
        };
        let thread = scheduled_chat(&client).await;
        let first = start(&client, thread, "launch: wait 300").await;
        let run = {
            let client = client.clone();
            tokio::spawn(async move {
                super::follow_scheduled_run(
                    &client,
                    thread,
                    first,
                    Duration::from_secs(60),
                    CEILING,
                )
                .await
            })
        };
        let child = subagent_chat(&client, thread).await;
        background_workflow(&client, child, "nested-quick", 1_000, "linger 2000").await;
        let began = std::time::Instant::now();
        let end = tokio::time::timeout(Duration::from_secs(30), run)
            .await
            .expect("the run never ended")
            .unwrap()
            .unwrap();
        assert!(
            began.elapsed() >= Duration::from_secs(2),
            "{:?}",
            began.elapsed()
        );
        assert_eq!(end.error, None);
        let activity = client.thread_activity(child).await.unwrap();
        assert!(
            activity.active_turn.is_none() && activity.background == 0,
            "the run ended before its subagent's chat did: {activity:?}"
        );
        let said = client
            .items(child)
            .await
            .unwrap()
            .into_iter()
            .filter_map(|item| match item.data {
                ItemData::AssistantMessage { text, .. } => Some(text),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(said.last().map(String::as_str), Some("Workflow done."));

        // Stopping a subagent cancels the workflow launched from its chat,
        // although the stop does not name it.
        let thread = scheduled_chat(&client).await;
        let first = start(&client, thread, "launch: wait 60000").await;
        let child = subagent_chat(&client, thread).await;
        let nested = background_workflow(&client, child, "nested-slow", 60_000, "never").await;
        let listed = client.workflow_runs_in_tree(thread, 10).await.unwrap();
        assert_eq!(
            listed.iter().map(|run| run.id).collect::<Vec<_>>(),
            [nested]
        );
        let stopped = client
            .stop_turn_work(
                thread,
                &haarness_protocol::StopTurnWorkRequest {
                    turns: vec![first],
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(stopped.workflows, [nested]);
        assert_eq!(
            client.workflow_run(nested, None).await.unwrap().status,
            haarness_protocol::WorkflowRunStatus::Cancelled
        );
        server.shutdown().await.unwrap();
        drop(runtime);
        let _ = std::fs::remove_dir_all(root);
    }

    /// A subagent that ended before the run first looked (as each
    /// foreground one of the first turn has) may have started a workflow
    /// from its chat: the run still finds it, waits for it and the turn its
    /// result starts there, and at its limit cancels it, untold.
    #[tokio::test]
    async fn a_scheduled_run_finds_the_workflow_of_a_subagent_that_already_ended() {
        let Some((client, server, runtime, root)) = scheduled_client_with_workflows().await else {
            return;
        };
        let follow = |thread, first, limit| {
            let client = client.clone();
            tokio::spawn(async move {
                super::follow_scheduled_run(&client, thread, first, limit, CEILING).await
            })
        };
        let said_in = async |chat: ThreadId| {
            client
                .items(chat)
                .await
                .unwrap()
                .into_iter()
                .filter_map(|item| match item.data {
                    ItemData::AssistantMessage { text, .. } => Some(text),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };

        let thread = scheduled_chat(&client).await;
        let first = start(&client, thread, "delegate: wait 1200").await;
        let run = follow(thread, first, Duration::from_secs(60));
        let child = subagent_chat(&client, thread).await;
        // It ends well after the subagent: its result starts a turn there.
        let quick = background_workflow(&client, child, "nested-quick", 3_000, "linger 1000").await;
        let end = tokio::time::timeout(Duration::from_secs(30), run)
            .await
            .expect("the run never ended")
            .unwrap()
            .unwrap();
        assert_eq!(end.error, None);
        assert_eq!(end.response, "Delegated.");
        assert_eq!(
            client.workflow_run(quick, None).await.unwrap().status,
            haarness_protocol::WorkflowRunStatus::Completed
        );
        let activity = client.thread_activity(child).await.unwrap();
        assert!(
            activity.active_turn.is_none() && activity.background == 0,
            "the run ended before its subagent's chat did: {activity:?}"
        );
        assert_eq!(
            said_in(child).await.last().map(String::as_str),
            Some("Workflow done.")
        );

        let thread = scheduled_chat(&client).await;
        let first = start(&client, thread, "delegate: wait 1200").await;
        let run = follow(thread, first, Duration::from_secs(3));
        let child = subagent_chat(&client, thread).await;
        let slow = background_workflow(&client, child, "nested-slow", 60_000, "never").await;
        let end = tokio::time::timeout(Duration::from_secs(30), run)
            .await
            .expect("the run waited past its limit")
            .unwrap()
            .unwrap();
        let slow = client.workflow_run(slow, None).await.unwrap();
        assert_eq!(
            end.error,
            Some(format!(
                "Background work was still going after 3 seconds and was stopped: workflow \u{201c}{}\u{201d}.",
                slow.workflow_name
            ))
        );
        assert_eq!(slow.status, haarness_protocol::WorkflowRunStatus::Cancelled);
        let before = said_in(child).await;
        tokio::time::sleep(Duration::from_millis(700)).await;
        let activity = client.thread_activity(child).await.unwrap();
        assert!(activity.active_turn.is_none() && activity.background == 0);
        assert_eq!(said_in(child).await, before);
        server.shutdown().await.unwrap();
        drop(runtime);
        let _ = std::fs::remove_dir_all(root);
    }

    /// When the chat cannot be read any more, what the last look that
    /// worked found is stopped all the same, at a limit or after a failure.
    #[tokio::test]
    async fn a_scheduled_run_that_cannot_look_again_stops_what_it_last_saw() {
        let (client, server, runtime, root) = scheduled_client(120_000).await;
        let thread = scheduled_chat(&client).await;
        let first = start(&client, thread, "launch: wait 60000").await;
        assert_eq!(settles(&client, first).await, TurnStatus::Completed);
        let mut work = super::RunWork::new(thread, first);
        work.look(&client).await.unwrap();
        // A run of the chat this server cannot tell about (it runs no
        // workflows): every later look fails.
        work.workflows
            .insert(super::WorkflowId::new(), "unknown".into());
        assert!(work.look(&client).await.is_err());
        let error = super::end_failed_run(&client, &mut work, anyhow::anyhow!("It broke.")).await;
        assert_eq!(
            error.to_string(),
            "It broke. What the run had started was stopped: subagent \u{201c}Background check\u{201d}."
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(client.background_tasks(thread).await.unwrap().is_empty());

        let thread = scheduled_chat(&client).await;
        let first = start(&client, thread, "launch: wait 60000").await;
        assert_eq!(settles(&client, first).await, TurnStatus::Completed);
        let mut work = super::RunWork::new(thread, first);
        work.look(&client).await.unwrap();
        work.workflows
            .insert(super::WorkflowId::new(), "unknown".into());
        assert_eq!(
            super::end_run_work(&client, &mut work).await.unwrap(),
            ["subagent \u{201c}Background check\u{201d}"]
        );
        server.shutdown().await.unwrap();
        drop(runtime);
        let _ = std::fs::remove_dir_all(root);
    }

    /// What a run's turn starts for a person who wrote into it is theirs:
    /// the run neither waits for it nor stops it, and records what its
    /// agent said before reading the message. The server leaves the calls
    /// it is told to keep alone.
    #[tokio::test]
    async fn a_scheduled_run_leaves_what_its_turn_started_for_a_person() {
        let (client, server, runtime, root) = scheduled_client(120_000).await;
        let thread = scheduled_chat(&client).await;
        let first = start(&client, thread, "person: linger 1500").await;
        let run = {
            let client = client.clone();
            tokio::spawn(async move {
                super::follow_scheduled_run(&client, thread, first, Duration::from_secs(1), CEILING)
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(300)).await;
        let steered = client
            .queue_input(
                thread,
                haarness_protocol::QueueInputRequest {
                    request_id: RequestId::new(),
                    text: "launch: wait 60000".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(steered.queued, "{steered:?}");
        let end = tokio::time::timeout(Duration::from_secs(20), run)
            .await
            .expect("the run waited for the person's subagent")
            .unwrap()
            .unwrap();
        assert_eq!(end.error, None);
        assert_eq!(end.response, "Person done.");
        let tasks = client.background_tasks(thread).await.unwrap();
        assert_eq!(
            tasks
                .iter()
                .map(|task| task.parent_turn_id)
                .collect::<Vec<_>>(),
            [first],
            "the run stopped the person's subagent"
        );
        let kept = haarness_protocol::StopTurnWorkRequest {
            turns: vec![first],
            keep_calls: vec![tasks[0].call_id.clone()],
            ..Default::default()
        };
        assert!(
            client
                .stop_turn_work(thread, &kept)
                .await
                .unwrap()
                .subagents
                .is_empty()
        );
        assert_eq!(client.background_tasks(thread).await.unwrap().len(), 1);
        let all = haarness_protocol::StopTurnWorkRequest {
            turns: vec![first],
            ..Default::default()
        };
        assert_eq!(
            client
                .stop_turn_work(thread, &all)
                .await
                .unwrap()
                .subagents
                .len(),
            1
        );
        server.shutdown().await.unwrap();
        drop(runtime);
        let _ = std::fs::remove_dir_all(root);
    }

    /// A message a person wrote into a turn the run stops, unread by its
    /// agent, is answered in a turn of its own, told why the work stopped.
    #[tokio::test]
    async fn a_message_a_run_stops_unread_is_answered() {
        let (client, server, runtime, root) = scheduled_client(120_000).await;
        let thread = scheduled_chat(&client).await;
        let first = start(&client, thread, "person: linger 30000").await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let steered = client
            .queue_input(
                thread,
                haarness_protocol::QueueInputRequest {
                    request_id: RequestId::new(),
                    text: "Is it done?".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(steered.queued, "{steered:?}");
        client
            .stop_turn_work(
                thread,
                &haarness_protocol::StopTurnWorkRequest {
                    turns: vec![first],
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(settles(&client, first).await, TurnStatus::Interrupted);
        let answer = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let last = client.thread_activity(thread).await.unwrap().last_turn;
                if let Some(last) = last.filter(|last| last.id != first) {
                    break last.id;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("nothing answered the person's message");
        assert_eq!(settles(&client, answer).await, TurnStatus::Completed);
        let items = client.items(thread).await.unwrap();
        let of_answer = items
            .iter()
            .filter(|item| item.turn_id == Some(answer))
            .collect::<Vec<_>>();
        assert!(
            matches!(&of_answer[0].data, ItemData::UserMessage { text, synthetic: true, .. }
                if text.contains("scheduled run")),
            "{of_answer:?}"
        );
        assert!(
            of_answer
                .iter()
                .any(|item| matches!(item.data, ItemData::AssistantMessage { .. })),
            "{of_answer:?}"
        );
        server.shutdown().await.unwrap();
        drop(runtime);
        let _ = std::fs::remove_dir_all(root);
    }

    /// A message a person queued to follow a turn the run stops is sent
    /// once that turn has stopped, as after a turn that ended: the run's
    /// stop is not a person's, which would leave the queue waiting for them.
    #[tokio::test]
    async fn a_message_queued_behind_a_turn_the_run_stops_is_sent() {
        let (client, server, runtime, root) = scheduled_client(120_000).await;
        let thread = scheduled_chat(&client).await;
        let first = start(&client, thread, "person: linger 30000").await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let queued = client
            .queue_input(
                thread,
                haarness_protocol::QueueInputRequest {
                    request_id: RequestId::new(),
                    text: "person: linger 10".into(),
                    delivery: haarness_protocol::InputDelivery::Queue,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(queued.queued, "{queued:?}");
        assert_eq!(client.input_queue(thread).await.unwrap().items.len(), 1);
        client
            .stop_turn_work(
                thread,
                &haarness_protocol::StopTurnWorkRequest {
                    turns: vec![first],
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(settles(&client, first).await, TurnStatus::Interrupted);
        let next = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let last = client.thread_activity(thread).await.unwrap().last_turn;
                if let Some(last) = last.filter(|last| last.id != first) {
                    break last.id;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the queued message was never sent");
        assert_eq!(settles(&client, next).await, TurnStatus::Completed);
        assert!(client.input_queue(thread).await.unwrap().items.is_empty());
        let items = client.items(thread).await.unwrap();
        let of_next = items
            .iter()
            .filter(|item| item.turn_id == Some(next))
            .map(|item| &item.data)
            .collect::<Vec<_>>();
        assert!(
            matches!(of_next[0], ItemData::UserMessage { text, synthetic: false, .. }
                if text == "person: linger 10"),
            "{of_next:?}"
        );
        assert!(
            of_next.iter().any(
                |data| matches!(data, ItemData::AssistantMessage { text, .. } if text == "Person done.")
            ),
            "{of_next:?}"
        );
        server.shutdown().await.unwrap();
        drop(runtime);
        let _ = std::fs::remove_dir_all(root);
    }

    /// The server stops only what the named turns of the chat left, and the
    /// chat's own named commands: a turn named from another chat, that
    /// chat's commands, and a person's subagent in the same chat go on.
    #[tokio::test]
    async fn stopping_a_runs_work_leaves_every_other_turns_work_alone() {
        let (client, server, runtime, root) = scheduled_client(0).await;
        let thread = scheduled_chat(&client).await;
        let first = start(&client, thread, "launch: wait 60000").await;
        settles(&client, first).await;
        let persons = start(&client, thread, "launch: wait 60000").await;
        settles(&client, persons).await;
        let other = scheduled_chat(&client).await;
        let elsewhere = start(&client, other, "launch: wait 60000").await;
        settles(&client, elsewhere).await;
        settles(&client, start(&client, other, "command: sleep 30").await).await;
        let command = client.shell_commands(other).await.unwrap()[0].id.clone();
        let stopped = client
            .stop_turn_work(
                thread,
                &haarness_protocol::StopTurnWorkRequest {
                    turns: vec![first, elsewhere],
                    workflows: vec![super::WorkflowId::new()],
                    commands: vec![command.clone()],
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(
            stopped
                .subagents
                .iter()
                .map(|task| task.parent_turn_id)
                .collect::<Vec<_>>(),
            [first]
        );
        assert!(stopped.turns.is_empty() && stopped.commands.is_empty());
        assert!(stopped.workflows.is_empty());
        tokio::time::sleep(Duration::from_millis(500)).await;
        let left = client.background_tasks(thread).await.unwrap();
        assert_eq!(
            left.iter()
                .map(|task| task.parent_turn_id)
                .collect::<Vec<_>>(),
            [persons]
        );
        assert_eq!(client.background_tasks(other).await.unwrap().len(), 1);
        let still = client.shell_commands(other).await.unwrap()[0].clone();
        assert!(still.state.is_live(), "{still:?}");
        for (chat, turns) in [(thread, vec![persons]), (other, vec![elsewhere])] {
            client
                .stop_turn_work(
                    chat,
                    &haarness_protocol::StopTurnWorkRequest {
                        turns,
                        commands: vec![command.clone()],
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
        }
        server.shutdown().await.unwrap();
        drop(runtime);
        let _ = std::fs::remove_dir_all(root);
    }
}

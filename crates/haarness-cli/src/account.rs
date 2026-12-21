use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use haarness_account::{Client, Config};
use reqwest::Method;
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::io::{Read, Write};

#[derive(Args, Clone)]
pub struct LoginArgs {
    /// Sign in on a headless machine with a browser on another device.
    #[arg(long)]
    pub device: bool,
    /// Print the sign-in link without opening a browser.
    #[arg(long)]
    pub no_browser: bool,
    /// Print the sign-in link and the result as JSON lines.
    #[arg(long)]
    pub json: bool,
}
#[derive(Args)]
#[allow(clippy::struct_excessive_bools)] // independent CLI switches validated by clap
pub struct AccountArgs {
    /// Print JSON.
    #[arg(long)]
    pub json: bool,
    /// Switch the account used for Cloud models and workspaces.
    #[arg(long)]
    pub select: Option<String>,
    /// List the account’s Cloud routers.
    #[arg(long)]
    pub routers: bool,
    /// Choose the Cloud router used by native model requests.
    #[arg(long)]
    pub router: Option<String>,
    /// Private Desktop bridge: one request on stdin; no project configuration.
    #[arg(long, hide = true)]
    pub rpc: bool,
    /// Show the selected account's plan, credit balances and billing links.
    #[arg(long, conflicts_with_all = ["rpc", "watch_billing"])]
    pub billing: bool,
    /// Stream account billing snapshots as JSON lines for native clients.
    #[arg(long, hide = true, conflicts_with_all = ["rpc", "select"])]
    pub watch_billing: bool,
}
#[derive(Args)]
pub struct CloudArgs {
    #[command(subcommand)]
    pub command: CloudCommand,
}
#[derive(Subcommand)]
pub enum CloudCommand {
    /// Sign in to Haarness Cloud (the same as `haarness login`).
    Login(LoginArgs),
    /// Manage reusable cloud-agent templates.
    Agent {
        #[command(subcommand)]
        command: AgentCommand,
    },
    /// Create, list, open and manage cloud workspaces, blank or from a cloud agent.
    // `session` is the command's name from before Cloud sessions became workspaces.
    #[command(alias = "session")]
    Workspace {
        #[command(subcommand)]
        command: WorkspaceCommand,
    },
}
#[derive(Subcommand)]
pub enum AgentCommand {
    /// List your cloud agents.
    List {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show one cloud agent.
    Show {
        /// Cloud agent id.
        id: String,
    },
    /// Create a cloud agent from a JSON file with its name, configuration and
    /// optional write-only environment values.
    Create {
        /// The agent's JSON file.
        #[arg(long)]
        file: std::path::PathBuf,
    },
    /// Replace a cloud agent's configuration from a JSON file with its
    /// version and the full updated configuration.
    Update {
        /// Cloud agent id.
        id: String,
        /// The agent's JSON file.
        #[arg(long)]
        file: std::path::PathBuf,
    },
    /// Delete a cloud agent.
    Delete {
        /// Cloud agent id.
        id: String,
    },
}
#[derive(Subcommand)]
pub enum WorkspaceCommand {
    /// List your cloud workspaces.
    List {
        /// Print JSON.
        #[arg(long)]
        json: bool,
        /// Only workspaces started from this cloud agent (its id).
        #[arg(long)]
        agent: Option<String>,
    },
    /// Create a cloud workspace: a blank one, or one from a cloud agent.
    Create {
        /// The workspace's title (the same as `--title`).
        #[arg(value_name = "TITLE", conflicts_with = "title")]
        name: Option<String>,
        /// Start from this cloud agent (its id).
        #[arg(long)]
        agent: Option<String>,
        /// The workspace's title.
        #[arg(long)]
        title: Option<String>,
        /// Git repository to clone into it.
        #[arg(long)]
        repo: Option<String>,
        /// JSON creation body with configuration and optional encrypted environment values.
        #[arg(long)]
        file: Option<std::path::PathBuf>,
        /// Create the workspace without starting it.
        #[arg(long)]
        stopped: bool,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show one cloud workspace as JSON.
    Show {
        /// Cloud workspace id.
        id: String,
    },
    /// Rename a cloud workspace.
    Rename {
        /// Cloud workspace id.
        id: String,
        /// The new title.
        title: String,
    },
    /// Save configuration/environment while stopped. File must include the current version.
    Update {
        /// Cloud workspace id.
        id: String,
        /// JSON file with the current version and the new settings.
        #[arg(long)]
        file: std::path::PathBuf,
    },
    /// Capture saved settings in an inert template with a fresh deploy key.
    SaveAgent {
        /// Cloud workspace id.
        id: String,
        /// The new cloud agent's name.
        #[arg(long)]
        name: String,
        /// The workspace's current `version`; a workspace changed since is refused.
        #[arg(long)]
        version: i64,
        /// Copy the workspace's environment values into the agent as well.
        #[arg(long)]
        include_environment: bool,
    },
    /// Start a stopped workspace.
    Start {
        /// Cloud workspace id.
        id: String,
    },
    /// Stop a running workspace. Its files are kept.
    Stop {
        /// Cloud workspace id.
        id: String,
    },
    /// Delete a workspace with its files and chats, for good.
    Delete {
        /// Cloud workspace id.
        id: String,
    },
    /// Open a workspace in the terminal UI.
    Attach {
        /// Cloud workspace id.
        id: String,
    },
}
pub fn client() -> Result<Client> {
    Ok(Client::new(Config::from_env()?)?)
}
/// Signs in to Haarness Cloud. `usage`: this install's data folder and global
/// configuration folder, for the usage report that links the install to the
/// account right away (`usage_stats::after_sign_in`).
pub async fn login(args: &LoginArgs, usage: (&std::path::Path, &std::path::Path)) -> Result<()> {
    let client = client()?;
    let pending = client.begin_login(args.device).await?;
    if args.json {
        println!(
            "{}",
            json!({"type":"login","url":pending.url,"code":pending.code})
        );
        std::io::stdout().flush()?;
    } else {
        eprintln!("Sign in to Haarness:\n{}", pending.url);
        if let Some(code) = &pending.code {
            eprintln!("Code: {code}");
        }
    }
    if !args.no_browser {
        let _ = super::open_browser(&pending.url);
    }
    pending.finish().await?;
    // The report that links this install to the account goes out beside the
    // requests below; the sign-in never waits for it.
    let linking = tokio::spawn(crate::usage_stats::after_sign_in(
        usage.0.to_owned(),
        usage.1.to_owned(),
    ));
    let status = client.status().await?;
    if args.json {
        println!("{}", json!({"type":"complete","account":status}));
        std::io::stdout().flush()?;
    } else {
        let who = status
            .pointer("/user/email")
            .and_then(Value::as_str)
            .unwrap_or("your Haarness account");
        // Say what Cloud models are paid with now: a new account's free
        // starter credits, or nothing (say where to start, rather than after
        // a first prompt is refused).
        let summary =
            tokio::time::timeout(std::time::Duration::from_secs(5), client.billing_summary())
                .await
                .ok()
                .and_then(Result::ok)
                .and_then(|state| state.summary);
        println!("{}", signed_in_line(who, summary.as_ref()));
    }
    // Signed in; what is left of the report's few seconds passes before the
    // command returns (Desktop goes on at "complete").
    let _ = linking.await;
    Ok(())
}

/// What `haarness login` says once the browser comes back: what pays for Cloud
/// models now, and, when they are ready, what to run next.
fn signed_in_line(who: &str, summary: Option<&haarness_account::billing::Summary>) -> String {
    use haarness_account::billing::{NO_PLAN, display_credits};
    if let Some(credits) = summary
        .filter(|summary| summary.plan == NO_PLAN && summary.purchased_is_starter)
        .map(|summary| display_credits(&summary.purchased_credits))
        .filter(|credits| credits != "0")
    {
        return format!(
            "Signed in as {who}. Haarness Cloud is ready, with {credits} free starter credits. \
             {NEXT_STEP}"
        );
    }
    match summary.filter(|summary| summary.holds_no_credits()) {
        // Its starter credits spent: without a plan, more credits pay too.
        Some(summary) if summary.purchased_is_starter => format!(
            "Signed in as {who}. This account's free starter credits are used up: {} at {}",
            if summary.trial_available {
                "start the free trial, add credits or choose a plan"
            } else {
                "add credits or choose a plan"
            },
            summary.billing_url
        ),
        Some(summary) if summary.trial_available => format!(
            "Signed in as {who}. This account has no Haarness Cloud credits yet: start the free \
             trial or choose a plan at {}",
            summary.billing_url
        ),
        Some(summary) => format!(
            "Signed in as {who}. This account has no Haarness Cloud credits: choose a plan at {}",
            summary.billing_url
        ),
        None => format!("Signed in as {who}. Haarness Cloud is ready. {NEXT_STEP}"),
    }
}

/// After signing in, `haarness` in a project opens a chat on Haarness Cloud
/// with nothing more to set up.
const NEXT_STEP: &str = "Run haarness in a project folder to start.";
pub async fn account(args: &AccountArgs, paths: &super::Paths) -> Result<()> {
    let client = client()?;
    if args.watch_billing {
        let mut watcher = haarness_account::billing::watch(client);
        loop {
            let state = watcher.updates.borrow_and_update().clone();
            println!("{}", serde_json::to_string(&state)?);
            std::io::stdout().flush()?;
            if watcher.updates.changed().await.is_err() {
                break;
            }
        }
        return Ok(());
    }
    if args.rpc {
        let mut input = String::new();
        std::io::stdin()
            .take(64 * 1024)
            .read_to_string(&mut input)?;
        let input: Value = serde_json::from_str(&input)?;
        if haarness_core::process_tree::this_process_for_agent()
            && super::targets_live_registry(paths, false)
            && rpc_mutates_control_plane(&input)
        {
            bail!(
                "Only you can change Haarness account sign-in, active account, or Remote Control access; this command runs for an agent. Run it yourself."
            );
        }
        let value = match input["action"].as_str() {
            // Signed out is an answer here, not a failure: Desktop shows no
            // computers until there is an account to list them from.
            Some("remote-hosts") if !client.config.signed_in() => {
                json!({"loggedIn":false,"items":[]})
            }
            Some("remote-hosts") => {
                super::remote_cloud::computers(&client, paths.config_dir()).await?
            }
            Some("remote-access") => remote_access(&client, paths, &input).await?,
            // A computer reachable through Cloud stays reachable only for the
            // account signed in on it.
            Some("logout") => {
                super::remote_cloud::stop_connectors(&client, paths, None).await?;
                rpc(&client, input).await?
            }
            Some("select") => {
                let status = rpc(&client, input).await?;
                let kept = status["selectedAccountId"].as_str();
                super::remote_cloud::stop_connectors(&client, paths, kept).await?;
                status
            }
            _ => rpc(&client, input).await?,
        };
        println!("{value}");
        return Ok(());
    }
    if (args.select.is_some() || args.router.is_some())
        && haarness_core::process_tree::this_process_for_agent()
        && super::targets_live_registry(paths, false)
    {
        bail!(
            "Only you can switch the active Haarness account or router; this command runs for an agent. Run it yourself."
        );
    }
    if let Some(id) = &args.select {
        client.select_account(id).await?;
    }
    if let Some(id) = &args.router {
        client.select_router(id).await?;
    }
    if args.routers {
        println!("{}", client.routers().await?);
        return Ok(());
    }
    if args.billing {
        let state = client.billing_summary().await?;
        if args.json {
            println!("{}", serde_json::to_string(&state)?);
        } else {
            println!("{}", state.lines().join("\n"));
        }
        return Ok(());
    }
    let status = client.status().await?;
    if args.json {
        println!("{status}");
    } else if status["loggedIn"] == true {
        println!(
            "Signed in as {}",
            status
                .pointer("/user/email")
                .and_then(Value::as_str)
                .unwrap_or("Haarness user")
        );
        if let Some(accounts) = status["accounts"].as_array() {
            for a in accounts {
                println!(
                    "{} {} ({})",
                    if a["id"] == status["selectedAccountId"] {
                        "*"
                    } else {
                        " "
                    },
                    a["name"].as_str().unwrap_or(""),
                    a["id"].as_str().unwrap_or("")
                );
            }
        }
    } else {
        println!("Not signed in. Run `haarness login` to use Cloud services.");
    }
    Ok(())
}
pub async fn logout(paths: &super::Paths) -> Result<()> {
    let client = client()?;
    let signed_in = client.config.signed_in();
    if signed_in && client.config.api_key().is_none() {
        super::remote_cloud::stop_connectors(&client, paths, None).await?;
    }
    client.logout().await?;
    println!(
        "{}",
        if signed_in {
            "Signed out of Haarness."
        } else {
            "You were not signed in to Haarness."
        }
    );
    Ok(())
}
/// Whether an `account --rpc` payload changes sign-in state, active account,
/// router selection, or Remote Control access rather than reading status.
fn rpc_mutates_control_plane(input: &Value) -> bool {
    match input.get("action").and_then(Value::as_str) {
        Some(
            "login"
            | "cancel"
            | "logout"
            | "select"
            | "select-router"
            | "create-workspace"
            | "workspace-start"
            | "workspace-stop",
        ) => true,
        Some("remote-access") => input.get("change").is_some_and(Value::is_string),
        _ => false,
    }
}

/// Desktop's remote access control: whether this computer can be reached
/// from Cloud (`change` absent), and turning that on, off, or back on when
/// Desktop starts (`restore`). Desktop names its chat home as `chatHome`,
/// the project that routes Cloud's requests.
async fn remote_access(client: &Client, paths: &super::Paths, input: &Value) -> Result<Value> {
    use super::remote_cloud;
    let gateway = || {
        input["chatHome"]
            .as_str()
            .filter(|path| std::path::Path::new(path).is_absolute())
            .map(std::path::PathBuf::from)
            .context("Missing chat home folder")
    };
    let access = match input["change"].as_str() {
        None => remote_cloud::host_access(client, paths, input["check"] == true).await?,
        Some("on") => remote_cloud::enable_host(client, paths, &gateway()?).await?,
        Some("off") => remote_cloud::disable_host(client, paths).await?,
        Some("restore") => remote_cloud::restore_host(client, paths, &gateway()?).await?,
        Some(other) => bail!("Unknown remote access change {other}"),
    };
    Ok(serde_json::to_value(access)?)
}
fn id(input: &Value) -> Result<&str> {
    let id = input["id"].as_str().context("Missing resource id")?;
    uuid::Uuid::parse_str(id).context("Invalid resource id")?;
    Ok(id)
}

pub(super) async fn list_all(client: &Client, path: &str) -> Result<Value> {
    let mut items = Vec::new();
    let mut next = path.to_owned();
    let mut seen = std::collections::HashSet::new();
    loop {
        let page = client.request(Method::GET, &next, None).await?;
        items.extend(
            page["items"]
                .as_array()
                .context("Invalid Cloud list response")?
                .iter()
                .cloned(),
        );
        let Some(cursor) = page["nextCursor"].as_str() else {
            break;
        };
        // The Cloud API uses UUID cursors. Validate before adding one to an authenticated URL.
        uuid::Uuid::parse_str(cursor).context("Invalid Cloud pagination cursor")?;
        anyhow::ensure!(
            seen.insert(cursor.to_owned()),
            "Cloud pagination cursor repeated"
        );
        next = format!(
            "{path}{}cursor={cursor}",
            if path.contains('?') { '&' } else { '?' }
        );
    }
    Ok(json!({"items":items,"nextCursor":null}))
}
pub async fn rpc(client: &Client, input: Value) -> Result<Value> {
    let action = input["action"].as_str().unwrap_or("status");
    let query = client
        .config
        .selected_account()
        .map(|id| format!("?accountId={id}"))
        .unwrap_or_default();
    Ok(match action {
        "status" => client.status().await?,
        "routers" => client.routers().await?,
        "select-router" => client.select_router(id(&input)?).await?,
        "billing-summary" => serde_json::to_value(client.billing_summary().await?)?,
        // Desktop opens another computer through Cloud's relay with the
        // current short-lived sign-in, and keeps it in memory only. It gets
        // one that stays valid at least five more minutes (so a connection
        // opened with it has time before Cloud ends it), and a token Cloud
        // refused comes back as `rejected` and is renewed first. Cloud mints
        // no short-lived credential from an API key, so with HAARNESS_API_KEY
        // set this is the key itself, without an expiry.
        "remote-auth" => {
            let (token, expires) = client
                .bearer_until(
                    input["rejected"].as_str(),
                    chrono::Duration::minutes(5),
                )
                .await?;
            json!({"token":token,"apiUrl":client.config.api_url,"expiresAt":expires})
        }
        "logout" => {
            client.logout().await?;
            json!({"loggedIn":false})
        }
        "select" => {
            client.select_account(id(&input)?).await?;
            client.status().await?
        }
        "agents" | "workspaces" => {
            let resource = if action == "agents" {
                "cloud-agents"
            } else {
                "workspaces"
            };
            list_all(client, &format!("api/v1/{resource}{query}")).await?
        }
        "create-workspace" => {
            client
                .request(
                    Method::POST,
                    "api/v1/workspaces",
                    Some(json!({"accountId":client.config.selected_account(),"cloudAgentId":if input["id"].is_null() { None } else { Some(id(&input)?) },"title":input["name"],"configuration":input["configuration"]})),
                )
                .await?
        }
        "workspace" => {
            client
                .request(
                    Method::GET,
                    &format!("api/v1/workspaces/{}", id(&input)?),
                    None,
                )
                .await?
        }
        "workspace-attach" | "workspace-start" | "workspace-stop" => {
            let action = action.strip_prefix("workspace-").unwrap_or(action);
            client
                .request(
                    Method::POST,
                    &format!("api/v1/workspaces/{}/{action}", id(&input)?),
                    Some(json!({})),
                )
                .await?
        }
        "billing" => {
            client
                .request(Method::GET, &format!("api/v1/billing/wallet{query}"), None)
                .await?
        }
        "usage" => {
            client
                .request(Method::GET, &format!("api/v1/billing/usage{query}"), None)
                .await?
        }
        "web" => {
            let page = match input["page"].as_str() {
                Some("billing" | "topup") => "app/billing",
                Some("usage") => "app/billing/usage",
                Some("agents") => "app/agents",
                Some("workspaces") => "app/workspaces",
                // `trial`: the web's trial entry, Home with the trial button in
                // view, one press from the card step (Billing has it below the
                // fold).
                _ => "app",
            };
            {
                let base = client.config.web_origin()?;
                let mut url = base.join(&if input["page"] == "workspace-settings" { format!("app/workspaces/{}/settings", id(&input)?) } else {page.to_owned()})?;
                if input["page"] == "trial" {
                    url.query_pairs_mut().append_pair("trial", "start");
                }
                if matches!(input["page"].as_str(), Some("billing" | "topup" | "usage" | "trial")) {
                    if let Some(account) = client.config.selected_account() {
                        url.query_pairs_mut().append_pair("accountId", &account);
                    }
                }
                if input["page"] == "topup" { url.set_fragment(Some("top-up")); }
                json!({"url":url.to_string()})
            }
        }
        _ => bail!("Unknown account action"),
    })
}
/// `usage`: as for [`login`].
pub async fn cloud(args: &CloudArgs, usage: (&std::path::Path, &std::path::Path)) -> Result<()> {
    let client = client()?;
    match &args.command {
        CloudCommand::Login(args) => return login(args, usage).await,
        CloudCommand::Agent { command } => {
            let value = match command {
                AgentCommand::List { .. } => rpc(&client, json!({"action":"agents"})).await?,
                AgentCommand::Show { id: agent } => {
                    client
                        .request(
                            Method::GET,
                            &format!("api/v1/cloud-agents/{}", id(&json!({"id":agent}))?),
                            None,
                        )
                        .await?
                }
                AgentCommand::Create { file } => {
                    let mut value: Value =
                        serde_json::from_slice(&std::fs::read(file).context("Read agent JSON")?)?;
                    if value.get("accountId").is_none() {
                        value["accountId"] = json!(client.config.selected_account());
                    }
                    client
                        .request(Method::POST, "api/v1/cloud-agents", Some(value))
                        .await?
                }
                AgentCommand::Update { id: agent, file } => {
                    client
                        .request(
                            Method::PUT,
                            &format!("api/v1/cloud-agents/{}", id(&json!({"id":agent}))?),
                            Some(serde_json::from_slice(&std::fs::read(file)?)?),
                        )
                        .await?
                }
                AgentCommand::Delete { id: agent } => {
                    client
                        .request(
                            Method::DELETE,
                            &format!("api/v1/cloud-agents/{}", id(&json!({"id":agent}))?),
                            None,
                        )
                        .await?
                }
            };
            if matches!(command, AgentCommand::List { json: false }) {
                print_list(
                    &value,
                    "name",
                    false,
                    "No cloud agents yet. Save one from a workspace with `haarness cloud workspace save-agent`, or create one with `haarness cloud agent create --file agent.json`.",
                );
            } else {
                println!("{value}");
            }
        }
        CloudCommand::Workspace { command } => workspace(&client, command).await?,
    }
    Ok(())
}

async fn workspace(client: &Client, command: &WorkspaceCommand) -> Result<()> {
    let path = |workspace: &str| -> Result<String> {
        Ok(format!(
            "api/v1/workspaces/{}",
            id(&json!({"id":workspace}))?
        ))
    };
    match command {
        WorkspaceCommand::List {
            json: as_json,
            agent,
        } => {
            let mut path = format!(
                "api/v1/workspaces?accountId={}",
                client.config.selected_account().unwrap_or_default()
            );
            if let Some(agent) = agent {
                write!(path, "&cloudAgentId={}", id(&json!({"id":agent}))?)?;
            }
            // Omitting accountId selects the signed-in personal account.
            if client.config.selected_account().is_none() {
                path = path.replace("?accountId=", "?");
            }
            let value = list_all(client, &path).await?;
            if *as_json {
                println!("{value}");
            } else {
                print_list(
                    &value,
                    "title",
                    true,
                    &no_workspaces_hint(client.config.web_origin().ok()),
                );
            }
        }
        WorkspaceCommand::Create {
            name,
            agent,
            title,
            repo,
            file,
            stopped,
            json: as_json,
        } => {
            let mut body: Value = if let Some(file) = file {
                serde_json::from_slice(&std::fs::read(file)?)?
            } else {
                json!({})
            };
            if !body.is_object() {
                bail!("Workspace file must contain a JSON object");
            }
            if let Some(agent) = agent {
                body["cloudAgentId"] = json!(id(&json!({"id":agent}))?);
            }
            if let Some(title) = title.as_ref().or(name.as_ref()) {
                body["title"] = json!(title);
            }
            if let Some(url) = repo.as_deref().filter(|url| !url.is_empty()) {
                if !body["configuration"].is_object() {
                    body["configuration"] = json!({});
                }
                body["configuration"]["repository"] = json!({"kind":"git","url":url});
            }
            if *stopped {
                body["start"] = json!(false);
            }
            if body.get("accountId").is_none() {
                body["accountId"] = json!(client.config.selected_account());
            }
            let value = client
                .request(Method::POST, "api/v1/workspaces", Some(body))
                .await?;
            if *as_json {
                println!("{value}");
            } else {
                println!(
                    "Workspace {} created. Use `haarness cloud workspace list`, then `haarness cloud workspace attach <id>`.",
                    value["workspace"]["id"].as_str().unwrap_or("")
                );
            }
        }
        WorkspaceCommand::Show { id } => println!(
            "{}",
            rpc(client, json!({"action":"workspace","id":id})).await?
        ),
        WorkspaceCommand::Rename { id, title } => {
            println!(
                "{}",
                client
                    .request(Method::PATCH, &path(id)?, Some(json!({"title":title})))
                    .await?
            );
        }
        WorkspaceCommand::Update { id, file } => {
            let body: Value = serde_json::from_slice(&std::fs::read(file)?)?;
            println!(
                "{}",
                client
                    .request(Method::PATCH, &path(id)?, Some(body))
                    .await?
            );
        }
        WorkspaceCommand::SaveAgent {
            id,
            name,
            version,
            include_environment,
        } => {
            println!("{}", client.request(Method::POST, &format!("{}/save-agent", path(id)?), Some(json!({"name":name,"version":version,"includeEnvironment":include_environment}))).await?);
        }
        WorkspaceCommand::Start { id } | WorkspaceCommand::Stop { id } => {
            let action = if matches!(command, WorkspaceCommand::Start { .. }) {
                "start"
            } else {
                "stop"
            };
            rpc(
                client,
                json!({"action":format!("workspace-{action}"),"id":id}),
            )
            .await?;
            println!("Workspace {action} requested.");
        }
        WorkspaceCommand::Delete { id } => {
            client.request(Method::DELETE, &path(id)?, None).await?;
            println!("Workspace delete requested.");
        }
        WorkspaceCommand::Attach { id } => attach(client.clone(), id).await?,
    }
    Ok(())
}

async fn attach(client: Client, id: &str) -> Result<()> {
    super::require_terminal()?;
    let action = "workspace-attach";
    let value = rpc(&client, json!({"action":action,"id":id})).await?;
    let url = value["gatewayUrl"]
        .as_str()
        .context("Missing gateway URL")?;
    haarness_account::safe_url(url)?;
    let token = value["ticket"]
        .as_str()
        .context("Missing workspace ticket")?;
    let endpoint = std::sync::Arc::new(std::sync::RwLock::new(
        haarness_tui::api::EndpointCredentials::new(url, token),
    ));
    let shared = endpoint.clone();
    let id = id.to_owned();
    let renew = tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            if let Ok(v) = rpc(&client, json!({"action":action,"id":id})).await {
                if let (Some(url), Some(token)) = (v["gatewayUrl"].as_str(), v["ticket"].as_str()) {
                    if haarness_account::safe_url(url).is_ok() {
                        *shared
                            .write()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) =
                            haarness_tui::api::EndpointCredentials::new(url, token);
                    }
                }
            }
        }
    });
    let resolver = std::sync::Arc::new(move || {
        Some(
            endpoint
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
        )
    });
    let result = haarness_tui::resume_attached_with_resolver(url, token, resolver).await;
    renew.abort();
    result?;
    Ok(())
}

/// Blank workspaces need no agent, and Home starts one from a prompt.
fn no_workspaces_hint(web_origin: Option<reqwest::Url>) -> String {
    let home = web_origin
        .and_then(|origin| origin.join("app").ok())
        .map(|home| format!(", or from Home at {home}"))
        .unwrap_or_default();
    format!("No cloud workspaces yet. Create one with `haarness cloud workspace create`{home}.")
}

fn print_list(value: &Value, label: &str, workspace: bool, empty: &str) {
    if let Some(items) = value["items"].as_array() {
        for item in items {
            println!(
                "{}  {}  {}",
                item["id"].as_str().unwrap_or(""),
                item[label].as_str().unwrap_or(""),
                if workspace {
                    item["observedState"].as_str().unwrap_or("")
                } else {
                    "template"
                }
            );
        }
        if items.is_empty() {
            println!("{empty}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    /// Signing in to a new account says what it needs before Cloud models
    /// answer; an account that can pay hears that Cloud is ready.
    #[test]
    fn signing_in_to_a_new_account_says_where_to_start() {
        let summary = |fields: Value| -> haarness_account::billing::Summary {
            let mut base = json!({
                "accountId": "a", "accountName": "Sam", "plan": "No plan", "subscriptionStatus": null,
                "accountStatus": "active", "includedCredits": "0.000000", "purchasedCredits": "0.000000",
                "heldCredits": "0", "cloudUnits": "0.00", "cloudUnitsHeld": "0.00", "cancelAtPeriodEnd": false,
                "overageOptIn": false, "billingUrl": "https://haarness.ai/app/billing?accountId=a",
                "usageUrl": "https://haarness.ai/app/billing/usage?accountId=a", "trialAvailable": true,
            });
            for (key, value) in fields.as_object().unwrap() {
                base[key] = value.clone();
            }
            serde_json::from_value(base).unwrap()
        };
        assert_eq!(
            signed_in_line("sam@example.com", Some(&summary(json!({})))),
            "Signed in as sam@example.com. This account has no Haarness Cloud credits yet: start \
             the free trial or choose a plan at https://haarness.ai/app/billing?accountId=a"
        );
        assert_eq!(
            signed_in_line(
                "sam@example.com",
                Some(&summary(json!({"trialAvailable": false})))
            ),
            "Signed in as sam@example.com. This account has no Haarness Cloud credits: choose a \
             plan at https://haarness.ai/app/billing?accountId=a"
        );
        // A person's own new account starts with free starter credits.
        assert_eq!(
            signed_in_line(
                "sam@example.com",
                Some(&summary(json!({
                    "purchasedCredits": "1000.000000", "purchasedIsStarter": true, "purchasedPays": true,
                })))
            ),
            "Signed in as sam@example.com. Haarness Cloud is ready, with 1,000 free starter \
             credits. Run haarness in a project folder to start."
        );
        for (trial, advice) in [
            (true, "start the free trial, add credits or choose a plan"),
            (false, "add credits or choose a plan"),
        ] {
            assert_eq!(
                signed_in_line(
                    "sam@example.com",
                    Some(&summary(
                        json!({"purchasedIsStarter": true, "trialAvailable": trial})
                    ))
                ),
                format!(
                    "Signed in as sam@example.com. This account's free starter credits are used \
                     up: {advice} at https://haarness.ai/app/billing?accountId=a"
                )
            );
        }
        for ready in [
            Some(summary(
                json!({"plan": "pro", "includedCredits": "8000.000000"}),
            )),
            Some(summary(json!({
                "plan": "pro", "includedCredits": "8000.000000", "purchasedCredits": "1000.000000",
                "purchasedIsStarter": true,
            }))),
            None,
        ] {
            assert_eq!(
                signed_in_line("sam@example.com", ready.as_ref()),
                "Signed in as sam@example.com. Haarness Cloud is ready. Run haarness in a project \
                 folder to start."
            );
        }
    }

    /// Desktop's "Start free trial" opens the web's trial entry (Home, with
    /// the trial button in view and one press from the card step), for the
    /// account Desktop shows, as its Billing links do.
    #[tokio::test]
    async fn the_trial_link_opens_the_trial_entry_for_the_account_shown() {
        let dir = std::env::temp_dir().join(format!("haarness-trial-link-{}", uuid::Uuid::now_v7()));
        let config = Config::new("https://cloud.example.com", dir.clone(), "haarness-cli").unwrap();
        let client = Client::new(config.clone()).unwrap();
        let opened = || async {
            let value = rpc(&client, json!({"action":"web","page":"trial"})).await.unwrap();
            let url = reqwest::Url::parse(value["url"].as_str().unwrap()).unwrap();
            (url.path().to_owned(), url.query().map(str::to_owned))
        };
        assert_eq!(opened().await, ("/app".into(), Some("trial=start".into())));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("account.json"),
            json!({"apiUrl": config.api_url, "accountId": "a"}).to_string(),
        )
        .unwrap();
        assert_eq!(
            opened().await,
            ("/app".into(), Some("trial=start&accountId=a".into()))
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn cloud_lists_follow_pages_and_preserve_account_filters() {
        use axum::{Json, Router, extract::Query, routing::get};
        let cursor = uuid::Uuid::now_v7().to_string();
        let app = Router::new().route(
            "/api/v1/workspaces",
            get(
                move |Query(q): Query<std::collections::HashMap<String, String>>| {
                    let cursor = cursor.clone();
                    async move {
                        assert_eq!(q.get("accountId").map(String::as_str), Some("account"));
                        assert_eq!(q.get("cloudAgentId").map(String::as_str), Some("agent"));
                        Json(if let Some(value) = q.get("cursor") {
                            assert_eq!(value, &cursor);
                            json!({"items":[{"id":"second"}],"nextCursor":null})
                        } else {
                            json!({"items":[{"id":"first"}],"nextCursor":cursor})
                        })
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let dir =
            std::env::temp_dir().join(format!("haarness-cloud-pages-{}", uuid::Uuid::now_v7()));
        let config = Config::new(&url, dir.clone(), "haarness-cli").unwrap();
        haarness_account::credentials::save(
            &config.path(),
            &haarness_account::Credentials {
                api_url: url,
                access_token: "fixture-access".into(),
                refresh_token: "fixture-refresh".into(),
                access_expires_at: chrono::Utc::now() + chrono::Duration::hours(1),
            },
        )
        .unwrap();
        let result = list_all(
            &Client::new(config).unwrap(),
            "api/v1/workspaces?accountId=account&cloudAgentId=agent",
        )
        .await;
        server.abort();
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(
            result.unwrap(),
            json!({"items":[{"id":"first"},{"id":"second"}],"nextCursor":null})
        );
    }
    #[tokio::test]
    async fn desktop_relay_sign_in_has_headroom_and_renews_a_refused_one() {
        use axum::{Json, Router, routing::post};
        let renewals = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = renewals.clone();
        let app = Router::new().route(
            "/oauth/token",
            post(move || {
                let count = counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                async move {
                    Json(json!({"access_token":format!("renewed-{count}"),"refresh_token":format!("refresh-{count}"),"expires_in":600}))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let dir =
            std::env::temp_dir().join(format!("haarness-relay-auth-{}", uuid::Uuid::now_v7()));
        let config = Config::new(&url, dir.clone(), "haarness-cli").unwrap();
        haarness_account::credentials::save(
            &config.path(),
            &haarness_account::Credentials {
                api_url: url.clone(),
                access_token: "fixture-access".into(),
                refresh_token: "fixture-refresh".into(),
                access_expires_at: chrono::Utc::now() + chrono::Duration::hours(1),
            },
        )
        .unwrap();
        let config_path = config.path();
        let client = Client::new(config).unwrap();
        let current = rpc(&client, json!({"action":"remote-auth"})).await.unwrap();
        let renewed = rpc(
            &client,
            json!({"action":"remote-auth","rejected":"fixture-access"}),
        )
        .await
        .unwrap();
        assert_eq!(current["token"], "fixture-access");
        assert_eq!(current["apiUrl"], url);
        assert!(current["expiresAt"].as_str().is_some());
        assert_eq!(renewed["token"], "renewed-1");
        assert_eq!(renewals.load(std::sync::atomic::Ordering::SeqCst), 1);
        // One that would expire within five minutes is renewed before Desktop gets it.
        haarness_account::credentials::save(
            &config_path,
            &haarness_account::Credentials {
                api_url: url.clone(),
                access_token: "almost-expired".into(),
                refresh_token: "refresh-1".into(),
                access_expires_at: chrono::Utc::now() + chrono::Duration::minutes(3),
            },
        )
        .unwrap();
        let fresh = rpc(&client, json!({"action":"remote-auth"})).await.unwrap();
        assert_eq!(fresh["token"], "renewed-2");
        let expires: chrono::DateTime<chrono::Utc> =
            serde_json::from_value(fresh["expiresAt"].clone()).unwrap();
        assert!(expires > chrono::Utc::now() + chrono::Duration::minutes(9));
        server.abort();
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn cloud_workspace_commands_and_the_former_session_name() {
        let args = crate::Cli::try_parse_from([
            "haarness",
            "cloud",
            "workspace",
            "create",
            "--agent",
            "template-id",
            "--title",
            "Independent work",
            "--json",
        ])
        .unwrap();
        assert!(matches!(
            args.command,
            Some(crate::Command::Cloud(CloudArgs {
                command: CloudCommand::Workspace {
                    command: WorkspaceCommand::Create { json: true, .. }
                }
            }))
        ));
        assert!(crate::Cli::try_parse_from(["haarness", "cloud", "workspace", "create"]).is_ok());
        // The former workspace commands' title and repository still parse.
        assert!(matches!(
            crate::Cli::try_parse_from([
                "haarness",
                "cloud",
                "workspace",
                "create",
                "Parser fix",
                "--repo",
                "https://example.test/repo.git"
            ])
            .unwrap()
            .command,
            Some(crate::Command::Cloud(CloudArgs {
                command: CloudCommand::Workspace {
                    command: WorkspaceCommand::Create {
                        name: Some(_),
                        repo: Some(_),
                        ..
                    }
                }
            }))
        ));
        assert!(
            crate::Cli::try_parse_from([
                "haarness",
                "cloud",
                "workspace",
                "create",
                "--file",
                "workspace.json",
                "--stopped"
            ])
            .is_ok()
        );
        assert!(
            crate::Cli::try_parse_from([
                "haarness",
                "cloud",
                "workspace",
                "update",
                "workspace-id",
                "--file",
                "settings.json"
            ])
            .is_ok()
        );
        for command in [
            &["rename", "workspace-id", "New title"][..],
            &["delete", "workspace-id"],
            &["show", "workspace-id"],
            &["attach", "workspace-id"],
            &["list", "--agent", "template-id"],
        ] {
            let args = [&["haarness", "cloud", "workspace"][..], command].concat();
            assert!(crate::Cli::try_parse_from(args).is_ok(), "{command:?}");
        }
        assert!(
            crate::Cli::try_parse_from([
                "haarness",
                "cloud",
                "agent",
                "create",
                "--file",
                "agent.json"
            ])
            .is_ok()
        );
        // Scripts written before the rename keep working, and help no longer
        // offers the old name.
        assert!(matches!(
            crate::Cli::try_parse_from(["haarness", "cloud", "session", "list"])
                .unwrap()
                .command,
            Some(crate::Command::Cloud(CloudArgs {
                command: CloudCommand::Workspace {
                    command: WorkspaceCommand::List { .. }
                }
            }))
        ));
        let help = <crate::Cli as clap::CommandFactory>::command()
            .find_subcommand_mut("cloud")
            .unwrap()
            .render_help()
            .to_string();
        assert!(help.contains("workspace"));
        assert!(!help.to_lowercase().contains("session"), "{help}");
    }
    #[test]
    fn an_empty_workspace_list_points_at_creating_one() {
        assert_eq!(
            no_workspaces_hint(Some("https://cloud.example.test/".parse().unwrap())),
            "No cloud workspaces yet. Create one with `haarness cloud workspace create`, or from Home at https://cloud.example.test/app."
        );
        assert!(!no_workspaces_hint(None).contains("agent"));
    }
    #[test]
    fn identifiers_cannot_change_the_cloud_api_path() {
        assert!(id(&json!({"id":"../../api-keys"})).is_err());
        assert!(id(&json!({"id":uuid::Uuid::now_v7().to_string()})).is_ok());
    }
}

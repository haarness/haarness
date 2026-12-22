//! Usage statistics (docs/USAGE-STATISTICS.md): daily counts of chats, turns,
//! tokens, models and tool calls, and what failed and why, shared with
//! Haarness Cloud unless turned off.
//!
//! What is sent is computed from the local history by `haarness_insights`,
//! one snapshot per UTC day for the last week. Cloud replaces a day's snapshot
//! instead of adding to it, so retries, several servers and restarts never
//! count anything twice.
use anyhow::{Context as _, Result, bail};
use chrono::{DateTime, Duration, Utc};
use clap::{Args, Subcommand};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

mod scrub;

/// `0`, `false`, `off`, `no` or `disabled` turns usage statistics off;
/// `1`, `true`, `on` or `yes` turns them on whatever the settings say.
pub(crate) const ENV: &str = "HAARNESS_TELEMETRY";
const ENDPOINT: &str = "api/v1/telemetry/usage";
const WINDOW_DAYS: u32 = 7;
const UPLOAD_EVERY: Duration = Duration::hours(6);
/// After a failed attempt the next one waits this long, so an install that
/// cannot reach Cloud (offline, behind a proxy, during an outage) tries twice
/// an hour, not at every check.
const RETRY_AFTER: Duration = Duration::minutes(30);
const FIRST_CHECK_AFTER: std::time::Duration = std::time::Duration::from_secs(60);
/// A check only reads the state file unless a report is due (`due`), so it can
/// be frequent: a report after signing in in another process goes out minutes
/// later instead of at the next half hour.
const CHECK_EVERY: std::time::Duration = std::time::Duration::from_secs(5 * 60);
/// The most a sign-in spends on the report that links this install.
const AFTER_SIGN_IN: std::time::Duration = std::time::Duration::from_secs(5);
/// `State::sent_as` for a report sent signed out.
const SIGNED_OUT: &str = "signed-out";
/// The most failed turns a day reports (its latest), the most tool error rows
/// and versions, and how many characters of words each keeps.
const MAX_FAILURES_PER_DAY: usize = 50;
const MAX_TOOL_ERRORS_PER_DAY: usize = 40;
const MAX_VERSIONS_PER_DAY: usize = 10;
const FAILURE_WORDS: usize = 500;
const TOOL_ERROR_WORDS: usize = 300;

/// Tools whose errors are Haarness's own words about the call (with the path,
/// address or name it was about), reported scrubbed. Any other tool's error
/// can be a program's output, a page, a screen or someone else's server's
/// words, and only counts.
const TOOL_ERROR_WORDS_OF: &[&str] = &[
    "agent_switch",
    "apply_patch",
    "bash_output",
    "bash_stop",
    "batch",
    "edit",
    "glob",
    "grep",
    "image_generate",
    "list",
    "load_tool",
    "lsp",
    "multiedit",
    "preview",
    "question",
    "read",
    "schedule",
    "session_wait",
    "skill",
    "StructuredOutput",
    "task",
    "task_abort",
    "todo",
    "todoread",
    "todowrite",
    "video_generate",
    "webfetch",
    "websearch",
    "workflow",
    "write",
];

/// Built-in tools reported by name. Any other tool (plugins, extensions, MCP
/// servers) is counted as `mcp` or `other`, so custom names never leave; a
/// name the model made up counts as `other` too.
const BUILTIN_TOOLS: &[&str] = &[
    "agent_manage",
    "agent_switch",
    "apply_patch",
    "bash",
    "bash_output",
    "bash_stop",
    "batch",
    "capability_manage",
    "cloud_agent_manage",
    "cloud_chat",
    "cloud_schedule",
    "cloud_workspace",
    "command_manage",
    "edit",
    "execute",
    "get_goal",
    "glob",
    "grep",
    "image_generate",
    "list",
    "load_tool",
    "lsp",
    "marketplace_manage",
    "mcp_manage",
    "mcp_resource_list",
    "mcp_resource_read",
    "memory_delete",
    "memory_list",
    "memory_read",
    "memory_save",
    "memory_search",
    "multiedit",
    "plugin_manage",
    "preview",
    "propose_goal_criteria",
    "question",
    "read",
    "schedule",
    "session_manage",
    "session_message",
    "session_rename",
    "session_wait",
    "skill",
    "skill_manage",
    "StructuredOutput",
    "task",
    "task_abort",
    "todo",
    "todoread",
    "todowrite",
    "update_goal",
    "video_generate",
    "webfetch",
    "websearch",
    "workflow",
    "write",
];

/// Providers Haarness ships, reported by name; a model only when Haarness
/// ships it too (`other` for fine-tunes and anything else). Other provider
/// ids are names people chose for their own gateways: reported as `custom`,
/// without the model. Local runtimes report `local` models, since a local
/// model's name can be private.
const NATIVE_PROVIDERS: &[&str] = &[
    "haarness",
    "openai",
    "anthropic",
    "gemini",
    "github-copilot",
    "xai",
    "azure",
    "google-vertex",
    "amazon-bedrock",
];
const LOCAL_PROVIDERS: &[&str] = &["ollama", "lmstudio"];
/// Native providers whose model ids are the account's own deployment names,
/// ARNs or endpoints: reported as `custom` models.
const DEPLOYMENT_PROVIDERS: &[&str] = &["azure", "google-vertex", "amazon-bedrock"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Source {
    Default,
    Settings,
    Environment,
    DoNotTrack,
}

/// Whether usage statistics are on, and what decided it.
#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Setting {
    pub(crate) enabled: bool,
    pub(crate) source: Source,
    /// False when an environment variable decides; the settings toggle cannot.
    pub(crate) editable: bool,
}

fn global_files(config_dir: &Path) -> [PathBuf; 2] {
    [
        config_dir.join("haarness.jsonc"),
        config_dir.join("haarness.json"),
    ]
}

/// Global configuration only: a project's configuration can never turn
/// usage statistics on (or off) for everyone using the machine.
fn configured(config_dir: &Path) -> Option<bool> {
    global_files(config_dir).iter().rev().find_map(|path| {
        crate::jsonconfig::read_json(path)
            .ok()
            .flatten()?
            .get("telemetry")?
            .get("usage")?
            .as_bool()
    })
}

pub(crate) fn setting(config_dir: &Path) -> Setting {
    let environment = std::env::var(ENV).ok().and_then(|value| {
        match value.trim().to_ascii_lowercase().as_str() {
            "0" | "false" | "off" | "no" | "disabled" => Some(false),
            "1" | "true" | "on" | "yes" | "enabled" => Some(true),
            _ => None,
        }
    });
    if let Some(enabled) = environment {
        return Setting {
            enabled,
            source: Source::Environment,
            editable: false,
        };
    }
    if std::env::var("DO_NOT_TRACK").is_ok_and(|value| matches!(value.trim(), "1" | "true")) {
        return Setting {
            enabled: false,
            source: Source::DoNotTrack,
            editable: false,
        };
    }
    configured(config_dir).map_or(
        Setting {
            enabled: true,
            source: Source::Default,
            editable: true,
        },
        |enabled| Setting {
            enabled,
            source: Source::Settings,
            editable: true,
        },
    )
}

pub(crate) fn set_enabled(config_dir: &Path, enabled: bool) -> Result<()> {
    fs::create_dir_all(config_dir)?;
    let target = global_files(config_dir)
        .into_iter()
        .find(|path| path.exists())
        .unwrap_or_else(|| config_dir.join("haarness.json"));
    crate::jsonconfig::write_entry(
        &target,
        &crate::jsonconfig::SaveScope::Global,
        "telemetry",
        "usage",
        Some(json!(enabled)),
    )
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct State {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    install_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_upload_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_error: Option<String>,
    /// When the last attempt failed: the next waits `RETRY_AFTER`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_failure_at: Option<DateTime<Utc>>,
    /// When a check last found nothing to send.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checked_empty_at: Option<DateTime<Utc>>,
    /// The history's `history_mark` after that check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    empty_history: Option<u64>,
    /// Whom the last report was sent as: the sign-in to Haarness Cloud
    /// (`haarness_account::Config::sign_in_id`), which it carried or tried
    /// to, or `SIGNED_OUT`. Haarness 0.1.27 and earlier did not keep it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sent_as: Option<String>,
    /// When a report last went out as each sign-in of the last six hours
    /// (`sent_as` among them): servers on this computer signed in otherwise
    /// each send as themselves once, not in turns at every check.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    sent_as_at: std::collections::BTreeMap<String, DateTime<Utc>>,
}

/// What asks for a report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Trigger {
    /// A server's scheduled check.
    Schedule,
    /// Signing in to Haarness Cloud just now.
    SignIn,
    /// `haarness telemetry send`.
    Asked,
}

/// Whether a report goes out now. Asked for, it always does. Otherwise one is
/// due when none was ever sent, when the last is six hours old, or when the
/// person signed in to Haarness Cloud after it (perhaps as someone else), so
/// the install is linked to their account now and not hours later. A failed
/// attempt holds the next scheduled one back for `RETRY_AFTER`. `signed_in_as`:
/// the current sign-in, if any. See also `idle_since_empty`.
fn due(state: &State, now: DateTime<Utc>, signed_in_as: Option<&str>, trigger: Trigger) -> bool {
    if trigger == Trigger::Asked {
        return true;
    }
    // A sign-in made just now shows that Cloud answers: its report goes at once.
    if trigger == Trigger::Schedule
        && state
            .last_failure_at
            .is_some_and(|at| now - at < RETRY_AFTER)
    {
        return false;
    }
    let Some(last) = state.last_upload_at else {
        return true;
    };
    if now - last >= UPLOAD_EVERY {
        return true;
    }
    match (signed_in_as, state.sent_as.as_deref()) {
        (Some(now_as), Some(sent_as)) if now_as != sent_as => {
            trigger == Trigger::SignIn
                // Another server on this computer may be signed in otherwise
                // (an API key in its environment, another Cloud): a scheduled
                // check sends as this sign-in only if it has not gone out in
                // six hours.
                || state
                    .sent_as_at
                    .get(now_as)
                    .is_none_or(|at| now - *at >= UPLOAD_EVERY)
        }
        // A report from 0.1.27 or earlier does not say whom it was sent as.
        // Signed in then, it carried the account, so a scheduled check sends
        // nothing extra; a sign-in made just now is linked at once.
        (Some(_), None) => trigger == Trigger::SignIn,
        // Sent as this sign-in already, or signed out since: the next report
        // waits its turn.
        (Some(_), Some(_)) | (None, _) => false,
    }
}

/// Whether a scheduled check can skip reading the history: the last check
/// found nothing to send, under six hours ago, and no history database has
/// been written since (`history`: the `history_mark` now, read only when
/// needed). An idle install then looks at file times, not at every database,
/// and the first chat after it is still reported at the next check.
fn idle_since_empty(
    state: &State,
    now: DateTime<Utc>,
    trigger: Trigger,
    history: impl FnOnce() -> u64,
) -> bool {
    trigger == Trigger::Schedule
        && state
            .checked_empty_at
            .is_some_and(|at| now - at < UPLOAD_EVERY)
        && state.empty_history.is_some_and(|mark| mark == history())
}

/// When the history was last written: the newest modification time, in
/// nanoseconds, of the workspaces' databases and their write-ahead logs (0
/// when there are none). Reads file times only.
fn history_mark(data: &Path) -> u64 {
    let newest = |directory: &Path| {
        ["haarness.db", "haarness.db-wal"]
            .iter()
            .filter_map(|name| {
                fs::metadata(directory.join(name))
                    .and_then(|m| m.modified())
                    .ok()
            })
            .filter_map(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|since| u64::try_from(since.as_nanos()).unwrap_or(u64::MAX))
            .max()
            .unwrap_or(0)
    };
    let mut mark = newest(data);
    if let Ok(entries) = fs::read_dir(data.join("workspaces")) {
        for entry in entries.flatten() {
            mark = mark.max(newest(&entry.path()));
        }
    }
    mark
}

/// Notes a report that went out at `now` as `signed_in_as`.
fn record_sent(state: &mut State, now: DateTime<Utc>, signed_in_as: Option<&str>) {
    state.last_upload_at = Some(now);
    state.last_error = None;
    state.last_failure_at = None;
    state.checked_empty_at = None;
    state.empty_history = None;
    let sent_as = signed_in_as.unwrap_or(SIGNED_OUT).to_owned();
    state.sent_as_at.insert(sent_as.clone(), now);
    state.sent_as_at.retain(|_, at| now - *at < UPLOAD_EVERY);
    state.sent_as = Some(sent_as);
}

/// The current sign-in to Haarness Cloud, named for this install
/// (`haarness_account::Config::sign_in_id`), if any.
fn signed_in_as(data: &Path) -> Option<String> {
    // Read without writing the state at every check; created the first time.
    let install = match read_state(data).install_id {
        Some(install) => install,
        None => install_id(data).ok()?,
    };
    haarness_account::Config::from_env()
        .ok()
        .and_then(|config| config.sign_in_id(&install))
}

fn directory(data: &Path) -> PathBuf {
    data.join("telemetry")
}

fn read_state(data: &Path) -> State {
    fs::read(directory(data).join("state.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn write_state(data: &Path, state: &State) -> Result<()> {
    let directory = directory(data);
    fs::create_dir_all(&directory)?;
    let path = directory.join("state.json");
    let temporary = directory.join(format!("state.{}.tmp", std::process::id()));
    fs::write(&temporary, serde_json::to_vec_pretty(state)?)?;
    fs::rename(&temporary, &path)?;
    Ok(())
}

/// Serializes read-modify-write of `state.json` across processes.
fn with_state<T>(data: &Path, change: impl FnOnce(&mut State) -> T) -> Result<T> {
    let directory = directory(data);
    fs::create_dir_all(&directory)?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(directory.join("state.lock"))?;
    fs2::FileExt::lock_exclusive(&lock)?;
    let mut state = read_state(data);
    let value = change(&mut state);
    write_state(data, &state)?;
    Ok(value)
}

/// A random id for this installation, created the first time it is needed.
/// It identifies the computer's reports, never the person.
fn install_id(data: &Path) -> Result<String> {
    with_state(data, |state| {
        state
            .install_id
            .get_or_insert_with(|| uuid::Uuid::new_v4().to_string())
            .clone()
    })
}

fn os() -> &'static str {
    match std::env::consts::OS {
        "macos" => "macos",
        "linux" => "linux",
        "windows" => "windows",
        _ => "other",
    }
}

fn arch() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "aarch64",
        "x86_64" => "x86_64",
        _ => "other",
    }
}

/// Keeps a reported name to the characters and length Cloud accepts.
fn clean(value: &str) -> String {
    let cleaned: String = value
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || "._:/@+-".contains(*c))
        .take(100)
        .collect();
    if cleaned.is_empty() {
        "other".to_owned()
    } else {
        cleaned
    }
}

fn reported_model(provider: &str, model: &str) -> (String, String) {
    if DEPLOYMENT_PROVIDERS.contains(&provider) {
        (clean(provider), "custom".to_owned())
    } else if NATIVE_PROVIDERS.contains(&provider)
        || haarness_providers::compatible_preset(provider).is_some()
    {
        let model = if haarness_providers::ships_model(provider, model) {
            clean(model)
        } else {
            "other".to_owned()
        };
        (clean(provider), model)
    } else if LOCAL_PROVIDERS.contains(&provider) {
        (clean(provider), "local".to_owned())
    } else {
        ("custom".to_owned(), "custom".to_owned())
    }
}

/// A tool's reported name: Haarness's own by name (the browser's and
/// computer use's as their groups), every MCP tool as `mcp`, and anything
/// else (an extension's tool, a name a model made up) as `other`.
fn reported_tool(name: &str) -> &str {
    if BUILTIN_TOOLS.contains(&name) {
        name
    } else if name.starts_with("mcp__") {
        "mcp"
    } else if name.starts_with("browser_") {
        "browser"
    } else if name.starts_with("mac_") {
        "computer"
    } else {
        "other"
    }
}

/// The names a person chose that `provider` and `model` stand for when they
/// are reported as `custom`, `other` or `local`: taken out of an error's words.
fn private_names<'a>(
    provider: &'a str,
    model: &'a str,
    reported: &(String, String),
) -> Vec<&'a str> {
    let mut names = Vec::new();
    if reported.0 != provider {
        names.push(provider);
    }
    if reported.1 != model {
        names.push(model);
        // A model id with its owner (`acme/private-7b`) can be quoted by its
        // last part.
        if let Some((_, last)) = model.rsplit_once('/') {
            names.push(last);
        }
    }
    names
}

/// A version as Cloud takes it; `unknown` for turns recorded before versions
/// were.
fn reported_version(version: Option<&str>) -> String {
    let version: String = version
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || "._+-".contains(*c))
        .take(64)
        .collect();
    if version.is_empty() {
        "unknown".to_owned()
    } else {
        version
    }
}

/// The day's latest failed turns: when, why (a kind from a closed list), on
/// which provider and model (named as [`reported_model`] names them) and
/// Haarness version, the turn's words scrubbed (see `scrub`), and how far it
/// got. A hook's words are the person's own script's and stay here.
fn reported_failures(rows: &[haarness_insights::FailedTurn]) -> Vec<Value> {
    let skip = rows.len().saturating_sub(MAX_FAILURES_PER_DAY);
    rows.iter()
        .skip(skip)
        .map(|row| {
            let reported = reported_model(&row.provider, &row.model);
            let message = if row.kind == haarness_insights::FailureKind::Hook {
                String::new()
            } else {
                scrub::words(
                    &row.error,
                    &private_names(&row.provider, &row.model, &reported),
                    FAILURE_WORDS,
                )
            };
            let (provider, model) = reported;
            json!({
                "turnId": row.id,
                "at": row.at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                "kind": row.kind.as_str(),
                "provider": provider,
                "model": model,
                "version": reported_version(row.version.as_deref()),
                "message": (!message.is_empty()).then_some(message),
                "durationMs": row.duration_ms,
                "toolCalls": row.tool_calls,
                "toolErrors": row.tool_errors,
                "inputTokens": row.input_tokens,
                "outputTokens": row.output_tokens,
                "lastTool": row.last_tool.as_deref().map(reported_tool),
            })
        })
        .collect()
}

/// The day's tool errors in words: one row per tool, provider, model,
/// version and scrubbed words, with how many calls answered so, the most
/// common first. Tools outside [`TOOL_ERROR_WORDS_OF`] only count, in `tools`.
fn reported_tool_errors(rows: &[haarness_insights::ToolError]) -> Vec<Value> {
    // (tool, provider, model, version, words) and how many calls said them.
    type Key = (String, String, String, String, String);
    let mut grouped: Vec<(Key, u64)> = Vec::new();
    for row in rows {
        let browser = haarness_server::browser::is_tool_name(&row.tool);
        if !TOOL_ERROR_WORDS_OF.contains(&row.tool.as_str()) && !browser {
            continue;
        }
        // Values after `expected` are Haarness's own only in a built-in
        // tool's schema; StructuredOutput's is the caller's.
        let schema = (BUILTIN_TOOLS.contains(&row.tool.as_str()) || browser)
            && row.tool != haarness_core::STRUCTURED_OUTPUT_TOOL_NAME;
        let cut = row.output.chars().count() >= haarness_insights::TOOL_ERROR_READ;
        let masking = |mask, paths, output: &str| Masking {
            mask,
            paths,
            schema,
            cut: cut && output.len() == row.output.len(),
        };
        let output = match without_hooks(&row.output) {
            None => std::borrow::Cow::Borrowed(HOOK_REFUSAL),
            Some(output) if browser => match browser_words(output, masking("<text>", true, output))
            {
                Some(words) => std::borrow::Cow::Owned(words),
                None => continue,
            },
            // A patch's refusal quotes lines of the person's file or patch.
            Some(output) if row.tool == "apply_patch" => {
                std::borrow::Cow::Owned(quoted_masked(output, masking("<code>", false, output)))
            }
            Some(output) if matches!(row.tool.as_str(), "bash_output" | "bash_stop") => {
                std::borrow::Cow::Owned(command_words(output, masking("<text>", true, output)))
            }
            Some(output) if row.tool == "preview" => std::borrow::Cow::Owned(quoted_masked(
                &MISSING_FILE.replace_all(output, "File not found: <path>"),
                masking("<text>", true, output),
            )),
            // Any tool's refusal can quote a model's value, a pattern, a
            // path or a permission rule.
            Some(output) => {
                std::borrow::Cow::Owned(quoted_masked(output, masking("<text>", true, output)))
            }
        };
        let reported = reported_model(&row.provider, &row.model);
        let message = scrub::words(
            &output,
            &private_names(&row.provider, &row.model, &reported),
            TOOL_ERROR_WORDS,
        );
        if message.is_empty() {
            continue;
        }
        // The browser's tools count as one, `browser`, as in `tools`; which
        // of them failed leads the words.
        let message = if browser {
            format!("{}: {message}", row.tool)
        } else {
            message
        };
        let key = (
            reported_tool(&row.tool).to_owned(),
            reported.0,
            reported.1,
            reported_version(row.version.as_deref()),
            message,
        );
        match grouped.iter_mut().find(|(k, _)| *k == key) {
            Some((_, errors)) => *errors += 1,
            None => grouped.push((key, 1)),
        }
    }
    // Most common first; the same count keeps the day's order.
    grouped.sort_by(|a, b| b.1.cmp(&a.1));
    grouped
        .into_iter()
        .take(MAX_TOOL_ERRORS_PER_DAY)
        .map(|((tool, provider, model, version, message), errors)| {
            json!({
                "tool": tool,
                "provider": provider,
                "model": model,
                "version": version,
                "message": message,
                "errors": errors,
            })
        })
        .collect()
}

/// What Haarness's own tool errors quote that is no one's data: patch
/// markers, its tools' fields and fixed values (the schedule shapes, the
/// browser's wait conditions). With the built-in tools' names, these stay
/// quoted as they are, so the words still say what was refused.
const FIXED_QUOTED: &[&str] = &[
    "*** Begin Patch",
    "*** End Patch",
    "*** End of File",
    "*** Add File",
    "*** Update File",
    "*** Delete File",
    "*** Move to",
    "at",
    "command",
    "content",
    "cron",
    "edits",
    "expression",
    "filePath",
    "id",
    "include",
    "input",
    "interval",
    "limit",
    "load",
    "mode",
    "new",
    "offset",
    "old",
    "once",
    "path",
    "pattern",
    "query",
    "replaceAll",
    "seconds",
    "signal",
    "text",
    "textGone",
    "type",
    "until",
    "url",
];

/// The masks the statistics put where an error quotes text: kept when
/// they are quoted, as one is in a browser key's `"<key>"`.
const OWN_MASKS: &[&str] = &["<code>", "<id>", "<key>", "<path>", "<text>"];

/// Whether `quoted` is Haarness's own fixed wording, kept as it is: one of
/// [`FIXED_QUOTED`] or a built-in tool's name, one of [`OWN_MASKS`], or
/// punctuation alone (`' '`, `'-'`, `` `..` ``).
fn fixed_quote(quoted: &str) -> bool {
    !quoted.chars().any(char::is_alphanumeric)
        || FIXED_QUOTED.contains(&quoted)
        || BUILTIN_TOOLS.contains(&quoted)
        || OWN_MASKS.contains(&quoted)
}

/// How [`quoted_masked`] reads a tool's error words.
#[derive(Clone, Copy)]
struct Masking<'a> {
    /// What stands for quoted text that is no path.
    mask: &'a str,
    /// Whether quoted text that reads as a path stands as `<path>`.
    paths: bool,
    /// Whether the values a refusal lists after `expected one of` or
    /// `expected` are from a built-in tool's own schema, and stay.
    schema: bool,
    /// Whether the words were cut short (insights keeps the first
    /// [`haarness_insights::TOOL_ERROR_READ`] characters), so nothing on
    /// their last line is known to close a quote.
    cut: bool,
}

/// Whether `character` can be part of a word, for where quotes open and close.
fn in_a_word(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}

/// The byte offsets in `line`, which opens with `quote`, of the quotes that
/// can close it, first to last: unescaped (for a double quote), before no
/// letter, and for a single quote after no space and before no other
/// single quote (so `file's` and `' '` quote nothing).
fn closes(line: &str, quote: char) -> Vec<usize> {
    let mut found = Vec::new();
    let mut escaped = false;
    let mut previous = quote;
    for (index, character) in line.char_indices().skip(1) {
        if character == quote
            && !escaped
            && line[index + 1..]
                .chars()
                .next()
                .is_none_or(|after| !in_a_word(after) && (quote != '\'' || after != '\''))
            && (quote != '\'' || (index > 1 && !previous.is_whitespace()))
        {
            found.push(index);
        }
        escaped = quote == '"' && !escaped && character == '\\';
        previous = character;
    }
    found
}

/// Whether the quoted text `text` holds its own quote character (unescaped,
/// and for a single quote not inside a word as an apostrophe is), so where
/// it seems to close may be inside it: `` `x = `acme` + 1` ``.
fn holds_quote(text: &str, quote: char) -> bool {
    let mut escaped = false;
    let mut previous = quote;
    for character in text.chars() {
        if character == quote && !escaped && (quote != '\'' || !in_a_word(previous)) {
            return true;
        }
        escaped = quote == '"' && !escaped && character == '\\';
        previous = character;
    }
    false
}

/// What the character at `at` in `words` opens.
enum Quoted {
    /// No quoted text: no quote, or an apostrophe (a single quote opens
    /// only after no letter and before no space).
    Not,
    /// Quoted text that the first of these closes, which are the offsets
    /// from `at` of the quotes on its line that can close it (see
    /// [`closes`]).
    Closed(Vec<usize>),
    /// Quoted text that nothing on its line closes, or on the last line of
    /// words that were cut short.
    Open,
}

fn quoted(words: &str, at: usize, cut: bool) -> Quoted {
    let rest = &words[at..];
    let line = &rest[..rest.find('\n').unwrap_or(rest.len())];
    let Some(quote) = line.chars().next() else {
        return Quoted::Not;
    };
    let opens = match quote {
        '"' | '`' => true,
        '\'' => {
            words[..at]
                .chars()
                .next_back()
                .is_none_or(|before| !in_a_word(before) && before != '\'')
                && line[1..]
                    .chars()
                    .next()
                    .is_some_and(|first| !first.is_whitespace() && first != '\'')
        }
        _ => false,
    };
    if !opens {
        return Quoted::Not;
    }
    let closes = closes(line, quote);
    if closes.is_empty() || (cut && line.len() == rest.len()) {
        Quoted::Open
    } else {
        Quoted::Closed(closes)
    }
}

/// How apply_patch says what a patch began with instead of its first
/// marker: the person's line, quoted in backticks it may hold itself.
const FIRST_LINE_WAS: &str = "the first line was `";

/// `words` with the text they quote (in double quotes, backticks or single
/// quotes: a model's value, a person's file, path, pattern or rule) masked:
/// as `<path>` when it reads as a path and `paths` is set, else as `mask`.
/// Haarness's own fixed wording stays ([`fixed_quote`]), and so do the
/// values a built-in tool's schema allows, which a refusal lists after
/// `expected one of` or `expected`. Where the words cannot say where
/// quoted text ends, more is masked: to the end of the line when nothing
/// closes it there (it was cut short, or the quote is the person's), to the
/// last close on the line when it holds its own quote character, and after
/// apply_patch's "the first line was `".
fn quoted_masked(words: &str, masking: Masking) -> String {
    let mut masked = String::with_capacity(words.len());
    let mut at = 0;
    while let Some(character) = words[at..].chars().next() {
        let rest = &words[at..];
        let line = &rest[..rest.find('\n').unwrap_or(rest.len())];
        if masking.schema
            && let Some(listed) = rest
                .starts_with("expected one of [")
                .then(|| line.find(']'))
                .flatten()
        {
            masked.push_str(&rest[..=listed]);
            at += listed + 1;
            continue;
        }
        if masking.schema
            && rest.starts_with("expected ")
            && let Quoted::Closed(closes) = quoted(words, at + "expected ".len(), masking.cut)
            && !holds_quote(
                &rest["expected ".len() + 1.."expected ".len() + closes[0]],
                rest["expected ".len()..].chars().next().unwrap_or_default(),
            )
        {
            let end = "expected ".len() + closes[0] + 1;
            masked.push_str(&rest[..end]);
            at += end;
            continue;
        }
        if line.starts_with(FIRST_LINE_WAS) {
            masked.push_str(FIRST_LINE_WAS);
            masked.push_str(masking.mask);
            masked.push('`');
            at += line.len();
            continue;
        }
        let len = match quoted(words, at, masking.cut) {
            Quoted::Not => {
                masked.push(character);
                at += character.len_utf8();
                continue;
            }
            Quoted::Closed(closes) => {
                let first = &line[1..closes[0]];
                if fixed_quote(first) {
                    masked.push_str(&line[..=closes[0]]);
                    at += closes[0] + 1;
                    continue;
                }
                Some(if holds_quote(first, character) {
                    closes[closes.len() - 1] + 1
                } else {
                    closes[0] + 1
                })
            }
            Quoted::Open => None,
        };
        let quoted = &line[1..len.map_or(line.len(), |len| len - 1)];
        let path = masking.paths && (quoted.contains(['/', '\\']) || quoted.starts_with('~'));
        masked.push(character);
        masked.push_str(if path { "<path>" } else { masking.mask });
        if len.is_some() {
            masked.push(character);
        }
        at += len.unwrap_or(line.len());
    }
    masked
}

/// What a preview could not find, which names the person's file.
static MISSING_FILE: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(r"File not found: .*").expect("valid pattern"));

/// A tool error's words in place of a hook's refusal.
const HOOK_REFUSAL: &str = "refused by a hook";

/// Where Haarness says a hook refused a call, around the hook's own words.
static HOOK_REFUSED: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(
        r"by a PreToolUse hook|^(?:permission denied: )?A permission hook |blocked by a hook",
    )
    .expect("valid pattern")
});

/// A tool error without what hooks said, which is the person's own
/// scripts' words: what they added to the answer (`<hook-context>`,
/// `<hook-feedback>`) is cut off, and `None` when a hook refused the call.
fn without_hooks(output: &str) -> Option<&str> {
    let output = ["<hook-context>", "<hook-feedback>"]
        .iter()
        .filter_map(|block| output.find(block))
        .min()
        .map_or(output, |at| output[..at].trim_end());
    (!HOOK_REFUSED.is_match(output)).then_some(output)
}

/// A command's id (`cmd-0a1b2c3d4e`), or what a model gave as one.
static COMMAND_ID: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(r"\bcmd-[0-9A-Za-z]+|(?:no command) .*? (?:in this chat)")
        .expect("valid pattern")
});

/// What of a `bash_output` or `bash_stop` refusal is Haarness's own words:
/// its first line, without the chat's commands it lists (their command
/// lines among them), ids and quoted text masked.
fn command_words(output: &str, masking: Masking) -> String {
    let first = output.lines().next().unwrap_or_default();
    let first = first
        .split(" This chat's commands are:")
        .next()
        .unwrap_or_default();
    let cut = masking.cut && first.len() == output.len();
    let first = quoted_masked(first, Masking { cut, ..masking });
    let first = SIGNAL.replace_all(&first, "${1}<text>");
    COMMAND_ID
        .replace_all(&first, |found: &regex::Captures| {
            if found[0].starts_with("no command") {
                "no command <id> in this chat".to_owned()
            } else {
                "<id>".to_owned()
            }
        })
        .into_owned()
}

/// The signal a model asked `bash_stop` to send, which it wrote.
static SIGNAL: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(r"(signal must be INT, TERM or KILL, not ).*").expect("valid pattern")
});

/// A stack trace's line (`    at render (app.js:3:9)`).
static STACK_LINE: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(r"(?m)^\s+at \S").expect("valid pattern"));

/// A key a browser call was asked to press, which the person may have typed.
static PRESSED_KEY: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(r#"Unknown key( modifier)? "(?:[^"\\]|\\.)*""#).expect("valid pattern")
});

/// What of a browser tool's error is Haarness's own words: the text before
/// ` Details:`, after which a host puts what a page, its scripts or the
/// browser said, with a pressed key and quoted text masked. What is left with a stack trace
/// is an error a script threw in the page: of one of Haarness's own (an
/// `Error` its select, check or fill threw), the first line, which says
/// what was wrong; `None` for a page script's.
fn browser_words(output: &str, masking: Masking) -> Option<String> {
    let mut own = output.split(" Details:").next().unwrap_or_default();
    if STACK_LINE.is_match(own) || own.contains("<anonymous>") {
        let first = own.lines().next().unwrap_or_default();
        if !first.starts_with("Error: ") || first.contains("<anonymous>") {
            return None;
        }
        own = first;
    }
    let cut = masking.cut && own.len() == output.len();
    Some(quoted_masked(
        &PRESSED_KEY.replace_all(own, "Unknown key$1 \"<key>\""),
        Masking { cut, ..masking },
    ))
}

/// The day's turns by the Haarness version that ran them, the most turns
/// first.
fn reported_versions(rows: &[haarness_insights::VersionUsage]) -> Vec<Value> {
    let mut versions: Vec<(String, [u64; 4])> = Vec::new();
    for row in rows {
        let version = reported_version(row.version.as_deref());
        let counts = [row.turns, row.completed, row.failed, row.interrupted];
        match versions.iter_mut().find(|(v, _)| *v == version) {
            Some((_, total)) => {
                for (total, count) in total.iter_mut().zip(counts) {
                    *total += count;
                }
            }
            None => versions.push((version, counts)),
        }
    }
    versions.sort_by(|a, b| b.1[0].cmp(&a.1[0]).then_with(|| a.0.cmp(&b.0)));
    versions
        .into_iter()
        .take(MAX_VERSIONS_PER_DAY)
        .map(|(version, [turns, completed, failed, interrupted])| {
            json!({
                "version": version,
                "turns": turns,
                "completedTurns": completed,
                "failedTurns": failed,
                "interruptedTurns": interrupted,
            })
        })
        .collect()
}

/// A day's fields that a Haarness Cloud older than them refuses: it knows
/// every field it takes and refuses the rest.
const DETAIL_FIELDS: [&str; 3] = ["failures", "toolErrorMessages", "versions"];

/// Whether Haarness Cloud refused a report for its failure details, as one
/// older than them does: by a field's name, or by its size.
fn refuses_details(status: reqwest::StatusCode, refusal: &str) -> bool {
    status == reqwest::StatusCode::PAYLOAD_TOO_LARGE
        || (status == reqwest::StatusCode::BAD_REQUEST
            && DETAIL_FIELDS
                .iter()
                .any(|field| refusal.contains(&format!("unknown field `{field}`"))))
}

/// `report` without failure details, for a Haarness Cloud that doesn't take
/// them yet: everything else still counts.
fn without_details(report: &Value) -> Value {
    let mut report = report.clone();
    if let Some(days) = report["days"].as_array_mut() {
        for day in days {
            if let Some(day) = day.as_object_mut() {
                for field in DETAIL_FIELDS {
                    day.remove(field);
                }
            }
        }
    }
    report
}

fn has_details(report: &Value) -> bool {
    report["days"].as_array().is_some_and(|days| {
        days.iter()
            .any(|day| DETAIL_FIELDS.iter().any(|field| day.get(field).is_some()))
    })
}

fn cost(value: f64, priced: u64) -> Value {
    // No priced usage at all means the cost is unknown, not zero.
    if priced == 0 {
        Value::Null
    } else {
        json!((value * 1_000_000.0).round() / 1_000_000.0)
    }
}

/// The report exactly as it would be sent now.
pub(crate) fn report(data: &Path, now: DateTime<Utc>) -> Result<Value> {
    let days = haarness_insights::daily_usage(data, WINDOW_DAYS, now)?;
    let days: Vec<Value> = days
        .into_iter()
        .map(|day| {
            let total = &day.total;
            let mut models: Vec<(String, String, haarness_insights::Metrics)> = Vec::new();
            for row in &day.models {
                let (provider, model) = reported_model(&row.provider, &row.model);
                match models
                    .iter_mut()
                    .find(|(p, m, _)| *p == provider && *m == model)
                {
                    Some((_, _, metrics)) => add(metrics, &row.metrics),
                    None => models.push((provider, model, row.metrics.clone())),
                }
            }
            let mut tools: Vec<(String, u64, u64)> = Vec::new();
            for row in &day.tools {
                let name = reported_tool(&row.id).to_owned();
                match tools.iter_mut().find(|(n, _, _)| *n == name) {
                    Some((_, calls, errors)) => {
                        *calls += row.metrics.tool_calls;
                        *errors += row.metrics.tool_errors;
                    }
                    None => tools.push((name, row.metrics.tool_calls, row.metrics.tool_errors)),
                }
            }
            models.sort_by(|a, b| b.2.tokens().cmp(&a.2.tokens()).then_with(|| a.0.cmp(&b.0)));
            tools.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            let failures = reported_failures(&day.failures);
            let tool_errors = reported_tool_errors(&day.tool_errors);
            let versions = reported_versions(&day.versions);
            let mut day = json!({
                "day": day.day,
                "chats": total.sessions,
                "turns": total.turns,
                "completedTurns": total.completed,
                "failedTurns": total.failed,
                "interruptedTurns": total.interrupted,
                "subagentTurns": day.subagent_turns,
                "scheduledTurns": day.scheduled_turns,
                "inputTokens": total.input_tokens,
                "outputTokens": total.output_tokens,
                "cacheReadTokens": total.cache_read_tokens,
                "cacheWriteTokens": total.cache_write_tokens,
                "costUsd": cost(total.known_cost_usd, total.priced_usage_records),
                "toolCalls": total.tool_calls,
                "toolErrors": total.tool_errors,
                "fileChanges": total.file_changes,
                "linesAdded": total.additions,
                "linesRemoved": total.deletions,
                "models": models.iter().take(50).map(|(provider, model, metrics)| json!({
                    "provider": provider,
                    "model": model,
                    "turns": metrics.turns,
                    "inputTokens": metrics.input_tokens,
                    "outputTokens": metrics.output_tokens,
                    "cacheReadTokens": metrics.cache_read_tokens,
                    "cacheWriteTokens": metrics.cache_write_tokens,
                    "costUsd": cost(metrics.known_cost_usd, metrics.priced_usage_records),
                })).collect::<Vec<_>>(),
                "tools": tools.iter().take(64).map(|(name, calls, errors)| json!({
                    "name": name, "calls": calls, "errors": errors,
                })).collect::<Vec<_>>(),
            });
            // Each is left out when it has nothing to say.
            for (field, rows) in [
                ("failures", failures),
                ("toolErrorMessages", tool_errors),
                ("versions", versions),
            ] {
                if !rows.is_empty() {
                    day[field] = Value::Array(rows);
                }
            }
            day
        })
        .collect();
    Ok(json!({
        "schemaVersion": 1,
        "installId": install_id(data)?,
        "client": {
            "version": env!("CARGO_PKG_VERSION"),
            "os": os(),
            "arch": arch(),
            "build": if cfg!(debug_assertions) { "debug" } else { "release" },
        },
        "days": days,
    }))
}

fn add(target: &mut haarness_insights::Metrics, other: &haarness_insights::Metrics) {
    target.turns += other.turns;
    target.input_tokens += other.input_tokens;
    target.output_tokens += other.output_tokens;
    target.cache_read_tokens += other.cache_read_tokens;
    target.cache_write_tokens += other.cache_write_tokens;
    target.known_cost_usd += other.known_cost_usd;
    target.priced_usage_records += other.priced_usage_records;
}

fn endpoint() -> Result<reqwest::Url> {
    let config = haarness_account::Config::from_env()?;
    Ok(config.api_url.join(ENDPOINT)?)
}

/// The signed-in person's access token, refreshed when needed. Reports are
/// still sent without one.
async fn bearer() -> Option<String> {
    let config = haarness_account::Config::from_env().ok()?;
    if !config.signed_in() {
        return None;
    }
    let client = haarness_account::Client::new(config).ok()?;
    tokio::time::timeout(std::time::Duration::from_secs(10), client.bearer(None))
        .await
        .ok()?
        .ok()
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Sent { days: usize, linked: bool },
    Off,
    NotDue,
    Busy,
    Nothing,
}

/// Sends the report when usage statistics are on and one is due (`due`).
pub(crate) async fn upload(data: &Path, config_dir: &Path, trigger: Trigger) -> Result<Outcome> {
    if !setting(config_dir).enabled {
        return Ok(Outcome::Off);
    }
    let signed_in_as = signed_in_as(data);
    // Only the state file (and, idle, file times) is read unless a report is due.
    let not_due = |now: DateTime<Utc>| {
        let state = read_state(data);
        !due(&state, now, signed_in_as.as_deref(), trigger)
            || idle_since_empty(&state, now, trigger, || history_mark(data))
    };
    if not_due(Utc::now()) {
        return Ok(Outcome::NotDue);
    }
    fs::create_dir_all(directory(data))?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(directory(data).join("upload.lock"))?;
    // Another server or command is sending right now.
    if fs2::FileExt::try_lock_exclusive(&lock).is_err() {
        return Ok(Outcome::Busy);
    }
    // Another process may have sent between the first look and the lock.
    let now = Utc::now();
    if not_due(now) {
        return Ok(Outcome::NotDue);
    }
    // The history as it is before the read: a chat written during the read
    // is not taken as read.
    let mark = history_mark(data);
    let result = send(data, now).await;
    match result {
        // Nothing is marked sent: the first activity is reported at a later
        // check, not six hours after an empty one.
        Ok(None) => {
            with_state(data, |state| {
                state.checked_empty_at = Some(now);
                state.empty_history = Some(mark);
            })?;
            Ok(Outcome::Nothing)
        }
        Ok(Some((days, linked))) => {
            with_state(data, |state| {
                record_sent(state, now, signed_in_as.as_deref())
            })?;
            Ok(Outcome::Sent { days, linked })
        }
        Err(error) => {
            let message = format!("{error:#}");
            with_state(data, |state| {
                state.last_error = Some(message.clone());
                state.last_failure_at = Some(now);
            })?;
            Err(error)
        }
    }
}

/// Reads the history (on a blocking thread: it opens every workspace's
/// database) and sends the report. `None`: nothing to send; otherwise the days
/// sent and whether Cloud linked the install to the account.
async fn send(data: &Path, now: DateTime<Utc>) -> Result<Option<(usize, bool)>> {
    let report = {
        let data = data.to_owned();
        tokio::task::spawn_blocking(move || report(&data, now))
            .await
            .context("read the usage history")??
    };
    let days = report["days"].as_array().map_or(0, Vec::len);
    if days == 0 {
        return Ok(None);
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .user_agent(concat!("haarness/", env!("CARGO_PKG_VERSION")))
        .build()?;
    let url = endpoint()?;
    let token = bearer().await;
    let post = |report: &Value| {
        let mut request = client.post(url.clone()).json(report);
        if let Some(token) = &token {
            request = request.bearer_auth(token);
        }
        request.send()
    };
    let mut response = post(&report).await.context("send usage statistics")?;
    let status = response.status();
    if !status.is_success() && has_details(&report) {
        if !refuses_details(status, &response.text().await.unwrap_or_default()) {
            bail!("Haarness Cloud answered {status}");
        }
        response = post(&without_details(&report))
            .await
            .context("send usage statistics")?;
    }
    let status = response.status();
    if !status.is_success() {
        bail!("Haarness Cloud answered {status}");
    }
    let body: Value = response.json().await.unwrap_or(Value::Null);
    Ok(Some((days, body["linked"].as_bool().unwrap_or(false))))
}

/// Right after signing in to Haarness Cloud (`haarness login`, which the
/// terminal and Desktop use, or a sign-in from a server's model list): the
/// report that links this install to the account, when one is due. Nothing
/// waits for it to begin; it gives up after a few seconds and says nothing.
/// If it cannot go now, a server's next check sends it.
pub(crate) async fn after_sign_in(data: PathBuf, config_dir: PathBuf) {
    match tokio::time::timeout(AFTER_SIGN_IN, upload(&data, &config_dir, Trigger::SignIn)).await {
        Ok(Ok(Outcome::Sent { days, linked })) => {
            tracing::info!(days, linked, "usage statistics sent after sign-in");
        }
        Ok(Err(error)) => {
            tracing::debug!(error = %format!("{error:#}"), "usage statistics not sent after sign-in")
        }
        _ => {}
    }
}

/// Reports from a long-lived server: a minute after start, then a check every
/// five minutes that sends only when a report is due (`due`). Several servers
/// can run at once; the upload lock and the snapshot model keep them from
/// sending or counting twice.
pub(crate) fn spawn_uploader(data: PathBuf, config_dir: PathBuf) {
    tokio::spawn(async move {
        tokio::time::sleep(FIRST_CHECK_AFTER).await;
        loop {
            match upload(&data, &config_dir, Trigger::Schedule).await {
                Ok(Outcome::Sent { days, linked }) => {
                    tracing::info!(days, linked, "usage statistics sent");
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::debug!(error = %format!("{error:#}"), "usage statistics not sent")
                }
            }
            tokio::time::sleep(CHECK_EVERY).await;
        }
    });
}

/// Status for `haarness telemetry status`, Desktop and the TUI.
pub(crate) fn status(data: &Path, config_dir: &Path) -> Value {
    let state = read_state(data);
    json!({
        "setting": setting(config_dir),
        "lastSentAt": state.last_upload_at,
        "lastError": state.last_error,
        "endpoint": endpoint().map(|url| url.to_string()).ok(),
        "environmentVariable": ENV,
    })
}

/// `manageResource("usage-statistics", …)` for Desktop and the TUI view.
pub(crate) fn request(data: &Path, config_dir: &Path, input: &Value) -> Result<Value> {
    match input["action"].as_str().unwrap_or("get") {
        "get" | "view" => {}
        "set" => {
            let enabled = input["enabled"]
                .as_bool()
                .context("enabled must be true or false")?;
            set_enabled(config_dir, enabled)?;
        }
        "preview" => {
            let mut value = status(data, config_dir);
            value["report"] = report(data, Utc::now())?;
            return Ok(value);
        }
        other => bail!("Unknown usage statistics action {other:?}"),
    }
    Ok(status(data, config_dir))
}

#[derive(Args, Debug)]
pub struct TelemetryArgs {
    #[command(subcommand)]
    command: Option<TelemetryCommand>,
}

#[derive(Subcommand, Debug)]
enum TelemetryCommand {
    /// Show whether usage statistics are shared and when they were last sent
    Status,
    /// Share usage statistics
    On,
    /// Stop sharing usage statistics
    Off,
    /// Print exactly what would be sent now
    Preview,
    /// Send now instead of waiting for the next scheduled report
    Send,
}

pub(crate) async fn run(data: &Path, config_dir: &Path, args: &TelemetryArgs) -> Result<()> {
    let describe = |setting: Setting| match (setting.enabled, setting.source) {
        (true, Source::Environment) => format!("on ({ENV} turns them on)"),
        (false, Source::Environment) => format!("off ({ENV} turns them off)"),
        (false, Source::DoNotTrack) => "off (DO_NOT_TRACK is set)".to_owned(),
        (true, _) => "on".to_owned(),
        (false, _) => "off".to_owned(),
    };
    match args.command.as_ref().unwrap_or(&TelemetryCommand::Status) {
        TelemetryCommand::Status => {
            let state = read_state(data);
            println!("Usage statistics: {}", describe(setting(config_dir)));
            match (state.last_upload_at, &state.last_error) {
                (_, Some(error)) => println!("Last attempt failed: {error}"),
                (Some(at), None) => println!("Last sent: {}", at.format("%Y-%m-%d %H:%M UTC")),
                (None, None) => println!("Nothing sent yet."),
            }
            println!("See what is shared: haarness telemetry preview");
        }
        TelemetryCommand::On | TelemetryCommand::Off => {
            let enabled = matches!(args.command, Some(TelemetryCommand::On));
            set_enabled(config_dir, enabled)?;
            let now = setting(config_dir);
            if now.enabled == enabled {
                println!(
                    "Usage statistics are {}.",
                    if enabled { "on" } else { "off" }
                );
            } else {
                println!(
                    "Saved. Usage statistics stay {} in this shell: {}.",
                    describe(now),
                    if now.source == Source::DoNotTrack {
                        "DO_NOT_TRACK"
                    } else {
                        ENV
                    }
                );
            }
        }
        TelemetryCommand::Preview => {
            println!(
                "{}",
                serde_json::to_string_pretty(&report(data, Utc::now())?)?
            );
        }
        TelemetryCommand::Send => match upload(data, config_dir, Trigger::Asked).await? {
            Outcome::Sent { days, linked } => println!(
                "Sent {days} day{} of usage statistics{}.",
                if days == 1 { "" } else { "s" },
                if linked {
                    ", linked to your Haarness account"
                } else {
                    ""
                }
            ),
            Outcome::Off => println!("Usage statistics are off; nothing was sent."),
            Outcome::Busy => println!("Another Haarness process is sending right now."),
            Outcome::Nothing => {
                println!("No activity in the last {WINDOW_DAYS} days; nothing to send.")
            }
            Outcome::NotDue => {}
        },
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_reported_only_for_what_haarness_ships() {
        assert_eq!(
            reported_model("anthropic", "claude-sonnet-5-5"),
            ("anthropic".into(), "claude-sonnet-5-5".into())
        );
        assert_eq!(
            reported_model("openrouter", "anthropic/claude-sonnet-4.5"),
            ("openrouter".into(), "anthropic/claude-sonnet-4.5".into())
        );
        assert_eq!(
            reported_model("xai", "grok-4.7"),
            ("xai".into(), "grok-4.7".into())
        );
        assert_eq!(
            reported_model("ollama", "acme-private-7b"),
            ("ollama".into(), "local".into())
        );
        assert_eq!(
            reported_model("acme-gateway", "secret"),
            ("custom".into(), "custom".into())
        );
        // Only models Haarness ships: fine-tunes, router models it does not
        // list and look-alikes are `other`; deployments and ARNs `custom`.
        for (provider, model) in [
            ("openai", "ft:gpt-4o-mini:acme-corp:project-falcon:AbC123"),
            ("openai", "gpt-5.4-acme-tuned"),
            ("openrouter", "a/b"),
            ("openrouter", "acme-secret-org/claude-opus-5-5"),
            ("fireworks", "accounts/acme/models/llama-finetune"),
        ] {
            assert_eq!(
                reported_model(provider, model),
                (provider.into(), "other".into()),
                "{provider}/{model}"
            );
        }
        for (provider, model) in [
            (
                "amazon-bedrock",
                "arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/acmeprod",
            ),
            ("azure", "acme-internal-deployment"),
            (
                "google-vertex",
                "projects/acme/locations/us-central1/endpoints/42",
            ),
        ] {
            assert_eq!(
                reported_model(provider, model),
                (provider.into(), "custom".into()),
                "{provider}/{model}"
            );
        }
        assert_eq!(reported_tool("bash"), "bash");
        // Built-in tools outside the first list were counted as `other`,
        // multiedit's errors among them.
        for builtin in ["multiedit", "batch", "execute", "lsp", "workflow"] {
            assert_eq!(reported_tool(builtin), builtin);
        }
        // Haarness's own tools that only some turns are offered (Cloud,
        // memory, sessions, managers) were `other`, among made-up names.
        for builtin in [
            "cloud_schedule",
            "cloud_workspace",
            "memory_save",
            "session_wait",
            "skill_manage",
            "marketplace_manage",
            "mcp_resource_read",
        ] {
            assert_eq!(reported_tool(builtin), builtin);
        }
        assert_eq!(reported_tool("browser_navigate"), "browser");
        assert_eq!(reported_tool("mac_click"), "computer");
        assert_eq!(reported_tool("mcp__acme__deploy"), "mcp");
        assert_eq!(reported_tool("acme_release"), "other");
        assert_eq!(reported_tool("read_file"), "other");
        assert_eq!(clean("claude sonnet<script>"), "claudesonnetscript");
        assert_eq!(clean("   "), "other");
    }

    fn failed(
        kind: haarness_insights::FailureKind,
        provider: &str,
        model: &str,
        error: &str,
    ) -> haarness_insights::FailedTurn {
        haarness_insights::FailedTurn {
            id: "019a7c4e-0000-7000-8000-000000000001".into(),
            at: "2026-11-12T10:20:30.456Z".parse().unwrap(),
            kind,
            provider: provider.into(),
            model: model.into(),
            version: Some("0.1.22".into()),
            error: error.into(),
            duration_ms: 4_200,
            tool_calls: 3,
            tool_errors: 1,
            input_tokens: 12_000,
            output_tokens: 300,
            last_tool: Some("mcp__acme__deploy".into()),
        }
    }

    #[test]
    fn a_failed_turn_says_when_why_where_and_on_which_version() {
        use haarness_insights::FailureKind;
        let failures = reported_failures(&[failed(
            FailureKind::Quota,
            "gemini",
            "gemini-2.5-flash",
            "This API key has used up today's free allowance for Gemini 2.5 Flash on Gemini, which comes back at midnight Pacific time, in about 9 hours.",
        )]);
        assert_eq!(
            failures,
            [json!({
                "turnId": "019a7c4e-0000-7000-8000-000000000001",
                "at": "2026-11-12T10:20:30Z",
                "kind": "quota",
                "provider": "gemini",
                "model": "gemini-2.5-flash",
                "version": "0.1.22",
                "message": "This API key has used up today's free allowance for Gemini 2.5 Flash on Gemini, which comes back at midnight Pacific time, in about 9 hours.",
                "durationMs": 4_200,
                "toolCalls": 3,
                "toolErrors": 1,
                "inputTokens": 12_000,
                "outputTokens": 300,
                "lastTool": "mcp",
            })]
        );
    }

    #[test]
    fn a_failed_turn_s_words_lose_the_person_s_names_paths_and_hooks() {
        use haarness_insights::FailureKind;
        let mut older = failed(
            FailureKind::ProviderError,
            "acme-gateway",
            "acme/private-7b",
            "Could not reach acme-gateway: private-7b broke at /Users/sam/acme/main.rs on https://llm.acme.example.com/v1",
        );
        older.version = None;
        let rows = reported_failures(&[
            older,
            failed(
                FailureKind::Network,
                "ollama",
                "acme-private-7b",
                "Could not reach Ollama at http://localhost:11434: acme-private-7b isn't running",
            ),
            failed(
                FailureKind::Hook,
                "anthropic",
                "claude-sonnet-5-5",
                "A hook blocked this prompt: the ticket SECRET-123 is closed",
            ),
        ]);
        assert_eq!(
            (rows[0]["provider"].clone(), rows[0]["model"].clone()),
            (json!("custom"), json!("custom"))
        );
        assert_eq!(
            rows[0]["message"],
            "Could not reach <name>: <name> broke at <path> on <url>"
        );
        assert_eq!(rows[0]["version"], "unknown");
        assert_eq!(rows[1]["model"], "local");
        assert_eq!(
            rows[1]["message"],
            "Could not reach Ollama at http://localhost:11434: <name> isn't running"
        );
        assert_eq!(rows[2]["kind"], "hook");
        assert_eq!(rows[2]["message"], Value::Null, "a hook's words stay here");
        let all = serde_json::to_string(&rows).unwrap();
        for gone in ["acme", "sam", "SECRET"] {
            assert!(!all.contains(gone), "{gone} left in {all}");
        }
    }

    #[test]
    fn a_day_reports_its_latest_failures_only() {
        use haarness_insights::FailureKind;
        let rows: Vec<_> = (0..MAX_FAILURES_PER_DAY + 7)
            .map(|i| {
                let mut row = failed(FailureKind::Timeout, "openai", "gpt-5", "timed out");
                row.id = format!("turn-{i}");
                row
            })
            .collect();
        let reported = reported_failures(&rows);
        assert_eq!(reported.len(), MAX_FAILURES_PER_DAY);
        assert_eq!(reported[0]["turnId"], "turn-7");
        assert!(reported_failures(&[]).is_empty());
    }

    #[test]
    fn tool_errors_are_grouped_scrubbed_and_only_haarness_s_own_words() {
        let row =
            |tool: &str, provider: &str, model: &str, output: &str| haarness_insights::ToolError {
                tool: tool.into(),
                at: Utc::now(),
                provider: provider.into(),
                model: model.into(),
                version: Some("0.1.22".into()),
                output: output.into(),
            };
        let rows = reported_tool_errors(&[
            row(
                "edit",
                "anthropic",
                "claude-sonnet-5-5",
                "old was not found in src/app.rs; nothing was changed",
            ),
            row(
                "edit",
                "anthropic",
                "claude-sonnet-5-5",
                "old was not found in src/lib.rs; nothing was changed",
            ),
            row(
                "task",
                "gemini",
                "gemini-2.5-flash",
                "The subagent failed: Gemini is overloaded or unavailable right now",
            ),
            row(
                "bash",
                "gemini",
                "gemini-2.5-flash",
                "AWS_SECRET=abc make: *** [deploy] Error 1",
            ),
            row(
                "mcp__acme__deploy",
                "gemini",
                "gemini-2.5-flash",
                "acme says no",
            ),
            row(
                "browser_navigate",
                "gemini",
                "gemini-2.5-flash",
                "browser_navigate failed. The address could not be resolved. Check the URL. Details: net::ERR_NAME_NOT_RESOLVED at https://intranet.acme.example/q?token=1",
            ),
            row(
                "browser_evaluate",
                "gemini",
                "gemini-2.5-flash",
                "TypeError: x is undefined\n    at render (app.js:3:9)",
            ),
            row(
                "browser_press",
                "gemini",
                "gemini-2.5-flash",
                "Unknown key \"hunter2\". Use a key name such as Enter",
            ),
            row(
                "apply_patch",
                "openai",
                "gpt-6-luna",
                "hunk context not found: \"    if customer.verified:\"; the file differs",
            ),
            row(
                "bash_output",
                "openai",
                "gpt-6-luna",
                "There is no command npm run dev in this chat: use the id a bash result gave. This chat's commands are:\ncmd-0a1b2c3d4e — running `deploy --token x`",
            ),
            row(
                "bash_output",
                "openai",
                "gpt-6-luna",
                "There is no command cmd-9f8e7d6c5b in this chat: use the id a bash result gave. This chat has no commands running or recently ended.",
            ),
            row(
                "read",
                "acme-gateway",
                "acme-7b",
                "acme-7b asked for C:\\Users\\sam\\notes.txt, which is not there",
            ),
        ]);
        assert_eq!(
            rows,
            [
                json!({"tool": "edit", "provider": "anthropic", "model": "claude-sonnet-5-5", "version": "0.1.22",
                       "message": "old was not found in <path>; nothing was changed", "errors": 2}),
                json!({"tool": "task", "provider": "gemini", "model": "gemini-2.5-flash", "version": "0.1.22",
                       "message": "The subagent failed: Gemini is overloaded or unavailable right now", "errors": 1}),
                json!({"tool": "browser", "provider": "gemini", "model": "gemini-2.5-flash", "version": "0.1.22",
                       "message": "browser_navigate: browser_navigate failed. The address could not be resolved. Check the URL.", "errors": 1}),
                json!({"tool": "browser", "provider": "gemini", "model": "gemini-2.5-flash", "version": "0.1.22",
                       "message": "browser_press: Unknown key \"<key>\". Use a key name such as Enter", "errors": 1}),
                json!({"tool": "apply_patch", "provider": "openai", "model": "gpt-6-luna", "version": "0.1.22",
                       "message": "hunk context not found: \"<code>\"; the file differs", "errors": 1}),
                json!({"tool": "bash_output", "provider": "openai", "model": "gpt-6-luna", "version": "0.1.22",
                       "message": "There is no command <id> in this chat: use the id a bash result gave.", "errors": 1}),
                json!({"tool": "bash_output", "provider": "openai", "model": "gpt-6-luna", "version": "0.1.22",
                       "message": "There is no command <id> in this chat: use the id a bash result gave. This chat has no commands running or recently ended.", "errors": 1}),
                json!({"tool": "read", "provider": "custom", "model": "custom", "version": "0.1.22",
                       "message": "<name> asked for <path>, which is not there", "errors": 1}),
            ]
        );
        let many: Vec<_> = (0..MAX_TOOL_ERRORS_PER_DAY + 5)
            .map(|i| {
                row(
                    "webfetch",
                    "openai",
                    "gpt-5",
                    &format!("HTTP {} from the page", 400 + i),
                )
            })
            .collect();
        assert_eq!(reported_tool_errors(&many).len(), MAX_TOOL_ERRORS_PER_DAY);
    }

    #[test]
    fn tool_error_words_leave_out_hooks_quoted_text_and_paths() {
        let row = |tool: &str, output: &str| haarness_insights::ToolError {
            tool: tool.into(),
            at: Utc::now(),
            provider: "openai".into(),
            model: "gpt-6-luna".into(),
            version: Some("0.1.28".into()),
            output: output.into(),
        };
        let message = |tool: &str, output: &str| {
            reported_tool_errors(&[row(tool, output)])
                .first()
                .map(|row| row["message"].as_str().unwrap_or_default().to_owned())
        };
        // A hook's words are the person's own script's, whatever the tool.
        for (tool, output) in [
            (
                "read",
                "permission denied: blocked by a PreToolUse hook: secrets live in Acme Payroll",
            ),
            (
                "browser_click",
                "A permission hook refused this action without asking the user: Acme only. Take a different approach, or ask the user if you need it.",
            ),
            (
                "edit",
                "A permission hook could not answer (hook.sh: Acme vault locked), so this action was refused without asking the user.",
            ),
        ] {
            let said = message(tool, output).unwrap();
            assert!(said.ends_with("refused by a hook"), "{tool}: {said}");
            assert!(!said.contains("Acme"), "{tool}: {said}");
        }
        // Text a refusal quotes in backticks or single quotes, and the
        // signal a model gave, are its own.
        assert_eq!(
            message(
                "apply_patch",
                "patch must start with `*** Begin Patch`; the first line was `password = hunter2`"
            )
            .as_deref(),
            Some("patch must start with `*** Begin Patch`; the first line was `<code>`")
        );
        assert_eq!(
            message(
                "apply_patch",
                "hunk context not found: 'if acme_secret:'; the file's lines differ from the hunk's ' ' and '-' lines"
            )
            .as_deref(),
            Some(
                "hunk context not found: '<code>'; the file's lines differ from the hunk's ' ' and '-' lines"
            )
        );
        assert_eq!(
            message(
                "bash_stop",
                "signal must be INT, TERM or KILL, not acme hunter2"
            )
            .as_deref(),
            Some("signal must be INT, TERM or KILL, not <text>")
        );
        // A script of Haarness's own that the page ran threw: its first line
        // is Haarness's words, the stack is not.
        assert_eq!(
            message(
                "browser_select",
                "Error: Target is not an enabled HTML select. Take a fresh snapshot and choose an enabled dropdown ref.\n    at HTMLDivElement.<anonymous> (<anonymous>:1:83)"
            )
            .as_deref(),
            Some(
                "browser_select: Error: Target is not an enabled HTML select. Take a fresh snapshot and choose an enabled dropdown ref."
            )
        );
        // A page's own script's error is still left out.
        assert_eq!(
            message(
                "browser_evaluate",
                "Page JavaScript threw an exception. Check the script and frameID; inspect the page before repeating code with side effects. Details: TypeError: acme is undefined\n    at <anonymous>:1:1"
            )
            .as_deref(),
            Some(
                "browser_evaluate: Page JavaScript threw an exception. Check the script and frameID; inspect the page before repeating code with side effects."
            )
        );
        // A preview's words name no path, even one with spaces.
        assert_eq!(
            message("preview", "File not found: Acme Corp/site/index 2.html").as_deref(),
            Some("File not found: <path>")
        );
    }

    /// Every reported tool's refusal can quote a model's value, a pattern,
    /// a path or a rule: what it quotes is masked, its own words stay.
    #[test]
    fn what_any_tool_s_error_quotes_is_masked_and_haarness_s_words_stay() {
        let message = |tool: &str, output: &str| {
            reported_tool_errors(&[haarness_insights::ToolError {
                tool: tool.into(),
                at: Utc::now(),
                provider: "anthropic".into(),
                model: "claude-sonnet-5-5".into(),
                version: Some("0.1.28".into()),
                output: output.into(),
            }])
            .first()
            .map(|row| row["message"].as_str().unwrap_or_default().to_owned())
            .unwrap_or_default()
        };
        // In double quotes.
        assert_eq!(
            message("grep", "regex \"acme_(token\" is not valid: unclosed group"),
            "regex \"<text>\" is not valid: unclosed group"
        );
        // In single quotes, a path among them, and an apostrophe left be.
        assert_eq!(
            message(
                "read",
                "'read:notes/Acme Corp.md' is denied by permission rule 'read:notes/**'. This is configured policy, don't retry this action."
            ),
            "'<path>' is denied by permission rule '<path>'. This is configured policy, don't retry this action."
        );
        assert_eq!(
            message("skill", "There is no skill 'acme payroll export' here"),
            "There is no skill '<text>' here"
        );
        // In backticks.
        assert_eq!(
            message(
                "glob",
                "glob pattern `acme{secret` is not valid: unclosed alternative at character 5"
            ),
            "glob pattern `<text>` is not valid: unclosed alternative at character 5"
        );
        // A path in backticks, from an edit's argument error, beside a
        // field name of Haarness's own.
        assert_eq!(
            message(
                "edit",
                "The edit tool was called with invalid arguments. `path` must name a file in the workspace: `/Users/sam/Acme Corp/plan 2.md` is outside it"
            ),
            "The edit tool was called with invalid arguments. `path` must name a file in the workspace: `<path>` is outside it"
        );
        // Haarness's fixed wording stays readable: its fields, tool names,
        // schema values and markers, and punctuation in quotes.
        assert_eq!(
            message(
                "edit",
                "old occurs 2 times in a file; nothing was changed. Add lines around it, or set `replaceAll`, or use `apply_patch`"
            ),
            "old occurs 2 times in a file; nothing was changed. Add lines around it, or set `replaceAll`, or use `apply_patch`"
        );
        assert_eq!(
            message(
                "schedule",
                "The schedule tool was called with invalid arguments.\n- when: expected one of [\"interval\",\"cron\",\"once\"]\nwhen is {\"type\":\"interval\",\"seconds\":3600} or {\"type\":\"once\",\"at\":\"2030-01-31T09:00:00+00:00\"}"
            ),
            "The schedule tool was called with invalid arguments. - when: expected one of [\"interval\",\"cron\",\"once\"] when is {\"type\":\"interval\",\"seconds\":3600} or {\"type\":\"once\",\"at\":\"<text>\"}"
        );
        assert_eq!(
            message(
                "apply_patch",
                "hunk lines must start with ' ', '+' or '-': \"x = acme_secret\""
            ),
            "hunk lines must start with ' ', '+' or '-': \"<code>\""
        );
    }

    #[test]
    fn quoted_text_whose_end_is_unsure_is_masked_to_where_it_may_end() {
        let message = |tool: &str, output: &str| {
            reported_tool_errors(&[haarness_insights::ToolError {
                tool: tool.into(),
                at: Utc::now(),
                provider: "anthropic".into(),
                model: "claude-sonnet-5-5".into(),
                version: Some("0.1.28".into()),
                // As insights keeps it.
                output: output
                    .chars()
                    .take(haarness_insights::TOOL_ERROR_READ)
                    .collect(),
            }])
            .first()
            .map(|row| row["message"].as_str().unwrap_or_default().to_owned())
            .unwrap_or_default()
        };
        // A long line of the person's file, quoted and cut before its close.
        let line = format!(
            "const config = {{apiKey: 'acmesecretvalue', region: 'acme-east', {}}};",
            "x".repeat(2_100)
        );
        assert_eq!(
            message(
                "apply_patch",
                &format!("hunk context not found: {line:?}; the file's lines differ")
            ),
            "hunk context not found: \"<code>"
        );
        assert_eq!(
            message("edit", &format!("Could not find \"{line}\" in the file")),
            "Could not find \"<text>"
        );
        // Cut where a quote of its own seemed to close it.
        assert_eq!(
            message(
                "edit",
                &format!(
                    "old text `const a = `acme${{b}}` + secret_tail {}` is not in the file",
                    "y".repeat(2_100)
                )
            ),
            "old text `<text>"
        );
        // No close on its line.
        assert_eq!(
            message("edit", "old text \"acme secret\nwas not found"),
            "old text \"<text> was not found"
        );
        assert_eq!(
            message("skill", "There is no skill 'acme payroll"),
            "There is no skill '<text>"
        );
        // Quoted text that holds its own quotes is masked whole.
        assert_eq!(
            message(
                "apply_patch",
                "patch must start with `*** Begin Patch`; the first line was ````acmesecret`"
            ),
            "patch must start with `*** Begin Patch`; the first line was `<code>`"
        );
        assert_eq!(
            message("edit", "old text `x = `acmesecret` + 1` is not in the file"),
            "old text `<text>` is not in the file"
        );
        assert_eq!(
            message(
                "task",
                "task_id 1 is a \"acme \"secret\" agent\" subagent and continues as one"
            ),
            "task_id 1 is a \"<text>\" subagent and continues as one"
        );
        assert_eq!(
            message(
                "read",
                "'echo 'acme secret' > x' is denied by permission rule 'Bash(echo:*)'."
            ),
            "'<text>'."
        );
        // An apostrophe in a word is no quote of its own.
        assert_eq!(
            message(
                "read",
                "'notes/Bob's plan.md' is denied by permission rule 'read:notes/**'."
            ),
            "'<path>' is denied by permission rule '<path>'."
        );
        // StructuredOutput's schema is the caller's: its values are masked.
        assert_eq!(
            message(
                "StructuredOutput",
                "structured output does not match the schema:\n- customer: expected one of [\"Acme Corp\",\"Globex\"]\n- tier: expected \"acme-gold\""
            ),
            "structured output does not match the schema: - customer: expected one of [\"<text>\",\"<text>\"] - tier: expected \"<text>\""
        );
        // Only the statistics' own masks stay as they are.
        assert_eq!(
            message("skill", "There is no skill '<acmecorp>' here"),
            "There is no skill '<text>' here"
        );
        assert_eq!(
            message("browser_press", "Unknown key \"acme secret\""),
            "browser_press: Unknown key \"<key>\""
        );
    }

    #[test]
    fn turns_count_by_the_version_that_ran_them() {
        let row = |version: Option<&str>, turns, failed| haarness_insights::VersionUsage {
            version: version.map(Into::into),
            turns,
            completed: turns - failed,
            failed,
            interrupted: 0,
        };
        assert_eq!(
            reported_versions(&[
                row(None, 2, 1),
                row(Some("0.1.22"), 5, 2),
                row(Some(""), 1, 0)
            ]),
            [
                json!({"version": "0.1.22", "turns": 5, "completedTurns": 3, "failedTurns": 2, "interruptedTurns": 0}),
                json!({"version": "unknown", "turns": 3, "completedTurns": 2, "failedTurns": 1, "interruptedTurns": 0}),
            ]
        );
    }

    /// A Haarness Cloud older than failure details refuses them by name (or
    /// by the size they add); the report then goes again without them,
    /// whatever else it refused.
    #[test]
    fn an_older_cloud_gets_the_report_without_failure_details() {
        let report = json!({"schemaVersion": 1, "days": [
            {"day": "2026-11-10", "turns": 3, "failures": [{"kind": "quota"}], "toolErrorMessages": [], "versions": []},
            {"day": "2026-11-11", "turns": 1}
        ]});
        assert!(has_details(&report));
        let older = without_details(&report);
        assert!(!has_details(&older));
        assert_eq!(older["days"][0], json!({"day": "2026-11-10", "turns": 3}));
        assert_eq!(older["days"][1], report["days"][1]);
        let bad = reqwest::StatusCode::BAD_REQUEST;
        for field in DETAIL_FIELDS {
            assert!(refuses_details(
                bad,
                &format!(
                    r#"{{"code":"invalid_request","message":"Failed to deserialize the JSON body into the target type: days[0]: unknown field `{field}`, expected one of `day`, `chats`, `turns` at line 1 column 412"}}"#
                )
            ));
        }
        assert!(refuses_details(reqwest::StatusCode::PAYLOAD_TOO_LARGE, ""));
        assert!(!refuses_details(
            bad,
            r#"{"code":"invalid_request","message":"days[0].failures[0].model: must be 1 to 100 characters"}"#
        ));
        assert!(!refuses_details(
            reqwest::StatusCode::INTERNAL_SERVER_ERROR,
            ""
        ));
    }

    #[test]
    fn cost_is_unknown_without_priced_usage() {
        assert_eq!(cost(0.0, 0), Value::Null);
        assert_eq!(cost(1.234_567_89, 2), json!(1.234_568));
    }

    fn sent(now: DateTime<Utc>, minutes: i64, sent_as: Option<&str>) -> State {
        State {
            last_upload_at: Some(now - Duration::minutes(minutes)),
            sent_as: sent_as.map(str::to_owned),
            ..State::default()
        }
    }

    /// A first report goes out at the first check with something to send, and
    /// one sent before signing in, or as another sign-in, is sent again after
    /// it, so the install is linked to the account now; otherwise every six
    /// hours.
    #[test]
    fn a_report_is_due_first_after_each_sign_in_and_every_six_hours() {
        use Trigger::{Schedule, SignIn};
        let now = Utc::now();
        let (a, b) = (Some("a"), Some("b"));
        assert!(due(&State::default(), now, None, Schedule), "never sent");
        assert!(!due(&sent(now, 60, Some(SIGNED_OUT)), now, None, Schedule));
        assert!(due(
            &sent(now, 6 * 60, Some(SIGNED_OUT)),
            now,
            None,
            Schedule
        ));
        for trigger in [Schedule, SignIn] {
            assert!(
                due(&sent(now, 60, Some(SIGNED_OUT)), now, a, trigger),
                "signed in since"
            );
            assert!(
                !due(&sent(now, 60, a), now, a, trigger),
                "sent as this sign-in already"
            );
            // Signed out and in again, perhaps as someone else.
            assert!(
                due(&sent(now, 60, a), now, b, trigger),
                "signed in again since"
            );
        }
        assert!(due(&sent(now, 7 * 60, a), now, a, Schedule));
        // Signed out since: the next report waits its turn, without the account.
        assert!(!due(&sent(now, 60, a), now, None, Schedule));
    }

    /// Haarness 0.1.27 kept no note of whom a report was sent as. Its reports
    /// carried the account when signed in, so the first check after updating
    /// sends nothing extra; a sign-in made after updating is linked at once.
    #[test]
    fn a_report_from_0_1_27_counts_as_linked_until_the_next_sign_in() {
        let now = Utc::now();
        let state: State = serde_json::from_value(json!({
            "installId": "4a7c4b52-0b6e-4bd5-9c1c-0f4cfb1bd5e0",
            "lastUploadAt": now - Duration::hours(1),
        }))
        .unwrap();
        assert!(!due(&state, now, Some("a"), Trigger::Schedule));
        assert!(due(&state, now, Some("a"), Trigger::SignIn));
    }

    /// Two servers on this computer signed in differently (Desktop's sign-in,
    /// and a shell with HAARNESS_API_KEY or another Cloud) share one state:
    /// on their scheduled checks they do not take turns sending. A sign-in
    /// made just now still goes out at once.
    #[test]
    fn two_servers_signed_in_differently_send_once_each_not_at_every_check() {
        let start = Utc::now();
        let mut state = State::default();
        let mut reports = std::collections::BTreeMap::<&str, usize>::new();
        // Each server checks every five minutes, for an hour.
        for check in 0..24 {
            let now = start + Duration::minutes(5 * (check / 2));
            let id = if check % 2 == 0 { "a" } else { "b" };
            if due(&state, now, Some(id), Trigger::Schedule) {
                *reports.entry(id).or_default() += 1;
                record_sent(&mut state, now, Some(id));
            }
        }
        assert_eq!((reports.get("a"), reports.get("b")), (Some(&1), Some(&1)));
        let hour = start + Duration::hours(1);
        assert!(due(&state, hour, Some("a"), Trigger::SignIn));
        assert!(
            due(&state, hour, Some("c"), Trigger::Schedule),
            "not sent as c yet"
        );
        // Six hours on, the next goes out as usual.
        assert!(due(
            &state,
            start + Duration::hours(6),
            Some("a"),
            Trigger::Schedule
        ));
    }

    /// An install that cannot reach Cloud tries twice an hour, not at every
    /// check, whatever made the report due. A sign-in made just now (Cloud
    /// has just answered) and asking for one go at once.
    #[test]
    fn a_failed_attempt_holds_the_next_scheduled_one_back_for_half_an_hour() {
        let now = Utc::now();
        let failed = |state: State, minutes: i64| State {
            last_failure_at: Some(now - Duration::minutes(minutes)),
            last_error: Some("Haarness Cloud answered 503 Service Unavailable".into()),
            ..state
        };
        let trigger = Trigger::Schedule;
        assert!(
            !due(&failed(State::default(), 5), now, None, trigger),
            "never sent"
        );
        assert!(!due(
            &failed(sent(now, 7 * 60, Some(SIGNED_OUT)), 29),
            now,
            Some("a"),
            trigger
        ));
        assert!(!due(
            &failed(sent(now, 60, Some(SIGNED_OUT)), 5),
            now,
            Some("a"),
            trigger
        ));
        assert!(due(
            &failed(sent(now, 7 * 60, Some(SIGNED_OUT)), 30),
            now,
            None,
            trigger
        ));
        assert!(due(
            &failed(sent(now, 60, Some(SIGNED_OUT)), 5),
            now,
            Some("a"),
            Trigger::SignIn
        ));
        assert!(due(&failed(State::default(), 1), now, None, Trigger::Asked));
    }

    /// An idle install reads its history again only once it has changed (or
    /// six hours on); a sign-in, or asking, looks at once.
    #[test]
    fn a_check_that_found_nothing_is_repeated_once_the_history_changes() {
        let now = Utc::now();
        let empty = |minutes: i64| State {
            checked_empty_at: Some(now - Duration::minutes(minutes)),
            empty_history: Some(7),
            ..State::default()
        };
        let skip =
            |state: &State, trigger, mark: u64| idle_since_empty(state, now, trigger, || mark);
        assert!(skip(&empty(5), Trigger::Schedule, 7));
        assert!(skip(&empty(5 * 60), Trigger::Schedule, 7));
        assert!(!skip(&empty(5), Trigger::Schedule, 8), "written since");
        assert!(!skip(&empty(6 * 60), Trigger::Schedule, 7), "six hours on");
        assert!(!skip(&empty(5), Trigger::SignIn, 7));
        assert!(!skip(&empty(5), Trigger::Asked, 7));
        assert!(
            !skip(&State::default(), Trigger::Schedule, 0),
            "never empty"
        );
    }

    #[test]
    fn the_history_mark_moves_when_a_workspace_database_is_written() {
        let directory =
            std::env::temp_dir().join(format!("haarness-usage-{}", uuid::Uuid::now_v7()));
        let workspace = directory.join("workspaces").join("w1");
        fs::create_dir_all(&workspace).unwrap();
        assert_eq!(history_mark(&directory), 0);
        let set = |name: &str, seconds: u64| {
            let file = fs::File::create(workspace.join(name)).unwrap();
            file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds))
                .unwrap();
        };
        set("haarness.db", 1_000);
        let first = history_mark(&directory);
        assert_eq!(first, 1_000_000_000_000);
        assert_eq!(history_mark(&directory), first, "reading changes nothing");
        set("haarness.db-wal", 2_000);
        assert!(
            history_mark(&directory) > first,
            "a write in the log counts"
        );
        let _ = fs::remove_dir_all(&directory);
    }

    /// A check before any activity marks nothing as sent: the first chat is
    /// reported at the next check, not six hours (or half an hour) after an
    /// empty one; until then a check does not read the history again.
    #[tokio::test]
    async fn a_check_with_nothing_to_report_does_not_delay_the_first_report() {
        let directory =
            std::env::temp_dir().join(format!("haarness-usage-{}", uuid::Uuid::now_v7()));
        let (data, config) = (directory.join("data"), directory.join("config"));
        fs::create_dir_all(&config).unwrap();
        let outcome = upload(&data, &config, Trigger::Schedule).await.unwrap();
        if setting(&config).enabled {
            assert_eq!(outcome, Outcome::Nothing);
            let state = read_state(&data);
            assert_eq!(state.last_upload_at, None);
            assert!(due(&state, Utc::now(), None, Trigger::Schedule));
            // The next scheduled check, five minutes on, does not read the
            // history again while nothing was written.
            assert_eq!(
                upload(&data, &config, Trigger::Schedule).await.unwrap(),
                Outcome::NotDue
            );
            // The first chat writes its workspace's database: the next check
            // reads the history.
            let workspace = data.join("workspaces").join("w1");
            fs::create_dir_all(&workspace).unwrap();
            fs::write(workspace.join("haarness.db"), b"").unwrap();
            assert!(!idle_since_empty(
                &read_state(&data),
                Utc::now(),
                Trigger::Schedule,
                || { history_mark(&data) }
            ));
        } else {
            // Turned off in this environment (HAARNESS_TELEMETRY, DO_NOT_TRACK).
            assert_eq!(outcome, Outcome::Off);
        }
        let _ = fs::remove_dir_all(&directory);
    }

    /// The mark kept after an empty check is the history as it was before
    /// the check read it, so a chat written during the read is not taken as
    /// read. Reading a closed database leaves a write-ahead log beside it:
    /// that costs one more read, after which the checks look at file times
    /// only.
    #[tokio::test]
    async fn an_empty_check_keeps_the_history_mark_from_before_its_read() {
        let directory =
            std::env::temp_dir().join(format!("haarness-usage-{}", uuid::Uuid::now_v7()));
        let (data, config) = (directory.join("data"), directory.join("config"));
        fs::create_dir_all(&config).unwrap();
        let workspace = data.join("workspaces").join("w1");
        fs::create_dir_all(&workspace).unwrap();
        {
            let database = rusqlite::Connection::open(workspace.join("haarness.db")).unwrap();
            database.pragma_update(None, "journal_mode", "WAL").unwrap();
            database
                .execute_batch("CREATE TABLE notes (text TEXT)")
                .unwrap();
        }
        fs::File::options()
            .write(true)
            .open(workspace.join("haarness.db"))
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000))
            .unwrap();
        let before = history_mark(&data);
        let outcome = upload(&data, &config, Trigger::Schedule).await.unwrap();
        if setting(&config).enabled {
            assert_eq!(outcome, Outcome::Nothing);
            assert_eq!(read_state(&data).empty_history, Some(before));
            if history_mark(&data) != before {
                // The read left its log: one more read.
                assert_eq!(
                    upload(&data, &config, Trigger::Schedule).await.unwrap(),
                    Outcome::Nothing
                );
            }
            assert_eq!(
                upload(&data, &config, Trigger::Schedule).await.unwrap(),
                Outcome::NotDue
            );
        } else {
            assert_eq!(outcome, Outcome::Off);
        }
        let _ = fs::remove_dir_all(&directory);
    }

    #[test]
    fn settings_live_in_the_global_configuration() {
        let directory =
            std::env::temp_dir().join(format!("haarness-usage-{}", uuid::Uuid::now_v7()));
        fs::create_dir_all(&directory).unwrap();
        assert_eq!(configured(&directory), None);
        set_enabled(&directory, false).unwrap();
        assert_eq!(configured(&directory), Some(false));
        set_enabled(&directory, true).unwrap();
        assert_eq!(configured(&directory), Some(true));
        let data = directory.join("data");
        let id = install_id(&data).unwrap();
        assert_eq!(install_id(&data).unwrap(), id, "the id is stable");
        let _ = fs::remove_dir_all(&directory);
    }
}

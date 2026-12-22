//! Ordered, last-match-wins permission rules over `permission:pattern`
//! operation strings, with wildcard semantics and
//! independently-evaluated ceilings.
//!
//! Ordinary tool defaults: everything runs (`*` = allow),
//! with prompts for external paths and environment secrets. Haarness also
//! asks for loop protection, agent changes, and generated media. Tightening
//! is user configuration; "Allow always"
//! learns generalized command-prefix patterns (see [`bash`]/[`arity`]).

pub mod arity;
pub mod bash;
pub mod script;

use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionDecision {
    Allow,
    Ask,
    Deny,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionRule {
    pub pattern: String,
    pub decision: PermissionDecision,
}

/// The outcome of evaluating one operation, carrying the matched rule so
/// config denials can tell the model exactly which rule fired (and that
/// retrying is pointless).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evaluation {
    pub decision: PermissionDecision,
    pub matched: Option<String>,
    /// The ask is about one of Haarness's own configuration files (see
    /// [`is_config_path`]): only a person answers it, never Auto, a
    /// `--yolo` or scheduled run, or a hook, and it offers no "always".
    pub protected: bool,
    /// A rule someone configured decided (a person's, a project's or an
    /// agent's), not one of Haarness's defaults: Auto's reviewer leaves a
    /// configured ask about something narrower than a whole tool to a person.
    pub configured: bool,
}

/// The rule an edit of a configuration file is asked under, as
/// [`Evaluation::matched`] names it.
pub const CONFIG_EDIT_RULE: &str = "edit:<haarness configuration>";

/// The rule a read of a file where Haarness keeps sign-ins is asked under,
/// as [`Evaluation::matched`] names it (see [`is_credential_store_path`]).
pub const CREDENTIAL_READ_RULE: &str = "read:<haarness sign-ins>";

/// The rule a change of such a file through the file tools is asked under.
pub const CREDENTIAL_EDIT_RULE: &str = "edit:<haarness sign-ins>";

/// What a place [`record_credential_store`] names holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Store {
    /// The file itself.
    File,
    /// Every file in the folder.
    Folder,
    /// Every file of its name in its folder or any folder below.
    Below,
}

/// Where this process keeps sign-ins and tokens: see
/// [`record_credential_store`].
static CREDENTIAL_STORES: std::sync::LazyLock<parking_lot::RwLock<Vec<(PathBuf, Store)>>> =
    std::sync::LazyLock::new(Default::default);

fn record(path: &Path, kind: Store) {
    let path = normalize_absolute(path);
    let mut stores = CREDENTIAL_STORES.write();
    if !stores.iter().any(|(known, _)| *known == path) {
        stores.push((path, kind));
    }
}

/// Record a file where this process keeps sign-ins (provider keys in
/// `auth.json`, the Cloud sign-in in `credentials.json`), or a `folder` of
/// them (MCP sign-in tokens), so [`is_credential_store_path`] knows it.
pub fn record_credential_store(path: PathBuf, folder: bool) {
    record(&path, if folder { Store::Folder } else { Store::File });
}

/// Record that every file named `name` in `folder`, or in any folder below
/// it, holds a token (the address and token of the server of each project,
/// `runtime.json` in the cache folder), so [`is_credential_store_path`]
/// knows them.
pub fn record_credential_files_below(folder: &Path, name: &str) {
    record(&folder.join(name), Store::Below);
}

/// Whether `path` is where Haarness keeps sign-ins or tokens: a file
/// [`record_credential_store`] named, a temporary copy written while saving
/// it (`auth.tmp-…`, `auth.json.tmp-…` or `.auth.json-…`), its lock
/// (`auth.json.lock`), the copy kept of a damaged one
/// (`auth.json.unreadable-…`), anything in a folder of them, or a file of a name
/// [`record_credential_files_below`] gave below its folder. Compared as full
/// paths, after `.` and `..`, as written and through links in the folders
/// (letter case aside), never by name alone: a project's own `auth.json` is
/// an ordinary file. A path whose own names are none of those is not one,
/// with no look at the disk, so the many files a search judges cost
/// nothing: callers also judge where a link leads (a read's resolved path,
/// the shell's placed arguments, a search's link targets). A model-run read
/// of one asks a person every time, and searches leave it out.
#[must_use]
pub fn is_credential_store_path(path: &Path) -> bool {
    let stores = CREDENTIAL_STORES.read();
    if stores.is_empty() || !path.is_absolute() {
        return false;
    }
    let written = normalize_absolute(path);
    if !names_a_store(&stores, &written) {
        return false;
    }
    let key = |path: &Path| path.to_string_lossy().to_lowercase();
    let spellings = |path: &Path| {
        let mut spellings = vec![key(path)];
        if let Ok(real) = crate::paths::canonicalize(path) {
            spellings.push(key(&real));
        }
        spellings
    };
    // Whether `inner` is `outer` or (with `below`) inside it, by any
    // spelling of each.
    let within = |inner: &Path, outer: &Path, below: bool| {
        let outer = spellings(outer);
        spellings(inner).iter().any(|inner| {
            outer.iter().any(|outer| {
                inner == outer
                    || below
                        && inner
                            .strip_prefix(outer.as_str())
                            .is_some_and(|rest| rest.starts_with(['/', '\\']))
            })
        })
    };
    let real = crate::paths::canonicalize(path).ok();
    [Some(written), real]
        .into_iter()
        .flatten()
        .any(|candidate| {
            stores.iter().any(|(store, kind)| match kind {
                Store::Folder => candidate
                    .parent()
                    .is_some_and(|folder| within(folder, store, true)),
                Store::File | Store::Below => {
                    store_file_name(store, &candidate)
                        && match (candidate.parent(), store.parent()) {
                            (Some(folder), Some(home)) => {
                                within(folder, home, *kind == Store::Below)
                            }
                            _ => false,
                        }
                }
            })
        })
}

/// Whether a path, as a command line writes it, may name where Haarness
/// keeps sign-ins by its names alone; [`is_credential_store_path`] decides
/// once it is placed. The shell reading places only such paths among the
/// arguments it would not place otherwise.
pub(crate) fn may_name_credential_store(value: &str) -> bool {
    let stores = CREDENTIAL_STORES.read();
    !stores.is_empty() && names_a_store(&stores, Path::new(value))
}

/// Whether `candidate`'s names are those of a store: its file name is a
/// store file's (see [`store_file_name`]), or one of its folders is named as
/// a folder of them is.
fn names_a_store(stores: &[(PathBuf, Store)], candidate: &Path) -> bool {
    stores.iter().any(|(store, kind)| {
        if *kind == Store::Folder {
            return store.file_name().is_some_and(|name| {
                candidate
                    .components()
                    .any(|part| part.as_os_str().eq_ignore_ascii_case(name))
            });
        }
        store_file_name(store, candidate)
    })
}

/// Whether `candidate`'s name is the store file's, its temporary copy's, its
/// lock's or that of the copy kept of it when it was damaged.
fn store_file_name(store: &Path, candidate: &Path) -> bool {
    let (Some(store), Some(name)) = (store.file_name(), candidate.file_name()) else {
        return false;
    };
    let store = file_name_key(&store.to_string_lossy());
    let name = file_name_key(&name.to_string_lossy());
    let stem = store
        .rsplit_once('.')
        .map_or(store.as_str(), |(stem, _)| stem);
    name == store
        || name == format!("{store}.lock")
        || name.starts_with(&format!("{store}.tmp-"))
        || name.starts_with(&format!("{store}.unreadable-"))
        || name.starts_with(&format!("{stem}.tmp-"))
        || name.starts_with(&format!(".{store}-"))
}

/// Whether `path` (after `.` and `..`, at any depth) is a file Haarness, or a
/// tool it reads settings from, takes permissions, hooks, MCP servers,
/// extensions or providers from: `haarness.json{,c}`, `opencode.json{,c}`,
/// `.haarness/config.toml`, `.haarness/extensions.json` and the extension code
/// under `.haarness/extensions/`, `.claude/settings.json`,
/// `.claude/settings.local.json`, `.mcp.json`, a plugin's `hooks/hooks.json`
/// and `.claude-plugin/plugin.json`, the global configuration folder's
/// `config.toml`, `extensions.json`, `extensions/` and `prompts/`, and every
/// file of the system configuration folder (`HAARNESS_SYSTEM_CONFIG_DIR`). An
/// agent that changes one could widen its own permissions, or rewrite its own
/// instructions, at the next reload, so an edit asks a person unless a rule
/// naming the file allows it. Names compare without case and without the
/// trailing dots and spaces Windows drops.
#[must_use]
pub fn is_config_path(path: &Path) -> bool {
    let path = normalize_absolute(path);
    let names: Vec<String> = path
        .components()
        .filter_map(|component| match component {
            Component::Normal(name) => Some(file_name_key(&name.to_string_lossy())),
            _ => None,
        })
        .collect();
    let Some((name, folders)) = names.split_last() else {
        return false;
    };
    let parent = folders.last().map(String::as_str);
    if matches!(
        name.as_str(),
        "haarness.json" | "haarness.jsonc" | "opencode.json" | "opencode.jsonc" | ".mcp.json"
    ) {
        return true;
    }
    let pair = (parent.unwrap_or_default(), name.as_str());
    if matches!(
        pair,
        (".haarness", "config.toml" | "extensions.json")
            | (".claude", "settings.json" | "settings.local.json")
            | ("hooks", "hooks.json")
            | (".claude-plugin", "plugin.json")
    ) {
        return true;
    }
    // Extension code, which runs inside Haarness and can answer approvals.
    if folders
        .windows(2)
        .any(|pair| pair[0] == ".haarness" && pair[1] == "extensions")
    {
        return true;
    }
    global_config_dir().is_some_and(|global| is_global_config_path(&path, &global))
        || system_config_dir().is_some_and(|base| is_system_config_path(&path, &base))
}

/// Whether `path` is one of the global configuration folder's own files:
/// `config.toml`, `computer-use.json`, `extensions.json`, `haarness.json{,c}`, `opencode.json{,c}`,
/// extension code under `extensions/` or a prompt file under `prompts/`. The
/// folder and each of those may be a link (dotfiles kept elsewhere and linked
/// in, as `stow` does), so the files they really lead to count too.
#[must_use]
pub fn is_global_config_path(path: &Path, global: &Path) -> bool {
    const FILES: [&str; 7] = [
        "config.toml",
        "computer-use.json",
        "extensions.json",
        "haarness.json",
        "haarness.jsonc",
        "opencode.json",
        "opencode.jsonc",
    ];
    let path = normalize_absolute(path);
    let real_path = crate::paths::canonicalize(&path).ok();
    let names = |candidate: &Path| path == candidate || real_path.as_deref() == Some(candidate);
    let global = normalize_absolute(global);
    let roots = [
        Some(global.clone()),
        crate::paths::canonicalize(&global).ok(),
    ];
    // A path inside the folder, as written or through the folder's link.
    let inside = roots.iter().flatten().any(|root| {
        [Some(&path), real_path.as_ref()]
            .into_iter()
            .flatten()
            .any(|path| {
                path.strip_prefix(root).is_ok_and(|rest| {
                    let rest: Vec<String> = rest
                        .components()
                        .map(|part| file_name_key(&part.as_os_str().to_string_lossy()))
                        .collect();
                    match rest.as_slice() {
                        [name] => FILES.contains(&name.as_str()),
                        [folder, _, ..] => folder == "extensions" || folder == "prompts",
                        [] => false,
                    }
                })
            })
    });
    // Or where one of the files, or the extensions or prompts folder, really is.
    inside
        || FILES
            .iter()
            .filter_map(|name| crate::paths::canonicalize(global.join(name)).ok())
            .any(|real| names(&real))
        || ["extensions", "prompts"].iter().any(|folder| {
            crate::paths::canonicalize(global.join(folder)).is_ok_and(|real| {
                [Some(&path), real_path.as_ref()]
                    .into_iter()
                    .flatten()
                    .any(|path| path.starts_with(&real) && path != &real)
            })
        })
}

/// Whether `path` is inside the system configuration folder, as written or
/// where the folder (or the file) really is: all of it is configuration that
/// a team or device management ships, and Haarness only reads it.
#[must_use]
pub fn is_system_config_path(path: &Path, base: &Path) -> bool {
    let path = normalize_absolute(path);
    let real_path = crate::paths::canonicalize(&path).ok();
    let base = normalize_absolute(base);
    [Some(base.clone()), crate::paths::canonicalize(&base).ok()]
        .iter()
        .flatten()
        .any(|root| {
            [Some(&path), real_path.as_ref()]
                .into_iter()
                .flatten()
                .any(|path| path.starts_with(root) && path != root)
        })
}

/// A file or folder name as Haarness compares it: lower case, without the
/// trailing dots and spaces Windows drops when it creates the file.
fn file_name_key(name: &str) -> String {
    name.trim_end_matches(['.', ' ']).to_ascii_lowercase()
}

static GLOBAL_CONFIG_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Record the folder this process reads its global configuration from (the
/// CLI's resolved layout), so [`is_config_path`] protects exactly that one.
/// The first call wins.
pub fn set_global_config_dir(dir: PathBuf) {
    let _ = GLOBAL_CONFIG_DIR.set(dir);
}

static SYSTEM_CONFIG_DIR: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();

/// Record the system configuration folder this process reads, if any (the
/// CLI's resolved `HAARNESS_SYSTEM_CONFIG_DIR`), so [`is_config_path`] protects
/// all of it. The first call wins.
pub fn set_system_config_dir(dir: Option<PathBuf>) {
    let _ = SYSTEM_CONFIG_DIR.set(dir);
}

/// The system configuration folder: the one the CLI recorded, else the
/// process environment's; never the machine's own in this crate's tests.
fn system_config_dir() -> Option<PathBuf> {
    if let Some(dir) = SYSTEM_CONFIG_DIR.get() {
        return dir.clone();
    }
    if cfg!(test) {
        return None;
    }
    haarness_protocol::system_config_dir()
}

/// The global configuration folder: the one the CLI recorded, else
/// [`global_config_dir_from`] the process environment.
#[must_use]
pub fn global_config_dir() -> Option<PathBuf> {
    if let Some(dir) = GLOBAL_CONFIG_DIR.get() {
        return Some(dir.clone());
    }
    global_config_dir_from(&|name| std::env::var_os(name))
}

/// The global configuration folder for an environment, resolved as the
/// CLI's `Paths` does: `$HAARNESS_DATA_DIR/config`, `$HAARNESS_HOME/config`,
/// `$XDG_CONFIG_HOME/haarness`, then `.config/haarness` in `$HOME` (or, on
/// Windows, `%USERPROFILE%`).
#[must_use]
pub fn global_config_dir_from(env: &dyn Fn(&str) -> Option<std::ffi::OsString>) -> Option<PathBuf> {
    let set = |name: &str| {
        env(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    if let Some(root) = set("HAARNESS_DATA_DIR") {
        return Some(root.join("config"));
    }
    if let Some(root) = set("HAARNESS_HOME").filter(|path| path.is_absolute()) {
        return Some(root.join("config"));
    }
    set("XDG_CONFIG_HOME")
        .filter(|path| path.is_absolute())
        .or_else(|| {
            env("HOME")
                .map(PathBuf::from)
                .or_else(|| set("USERPROFILE"))
                .map(|home| home.join(".config"))
        })
        .map(|base| base.join("haarness"))
}

/// Whether a rule's pattern covers every file rather than naming some: `*`,
/// `edit:*`, `edit:**` or `edit:**/*`. Such a rule (or an "always" answer,
/// which is `edit:*`) does not open a configuration file.
fn catch_all(rule: &PermissionRule) -> bool {
    rule.pattern == "*"
        || rule.pattern.split_once(':').is_some_and(|(_, target)| {
            target
                .chars()
                .all(|character| matches!(character, '*' | '/'))
        })
}

/// Whether an allow rule opens the protected file `name`: its last path
/// segment holds the name literally, as `haarness.json`, `**/haarness.json`
/// and `*.mcp.json` do, while `*.json`, `.claude/**` and `edit:*` do not.
fn names_file(rule: &PermissionRule, name: &str) -> bool {
    !catch_all(rule)
        && rule.pattern.split_once(':').is_some_and(|(_, target)| {
            let last = target.rsplit(['/', '\\']).next().unwrap_or(target);
            !name.is_empty() && file_name_key(last).contains(name)
        })
}

#[derive(Debug, Clone, Default)]
pub struct PermissionEngine {
    rules: Vec<PermissionRule>,
    /// How many of `rules`, from the start, are Haarness's defaults.
    builtin: usize,
    repository_grants: Vec<PermissionRule>,
    session_rules: Vec<PermissionRule>,
    /// Evaluated independently of the rules: a ceiling `deny` wins even when
    /// a later rule or session approval allows. The agent's own (the plan
    /// agent's write boundary).
    ceilings: Vec<PermissionRule>,
    /// The boundaries a child agent inherits from the chats above it, each
    /// one ruleset evaluated on its own, so one that ends with a broad allow
    /// never reopens another's deny. Unlike the agent's own ceiling, they
    /// differ between sessions of one agent, so they refuse calls but never
    /// take a tool out of the list the model sees.
    inherited: Vec<Vec<PermissionRule>>,
    /// Haarness's defaults followed by the rules of the system folder and
    /// the person's global files (and, for an agent they define, its own),
    /// evaluated on their own like an inherited boundary: what they deny
    /// stays denied whatever a project's files or a project's agent add
    /// after them. Their own later allow still lifts their own deny, as in
    /// one list, and their asks are not held, so a project's allow still
    /// answers one. Empty when no one set it (see [`Self::set_floor`]).
    floor: Vec<PermissionRule>,
    /// How many of `floor`, from the start, are Haarness's defaults.
    floor_builtin: usize,
    /// Each configured `external_directory` rule whose folder is a link, in
    /// the form the asks use (the folder it leads to), from the
    /// process-wide [`configured_real_folder`]: never resolved on a check.
    real_folders: std::collections::BTreeMap<String, String>,
    /// The project folder, when known: `read`, `edit` and `list` rules then
    /// name a project file however the call spelled its path.
    workspace: Option<PathBuf>,
}

/// Permissions whose patterns are file paths. A rule for one of them written
/// relative to the project also names the file's absolute path, and an
/// absolute rule its project-relative one.
const PATH_PERMISSIONS: [&str; 3] = ["read", "edit", "list"];

/// The built-in `read` rules for environment secrets, in order (last match
/// wins). A template of the settings (`.env.example`, `.env.sample`,
/// `.env.template`, `.env.dist`, as [`crate::instructions::is_template`]
/// names them) holds no secret. Packages ship `.env` files, often as test
/// fixtures, so a file inside a `node_modules` folder is read without
/// asking; `*` crosses `/`, so the two allows cover such a folder at any
/// depth, in relative and absolute paths alike. They also name a file of
/// settings whose name is spelled in another case: see [`fold_env_name`].
const SECRET_READ_RULES: [(&str, PermissionDecision); 8] = [
    ("*.env", PermissionDecision::Ask),
    ("*.env.*", PermissionDecision::Ask),
    ("*.env.example", PermissionDecision::Allow),
    ("*.env.sample", PermissionDecision::Allow),
    ("*.env.template", PermissionDecision::Allow),
    ("*.env.dist", PermissionDecision::Allow),
    ("node_modules/*", PermissionDecision::Allow),
    ("*/node_modules/*", PermissionDecision::Allow),
];

/// `path` (a path, or the target of an operation) with its file's name in
/// lower case, when that name is one of a file of settings spelled in
/// another case: it ends in `.env` (`.ENV`, `Staging.Env`) or starts with
/// `.env.` (`.ENV.LOCAL`). On a disk that ignores case (macOS's and
/// Windows' by default) `.ENV` is the file `.env`. Other names, and the
/// folders on the way, stay as written, so a source file such as
/// `Theme.Env.ts` is no secret. `None` when nothing changes.
fn fold_env_name(path: &str) -> Option<String> {
    let start = path.rfind(['/', '\\']).map_or(0, |at| at + 1);
    let name = &path[start..];
    let folded = name.to_ascii_lowercase();
    let settings = folded
        .strip_suffix("env")
        .is_some_and(|stem| stem.ends_with('.'))
        || folded.starts_with(".env.");
    (folded != name && settings).then(|| format!("{}{folded}", &path[..start]))
}

/// How a remembered rule for one shell command exactly as written starts:
/// see [`exact_rule`].
const EXACT_RULE: &str = "bash:=";

/// The remembered rule for exactly the shell command `operation`
/// (`bash:cat .env`) reading exactly `files` (where they really are):
/// [`EXACT_RULE`] and the SHA-256 of both, so the stores that keep Always
/// answers never hold the command's text, which may carry a credential, and
/// the same text reading another file (after a `cd`, from another folder or
/// worktree, or a file a glob newly matches) is another command. It is
/// compared by equality alone, never matched as a pattern (see
/// [`PermissionEngine::allowed_by_choice`]).
#[must_use]
pub fn exact_rule(operation: &str, files: &[&Path]) -> String {
    use sha2::Digest;
    let mut files: Vec<std::borrow::Cow<'_, str>> =
        files.iter().map(|file| file.to_string_lossy()).collect();
    files.sort();
    files.dedup();
    let mut digest = sha2::Sha256::new();
    digest.update(operation.as_bytes());
    for file in files {
        digest.update([0]);
        digest.update(file.as_bytes());
    }
    format!("{EXACT_RULE}{}", hex::encode(digest.finalize()))
}

/// Whether `pattern` is an [`exact_rule`].
fn is_exact_rule(pattern: &str) -> bool {
    pattern.strip_prefix(EXACT_RULE).is_some_and(|digest| {
        digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

/// Whether the built-in read rules ask before reading this path, after `.`
/// and `..` are resolved lexically. Search tools leave such a secret-named
/// file out and only say how many they left out; an explicit read of one
/// still asks. Configured rules play no part, so every search hides the same
/// files. A file of settings counts in any case ([`fold_env_name`]), as the
/// read rules read it.
#[must_use]
pub fn is_secret_path(path: &Path) -> bool {
    secret_by_rules(path, true)
}

/// [`is_secret_path`] with every rule matched as written: for a name that
/// may be no file at all (a word in a command line), which counts in
/// another case only when it is one.
#[must_use]
pub(crate) fn is_secret_name(path: &Path) -> bool {
    secret_by_rules(path, false)
}

fn secret_by_rules(path: &Path, any_case: bool) -> bool {
    let path = normalize_absolute(path);
    let path = path.to_string_lossy();
    let folded = any_case.then(|| fold_env_name(&path)).flatten();
    let path = folded.as_deref().unwrap_or(&path);
    SECRET_READ_RULES
        .iter()
        .rfind(|(pattern, _)| wildcard_match(pattern, path))
        .is_some_and(|(_, decision)| *decision == PermissionDecision::Ask)
}

impl PermissionEngine {
    #[must_use]
    pub fn new(rules: Vec<PermissionRule>) -> Self {
        let mut engine = Self {
            rules: rules.into_iter().map(normalize_rule_aliases).collect(),
            builtin: 0,
            session_rules: Vec::new(),
            repository_grants: Vec::new(),
            ceilings: Vec::new(),
            inherited: Vec::new(),
            floor: Vec::new(),
            floor_builtin: 0,
            real_folders: std::collections::BTreeMap::new(),
            workspace: None,
        };
        let rules = engine.rules.clone();
        engine.learn(&rules);
        engine
    }

    /// Record where the configured `external_directory` rules among `rules`
    /// really lead (see `real_folders`), resolving each pattern once per
    /// process.
    fn learn(&mut self, rules: &[PermissionRule]) {
        self.learn_with(rules, configured_real_folder);
    }

    /// [`learn`](Self::learn) for rules that may mix configured rules with
    /// answers (a parent's boundary): only what the process already resolved
    /// for a configured rule is used, and nothing is followed now.
    fn learn_resolved(&mut self, rules: &[PermissionRule]) {
        self.learn_with(rules, resolved_real_folder);
    }

    fn learn_with(&mut self, rules: &[PermissionRule], real: fn(&str) -> Option<String>) {
        for rule in rules {
            if !self.real_folders.contains_key(&rule.pattern)
                && let Some(real) = real(&rule.pattern)
            {
                self.real_folders.insert(rule.pattern.clone(), real);
            }
        }
    }

    /// Let path rules name a file in `workspace` by either spelling: a model
    /// may read `/project/secrets/key` while the rule says `secrets/*`, or
    /// the other way round. Rules starting with `*` match as written.
    pub fn set_workspace(&mut self, workspace: &Path) {
        self.workspace = Some(workspace.to_path_buf());
    }

    /// Ordinary tools run by default. External paths and environment secrets
    /// require approval, alongside explicit agent changes and generated media.
    #[must_use]
    pub fn build_defaults() -> Self {
        let mut rules = vec![
            rule("*", PermissionDecision::Allow),
            // Switching the active primary agent changes the governing prompt
            // and permissions for future turns, so require an explicit user
            // approval even though ordinary tools auto-run.
            rule("agent_switch:*", PermissionDecision::Ask),
            // Generated media is an external, billable side effect and also
            // writes a workspace artifact. Keep it opt-in even under the
            // otherwise permissive default profile.
            rule("media_generate:*", PermissionDecision::Ask),
            rule("doom_loop:*", PermissionDecision::Ask),
            rule("external_directory:*", PermissionDecision::Ask),
            rule("browser_site:*", PermissionDecision::Ask),
            // Acting on this Mac's screen asks a person (the computer tools'
            // approvals are explicit, so no allow rule answers them anyway).
            rule("computer:*", PermissionDecision::Ask),
        ];
        rules.extend(
            SECRET_READ_RULES
                .iter()
                .map(|(pattern, decision)| rule(&format!("read:{pattern}"), *decision)),
        );
        let mut engine = Self::new(rules);
        engine.builtin = engine.rules.len();
        engine
    }

    /// The plan agent gets the same base rules plus a write-denying ceiling
    /// (plan files excepted). As a ceiling it cannot be re-opened by user
    /// config or session approvals.
    #[must_use]
    pub fn plan_defaults() -> Self {
        let mut engine = Self::build_defaults();
        engine.ceilings = plan_ceiling();
        let ceilings = engine.ceilings.clone();
        engine.learn(&ceilings);
        engine
    }

    pub fn approve_always(&mut self, pattern: impl Into<String>) {
        // An answer names the folder an ask named, which is already where
        // the path really leads: it is never followed.
        self.session_rules
            .push(normalize_rule_aliases(PermissionRule {
                pattern: pattern.into(),
                decision: PermissionDecision::Allow,
            }));
    }
    pub fn add_rule(&mut self, rule: PermissionRule) {
        let rule = normalize_rule_aliases(rule);
        self.learn(std::slice::from_ref(&rule));
        self.rules.push(rule);
    }
    /// Hold the denies of `rules`, the system folder's and the person's
    /// global rules in their order, after Haarness's defaults: see `floor`.
    /// They still have to be added as rules too.
    pub fn set_floor(&mut self, rules: impl IntoIterator<Item = PermissionRule>) {
        self.floor = self.rules[..self.builtin].to_vec();
        self.floor_builtin = self.builtin;
        for rule in rules {
            self.add_floor_rule(rule);
        }
    }
    /// One more rule of the floor, after those set: an agent's own rule when
    /// the person or the system folder defines the agent. It still has to
    /// be added as a rule too.
    pub fn add_floor_rule(&mut self, rule: PermissionRule) {
        let rule = normalize_rule_aliases(rule);
        self.learn(std::slice::from_ref(&rule));
        self.floor.push(rule);
    }
    pub fn add_repository_grant(&mut self, rule: PermissionRule) {
        self.repository_grants.push(normalize_rule_aliases(rule));
    }
    /// An "always" answer (this session or this workspace). It settles what
    /// the configured rules leave as a question and never reopens their deny.
    /// Like a repository grant it names the folder its ask named, so it is
    /// never followed through a link.
    pub fn add_grant(&mut self, rule: PermissionRule) {
        self.session_rules.push(normalize_rule_aliases(rule));
    }
    pub fn add_ceiling(&mut self, rule: PermissionRule) {
        let rule = normalize_rule_aliases(rule);
        self.learn(std::slice::from_ref(&rule));
        self.ceilings.push(rule);
    }
    /// Bound this engine by a parent's [`boundary`](Self::boundary): each of
    /// its rulesets refuses what it denies, whatever the others allow.
    pub fn add_inherited_ceiling(
        &mut self,
        boundary: impl IntoIterator<Item = Vec<PermissionRule>>,
    ) {
        let boundary: Vec<Vec<PermissionRule>> = boundary
            .into_iter()
            .map(|rules| rules.into_iter().map(normalize_rule_aliases).collect())
            .collect();
        for rules in &boundary {
            self.learn_resolved(rules);
        }
        self.inherited.extend(boundary);
    }
    /// The effective ruleset (rules + session approvals), e.g. to snapshot a
    /// parent's boundary as a child agent's ceiling.
    #[must_use]
    pub fn flattened_rules(&self) -> Vec<PermissionRule> {
        // Configured rules last, so their deny stays final for a child too.
        self.repository_grants
            .iter()
            .chain(&self.session_rules)
            .chain(&self.rules)
            .cloned()
            .collect()
    }

    /// Everything that bounds this engine, as rulesets to evaluate one by
    /// one: its effective rules, its own ceiling and those it inherited. A
    /// child agent inherits this as its ceiling so it can never escalate
    /// past its parent.
    #[must_use]
    pub fn boundary(&self) -> Vec<Vec<PermissionRule>> {
        let mut boundary = vec![self.flattened_rules()];
        if !self.ceilings.is_empty() {
            boundary.push(self.ceilings.clone());
        }
        if self.floor.len() > self.floor_builtin {
            boundary.push(self.floor.clone());
        }
        boundary.extend(self.inherited.iter().cloned());
        boundary
    }

    #[must_use]
    pub fn evaluate(&self, operation: &str) -> PermissionDecision {
        self.evaluate_detailed(operation).decision
    }

    #[must_use]
    pub fn evaluate_detailed(&self, operation: &str) -> Evaluation {
        self.evaluate_passing_over(operation, &|_| false, PermissionDecision::Ask)
    }

    /// Whether someone chose to allow one shell command itself rather than
    /// everything: `matched`, the rule its evaluation names, is a configured
    /// allow narrower than everything (a blanket `bash:*` says nothing about
    /// any one command), or a remembered allow (an "always" answer or a
    /// repository grant) is `exact`, the command's [`exact_rule`]. A
    /// remembered allow that is a pattern (`bash:cat *`, what Always shows
    /// for `cat .env`) was given for one command and reaches others only by
    /// being generalized: when `generalized` says so, the remembered rule
    /// `matched` names counts too, whatever its shape.
    #[must_use]
    pub fn allowed_by_choice(&self, matched: Option<&str>, exact: &str, generalized: bool) -> bool {
        let configured = matched.is_some_and(|matched| {
            self.rules.iter().skip(self.builtin).any(|rule| {
                rule.decision == PermissionDecision::Allow
                    && rule.pattern == matched
                    && !catch_all(rule)
            })
        });
        configured
            || self
                .session_rules
                .iter()
                .chain(&self.repository_grants)
                .any(|rule| {
                    rule.decision == PermissionDecision::Allow
                        && !catch_all(rule)
                        && (rule.pattern == exact
                            || (generalized && matched == Some(rule.pattern.as_str())))
                })
    }

    /// The verdict on a pattern read from inside a written shell command
    /// (another spelling of it, or a command it runs). In every layer
    /// (ceilings, configured rules, remembered answers) the rules `covers`
    /// holds for are passed over: rules that also name the command as
    /// written, such as a blanket `*`, `"bash": "ask"` or an allow for the
    /// wrapper, judged that command already. What no other rule names is
    /// allowed. So a ceiling's blanket deny with an allow for `timeout *`
    /// leaves `cargo test` in `timeout 5 cargo test` alone, while a deny for
    /// `tool-x *` in any layer refuses `timeout 5 tool-x a`.
    #[must_use]
    pub fn evaluate_reading(&self, operation: &str, covers: &dyn Fn(&str) -> bool) -> Evaluation {
        self.evaluate_passing_over(operation, covers, PermissionDecision::Allow)
    }

    /// A bash rule that denies or asks without covering the command as
    /// written (`covers`), with its decision: a deny when there is one, in
    /// any layer, else an ask. A command whose readings a limit stopped is
    /// refused or asked about when one exists.
    #[must_use]
    pub fn narrower_bash_rule(
        &self,
        covers: &dyn Fn(&str) -> bool,
    ) -> Option<(String, PermissionDecision)> {
        let narrower = |decision: PermissionDecision| {
            std::iter::once(&self.ceilings)
                .chain(&self.inherited)
                .chain(std::iter::once(&self.rules))
                .flatten()
                .filter(|rule| rule.decision == decision)
                .filter(|rule| {
                    rule.pattern
                        .split_once(':')
                        .is_some_and(|(permission, _)| wildcard_match(permission, "bash"))
                })
                .find(|rule| !covers(&rule.pattern))
                .map(|rule| (rule.pattern.clone(), decision))
        };
        narrower(PermissionDecision::Deny).or_else(|| narrower(PermissionDecision::Ask))
    }

    fn evaluate_passing_over(
        &self,
        operation: &str,
        passed_over: &dyn Fn(&str) -> bool,
        unmatched: PermissionDecision,
    ) -> Evaluation {
        self.evaluate_passing_over_with_fold(operation, passed_over, unmatched, FOLD_PATH_CASE)
    }

    fn evaluate_passing_over_with_fold(
        &self,
        operation: &str,
        passed_over: &dyn Fn(&str) -> bool,
        unmatched: PermissionDecision,
        fold_path_case: bool,
    ) -> Evaluation {
        let operation = normalize_operation_alias(operation);
        let spellings = self.path_spellings(&operation);
        let path_op = operation
            .split_once(':')
            .is_some_and(|(permission, _)| is_path_permission(permission));
        let names_with = |rule: &PermissionRule, ignore_case: bool| {
            rule_names(
                rule,
                &operation,
                &spellings,
                &self.real_folders,
                ignore_case,
            ) && !passed_over(&rule.pattern)
        };
        let names = |rule: &&PermissionRule| {
            names_with(
                rule,
                fold_path_case && path_op && rule.decision != PermissionDecision::Ask,
            )
        };
        // Ceilings first and independently: their deny is final.
        for ceiling in std::iter::once(&self.ceilings).chain(&self.inherited) {
            if let Some(ceiling) = ceiling.iter().rfind(names)
                && ceiling.decision == PermissionDecision::Deny
            {
                return Evaluation {
                    decision: PermissionDecision::Deny,
                    matched: Some(ceiling.pattern.clone()),
                    protected: false,
                    configured: true,
                };
            }
        }
        // Then the floor, on its own: a project's rules never reopen what
        // the person's or the system folder's rules deny.
        if let Some(at) = self.floor.iter().rposition(|rule| names(&rule))
            && self.floor[at].decision == PermissionDecision::Deny
        {
            return Evaluation {
                decision: PermissionDecision::Deny,
                matched: Some(self.floor[at].pattern.clone()),
                protected: false,
                configured: at >= self.floor_builtin,
            };
        }
        // A read or a change of a file where Haarness keeps sign-ins asks a
        // person every time unless a deny refuses it: no rule, Always
        // answer, Auto, `--yolo` or hook answers it.
        if let Some((permission, target)) = operation
            .split_once(':')
            .filter(|(permission, _)| matches!(*permission, "read" | "edit"))
            && self.names_credential_store(target)
        {
            if let Some(rule) = self
                .rules
                .iter()
                .rfind(names)
                .filter(|rule| rule.decision == PermissionDecision::Deny)
            {
                return Evaluation {
                    decision: PermissionDecision::Deny,
                    matched: Some(rule.pattern.clone()),
                    protected: false,
                    configured: true,
                };
            }
            return Evaluation {
                decision: PermissionDecision::Ask,
                matched: Some(
                    if permission == "edit" {
                        CREDENTIAL_EDIT_RULE
                    } else {
                        CREDENTIAL_READ_RULE
                    }
                    .into(),
                ),
                protected: true,
                configured: false,
            };
        }
        let mut configured_at = self.rules.iter().enumerate().rposition(|(index, rule)| {
            let allow_fold = rule.decision == PermissionDecision::Allow && index >= self.builtin;
            let ignore = fold_path_case
                && path_op
                && (rule.decision == PermissionDecision::Deny || allow_fold);
            names_with(rule, ignore)
        });
        // On case-insensitive volumes (macOS), an allow rule that matched only
        // by folding letter case must never win over a later ask rule that
        // matches the same path when case-folded. Fall back to exact case for
        // allow/ask (while keeping denies case-insensitive).
        if fold_path_case
            && path_op
            && let Some(at) = configured_at
            && self.rules[at].decision == PermissionDecision::Allow
            && !names_with(&self.rules[at], false)
            && self.rules[at + 1..]
                .iter()
                .any(|rule| rule.decision == PermissionDecision::Ask && names_with(rule, true))
        {
            configured_at = self
                .rules
                .iter()
                .rposition(|rule| names_with(rule, rule.decision == PermissionDecision::Deny));
        }
        let configured = configured_at.map(|index| &self.rules[index]);
        let folded_ask_exists = fold_path_case
            && path_op
            && self
                .rules
                .iter()
                .any(|rule| rule.decision == PermissionDecision::Ask && names_with(rule, true));
        let grant_matches = |rule: &&PermissionRule| {
            let ignore = fold_path_case
                && path_op
                && rule.decision != PermissionDecision::Ask
                && !folded_ask_exists;
            names_with(rule, ignore)
        };
        let grant = self.session_rules.iter().rfind(grant_matches);
        let repository = self.repository_grants.iter().rfind(grant_matches);
        // An "always" answer or sharing consent never reopens a configured
        // deny: `always` on `git push origin` must not allow a denied
        // `git push --force`.
        let matched = if configured.is_none_or(|rule| rule.decision != PermissionDecision::Deny) {
            repository.or(grant).or(configured)
        } else {
            configured
        };
        // An edit of a configuration file asks unless a deny refuses it or
        // an allow names it: a blanket `edit: allow`, an allow for a folder
        // or `*.json`, or an "always" answer to another edit never opens it.
        if let Some(target) = operation
            .split_once(':')
            .filter(|(permission, _)| *permission == "edit")
            .map(|(_, target)| target)
            // `~/.config/haarness/config.toml` is the file in the home folder.
            .filter(|target| is_config_path(Path::new(expand_home(target).as_ref())))
        {
            let name = Path::new(target)
                .file_name()
                .map(|name| file_name_key(&name.to_string_lossy()))
                .unwrap_or_default();
            // The last rule of each layer that counts here: an allow that
            // does not name the file is passed over.
            let counts = |rule: &&PermissionRule| {
                names(rule)
                    && (rule.decision != PermissionDecision::Allow || names_file(rule, &name))
            };
            let configured = self.rules.iter().rfind(counts);
            if let Some(rule) = configured.filter(|rule| rule.decision == PermissionDecision::Deny)
            {
                return Evaluation {
                    decision: PermissionDecision::Deny,
                    matched: Some(rule.pattern.clone()),
                    protected: false,
                    configured: true,
                };
            }
            let opener = [
                self.repository_grants.iter().rfind(counts),
                self.session_rules.iter().rfind(counts),
                configured,
            ]
            .into_iter()
            .flatten()
            .find(|rule| rule.decision == PermissionDecision::Allow);
            return Evaluation {
                decision: if opener.is_some() {
                    PermissionDecision::Allow
                } else {
                    PermissionDecision::Ask
                },
                matched: Some(
                    opener.map_or_else(|| CONFIG_EDIT_RULE.into(), |rule| rule.pattern.clone()),
                ),
                protected: opener.is_none(),
                configured: opener.is_some(),
            };
        }
        // The rule that decided is a configured one when it is among the
        // rules after the defaults, rather than an answer someone gave.
        let from_rules = matched
            .zip(configured)
            .is_some_and(|(chosen, rule)| std::ptr::eq(chosen, rule));
        Evaluation {
            decision: matched.map_or(unmatched, |rule| rule.decision),
            matched: matched.map(|rule| rule.pattern.clone()),
            protected: false,
            configured: from_rules && configured_at.is_some_and(|index| index >= self.builtin),
        }
    }

    /// Whether a `read` or `edit` target is where Haarness keeps sign-ins,
    /// read from the project folder when it is relative.
    fn names_credential_store(&self, target: &str) -> bool {
        if target.is_empty() || target == "*" {
            return false;
        }
        let expanded = expand_home(target);
        let path = Path::new(expanded.as_ref());
        if path.is_absolute() {
            return is_credential_store_path(path);
        }
        self.workspace
            .as_ref()
            .is_some_and(|workspace| is_credential_store_path(&workspace.join(path)))
    }

    /// The other ways to write a path operation's file, each with whether it
    /// is absolute: the project-relative path of an absolute one inside the
    /// project (also through a link such as macOS's `/tmp` for
    /// `/private/tmp`), or the absolute paths of a relative one and its
    /// plain relative form (`./secrets/key`, `src/../vendor/lib.rs` and
    /// `build/` are `secrets/key`, `vendor/lib.rs` and `build`).
    fn path_spellings(&self, operation: &str) -> Vec<(String, bool)> {
        let Some(workspace) = &self.workspace else {
            return Vec::new();
        };
        let Some((permission, target)) = operation.split_once(':') else {
            return Vec::new();
        };
        // `~/notes.txt` is the file in the home folder, as the tools read it.
        let expanded = expand_home(target);
        let from_home = matches!(expanded, std::borrow::Cow::Owned(_));
        let target = expanded.as_ref();
        if !PATH_PERMISSIONS.contains(&permission)
            || target.is_empty()
            || target == "*"
            || target.starts_with('~')
        {
            return Vec::new();
        }
        let configured = normalize_absolute(workspace);
        let root = crate::paths::canonicalize(workspace).unwrap_or_else(|_| configured.clone());
        let given = Path::new(target);
        let mut spellings = Vec::new();
        if given.is_absolute() {
            let named = normalize_absolute(given);
            if from_home {
                spellings.push((format!("{permission}:{}", named.to_string_lossy()), true));
            }
            let relative = named
                .strip_prefix(&configured)
                .or_else(|_| named.strip_prefix(&root))
                .map(Path::to_path_buf)
                .or_else(|_| {
                    resolve_permission_path(workspace, target)
                        .strip_prefix(&root)
                        .map(Path::to_path_buf)
                });
            if let Ok(relative) = relative {
                let relative = relative.to_string_lossy();
                let relative = if relative.is_empty() { "." } else { &relative };
                spellings.push((format!("{permission}:{relative}"), false));
            }
        } else {
            if let Some(plain) = plain_relative(given) {
                let plain = plain.to_string_lossy();
                let plain = if plain.is_empty() { "." } else { &plain };
                if plain != target {
                    spellings.push((format!("{permission}:{plain}"), false));
                }
            }
            for base in [&configured, &root] {
                let absolute = format!(
                    "{permission}:{}",
                    normalize_absolute(&base.join(given)).to_string_lossy()
                );
                if !spellings.iter().any(|(known, _)| known == &absolute) {
                    spellings.push((absolute, true));
                }
            }
        }
        spellings
    }

    /// Whether a tool is categorically unavailable to this agent and should
    /// therefore be omitted from the model-facing tool schema. Local/session
    /// rules are one ordered ruleset, the agent's own ceiling and the floor
    /// are checked independently, and only a final `*` deny hides the
    /// complete tool.
    /// Scoped denies remain visible because a valid argument can still be
    /// allowed at execution time. Inherited boundaries never hide a tool:
    /// sessions of one agent started from different chats then send one
    /// tool list, which keeps the cached prompt prefix they share.
    #[must_use]
    pub fn hides_tool(&self, tool: &str) -> bool {
        tool_denial(self.rules.iter().chain(&self.session_rules), tool).is_some()
            || tool_denial(self.ceilings.iter(), tool).is_some()
            || tool_denial(self.floor.iter(), tool).is_some()
    }

    /// The rule of an inherited boundary (a chat above this agent) that
    /// denies the whole tool, for a refusal that says why.
    #[must_use]
    pub fn inherited_tool_denial(&self, tool: &str) -> Option<&str> {
        self.inherited
            .iter()
            .find_map(|rules| tool_denial(rules.iter(), tool))
            .map(|rule| rule.pattern.as_str())
    }

    /// Whether every call of a tool is refused: [`hides_tool`](Self::hides_tool)
    /// or an inherited boundary's whole-tool deny.
    #[must_use]
    pub fn disables_tool(&self, tool: &str) -> bool {
        // Following and stopping commands goes with running them.
        if matches!(tool, "bash_output" | "bash_stop") && self.disables_tool("bash") {
            return true;
        }
        self.hides_tool(tool) || self.inherited_tool_denial(tool).is_some()
    }
}

/// The rule that denies every call of `tool` in one ordered ruleset: the
/// last rule naming the tool, when it is a `*` deny.
fn tool_denial<'a>(
    rules: impl DoubleEndedIterator<Item = &'a PermissionRule>,
    tool: &str,
) -> Option<&'a PermissionRule> {
    if let Some(method) = tool.strip_prefix("browser_") {
        return ruleset_disables_operation(rules, "browser", method);
    }
    // Every screen action raises `computer:act:…` (or `computer:each:…`, which a ruleset refusing acts refuses as the
    // plan ceiling does): one that denies them all hides those tools. Looking and the app list stay.
    if let Some(action) = tool.strip_prefix("mac_")
        && matches!(
            action,
            "click" | "type" | "press" | "scroll" | "drag" | "hover"
        )
    {
        return ruleset_disables_operation(rules, "computer", "act");
    }
    ruleset_disables_tool(rules, canonical_tool_permission(tool))
}

/// Whether `rule` covers `operation`, as written or, for a path rule, by the
/// file's other spelling: a relative rule meets the project-relative path and
/// an absolute rule the absolute one. A rule starting with `*` (the built-in
/// secret rules) or `~` matches as written, so it means what it always did;
/// a secret rule also names a file of settings spelled in another case
/// ([`is_secret_rule`]).
/// Whether path permission rules fold letter case by default: macOS volumes
/// are case-insensitive by default, so `.GitHub` opens `.github`.
const FOLD_PATH_CASE: bool = cfg!(target_os = "macos");

fn rule_names(
    rule: &PermissionRule,
    operation: &str,
    spellings: &[(String, bool)],
    real_folders: &std::collections::BTreeMap<String, String>,
    ignore_case: bool,
) -> bool {
    if names_as_written(rule, operation, spellings, real_folders, ignore_case) {
        return true;
    }
    let fold = |spelled: &str| {
        spelled
            .strip_prefix("read:")
            .and_then(fold_env_name)
            .map(|target| format!("read:{target}"))
    };
    if !is_secret_rule(rule) {
        return false;
    }
    let Some(operation) = fold(operation) else {
        return false;
    };
    let spellings: Vec<(String, bool)> = spellings
        .iter()
        .map(|(spelled, absolute)| (fold(spelled).unwrap_or_else(|| spelled.clone()), *absolute))
        .collect();
    names_as_written(rule, &operation, &spellings, real_folders, ignore_case)
}

/// Whether `rule` is one of the built-in `read` rules for secrets
/// ([`SECRET_READ_RULES`]), Haarness's or the same pattern configured: it
/// also names a file of settings spelled in another case, as
/// [`is_secret_path`] reads one, so `Staging.ENV` asks as `staging.env`
/// does and a configured `"*.env": "deny"` refuses it too.
fn is_secret_rule(rule: &PermissionRule) -> bool {
    rule.pattern.strip_prefix("read:").is_some_and(|pattern| {
        SECRET_READ_RULES
            .iter()
            .any(|(secret, _)| *secret == pattern)
    })
}

/// [`rule_names`] with the operation as written.
fn names_as_written(
    rule: &PermissionRule,
    operation: &str,
    spellings: &[(String, bool)],
    real_folders: &std::collections::BTreeMap<String, String>,
    ignore_case: bool,
) -> bool {
    // A digest of one command is compared by equality alone, never matched.
    if is_exact_rule(&rule.pattern) {
        return false;
    }
    if reads_over(rule, &rule.pattern, operation, ignore_case) {
        return true;
    }
    if operation.starts_with(EXTERNAL_DIRECTORY)
        && real_folders
            .get(&rule.pattern)
            .is_some_and(|real| reads_over(rule, real, operation, ignore_case))
    {
        return true;
    }
    if spellings.is_empty() {
        return false;
    }
    let Some((_, target)) = rule.pattern.split_once(':') else {
        return false;
    };
    if target.is_empty() || target.starts_with(['*', '~']) {
        return false;
    }
    let absolute = Path::new(target).is_absolute();
    spellings.iter().any(|(spelled, spelled_absolute)| {
        *spelled_absolute == absolute && reads_over(rule, &rule.pattern, spelled, ignore_case)
    })
}

/// Whether `pattern` (`rule`'s own, or where its folder link leads) covers
/// `value`: see [`rule_covers`]. A deny or ask about file paths also covers
/// what it covered when every backslash in it read as `/` and a folder
/// ask's `/*` as a name like any other, so a rule written with Windows
/// separators (`secrets\*`, `**\*.pem`) keeps refusing or asking for what
/// it did. An allow, saved answers included, reads only the new way, so the
/// new reading never widens one nor lifts a deny.
fn reads_over(rule: &PermissionRule, pattern: &str, value: &str, ignore_case: bool) -> bool {
    let is_path = value
        .split_once(':')
        .is_some_and(|(permission, _)| is_path_permission(permission));
    let fold = ignore_case && is_path;
    rule_covers_case(pattern, value, fold)
        || (rule.decision != PermissionDecision::Allow
            && is_path
            && pattern_match_case(&pattern.replace('\\', "/"), value, fold))
}

const EXTERNAL_DIRECTORY: &str = "external_directory:";

/// Where each configured `external_directory` rule written through a folder
/// link leads, by pattern, resolved once per process: engines are built for
/// every tool call, and following a link each time would wait on a stale
/// network folder every time and follow a link someone swapped since. A
/// configuration reload ([`forget_rule_links`]) resolves them again.
static RULE_LINKS: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashMap<String, Option<String>>>,
> = std::sync::LazyLock::new(Default::default);

/// How many times each pattern was resolved, for the tests.
#[cfg(test)]
static RULE_LINK_LOOKUPS: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashMap<String, usize>>,
> = std::sync::LazyLock::new(Default::default);

/// [`real_folder_rule`] for a configured rule, once per process.
fn configured_real_folder(pattern: &str) -> Option<String> {
    if !pattern.starts_with(EXTERNAL_DIRECTORY) {
        return None;
    }
    if let Some(known) = RULE_LINKS.lock().get(pattern) {
        return known.clone();
    }
    // Resolved without the lock held, so a slow folder holds up no other
    // rule's check.
    let real = real_folder_rule(pattern);
    #[cfg(test)]
    {
        *RULE_LINK_LOOKUPS
            .lock()
            .entry(pattern.to_owned())
            .or_default() += 1;
    }
    RULE_LINKS
        .lock()
        .entry(pattern.to_owned())
        .or_insert(real)
        .clone()
}

/// What [`configured_real_folder`] already found for `pattern`; never looks.
fn resolved_real_folder(pattern: &str) -> Option<String> {
    RULE_LINKS.lock().get(pattern).cloned().flatten()
}

/// Forget where configured rules' links lead, for a configuration reload.
pub fn forget_rule_links() {
    RULE_LINKS.lock().clear();
}

/// An `external_directory` rule written through a folder link, such as
/// macOS's `/tmp` (really `/private/tmp`) or a linked home folder, in the
/// form the asks use: they name the folder a path really reaches. `None`
/// when the rule's folder is not absolute, does not exist or is no link.
/// The folder is the rule's start up to its first wildcard (an escaped `\*`
/// or `\?` is part of a name, see [`path_rule_matches`]), and the folder it
/// leads to is named literally.
fn real_folder_rule(pattern: &str) -> Option<String> {
    let target = pattern.strip_prefix(EXTERNAL_DIRECTORY)?;
    let escapes = !cfg!(windows) && holds_literal_wildcard(target);
    let mut end = None;
    let mut characters = target.char_indices().peekable();
    while let Some((at, character)) = characters.next() {
        match character {
            '\\' if escapes
                && characters
                    .next_if(|(_, next)| matches!(next, '*' | '?'))
                    .is_some() => {}
            '*' | '?' => break,
            '/' | '\\' => end = Some(at),
            _ => {}
        }
    }
    let (folder, rest) = target.split_at(end?);
    let folder = if escapes {
        without_literal_escapes(folder)
    } else {
        folder.to_owned()
    };
    if folder.is_empty() || !Path::new(&folder).is_absolute() {
        return None;
    }
    let real = crate::paths::canonicalize(Path::new(&folder)).ok()?;
    let real = real.to_string_lossy();
    (real != folder).then(|| format!("{EXTERNAL_DIRECTORY}{}{rest}", literal_path(&real)))
}

/// The rule that refuses every `<name>:<method>:…` operation: the last rule naming that permission and method (or the
/// whole permission), when it is a deny of any resource.
fn ruleset_disables_operation<'a>(
    rules: impl DoubleEndedIterator<Item = &'a PermissionRule>,
    name: &str,
    method: &str,
) -> Option<&'a PermissionRule> {
    rules
        .rev()
        .find_map(|rule| {
            let (permission, target) = rule.pattern.split_once(':').unwrap_or((&rule.pattern, "*"));
            if !wildcard_match(permission, name) {
                return None;
            }
            if target == "*" {
                return Some((rule, rule.decision == PermissionDecision::Deny));
            }
            let (operation, resource) = target.split_once(':').unwrap_or((target, "*"));
            wildcard_match(operation, method).then_some((
                rule,
                resource == "*" && rule.decision == PermissionDecision::Deny,
            ))
        })
        .and_then(|(rule, denies)| denies.then_some(rule))
}

fn ruleset_disables_tool<'a>(
    rules: impl DoubleEndedIterator<Item = &'a PermissionRule>,
    tool: &str,
) -> Option<&'a PermissionRule> {
    rules
        .rev()
        .find(|rule| {
            let permission = rule
                .pattern
                .split_once(':')
                .map_or(rule.pattern.as_str(), |(p, _)| p);
            wildcard_match(permission, tool)
        })
        .filter(|rule| {
            let target = rule
                .pattern
                .split_once(':')
                .map_or("*", |(_, target)| target);
            target == "*" && rule.decision == PermissionDecision::Deny
        })
}

fn canonical_tool_permission(tool: &str) -> &str {
    match tool {
        name if name.starts_with("browser_") => "browser",
        name if name.starts_with("mac_") => "computer",
        "todo" => "todowrite",
        "write" | "apply_patch" | "patch" | "multiedit" => "edit",
        "image_generate" | "video_generate" => "media_generate",
        _ => tool,
    }
}

/// `todo` was Haarness's original write-tool spelling; `todowrite` is the
/// current Claude-compatible spelling. They are one authority boundary, so a
/// policy written with either name must govern calls made through either
/// alias. Normalize both rules and evaluated operations to prevent an alias
/// from bypassing a deny/ask decision. Upstream OpenCode names the MCP
/// resource tools `opencode_list_mcp_resources` and
/// `opencode_read_mcp_resource`, with the same patterns, and Haarness reads
/// OpenCode's configuration files: a rule under those names governs
/// `mcp_resource_list` and `mcp_resource_read`. `cloud_workspace` was called
/// `cloud_agent_session` while Cloud workspaces were called sessions, and a
/// rule saved under that name still governs it.
fn normalize_operation_alias(value: &str) -> std::borrow::Cow<'_, str> {
    for (alias, canonical) in [
        ("todo:", "todowrite:"),
        ("write:", "edit:"),
        ("apply_patch:", "edit:"),
        ("patch:", "edit:"),
        ("multiedit:", "edit:"),
        ("opencode_list_mcp_resources:", "mcp_resource_list:"),
        ("opencode_read_mcp_resource:", "mcp_resource_read:"),
        ("cloud_agent_session:", "cloud_workspace:"),
    ] {
        if let Some(suffix) = value.strip_prefix(alias) {
            return std::borrow::Cow::Owned(format!("{canonical}{suffix}"));
        }
    }
    std::borrow::Cow::Borrowed(value)
}

fn normalize_rule_aliases(mut rule: PermissionRule) -> PermissionRule {
    if let Some((permission, target)) = rule.pattern.split_once(':')
        && let Some(home) = home_folder()
    {
        let home = home.to_string_lossy();
        // A path rule names the home folder itself, whatever its name holds.
        let home = if is_path_permission(permission) {
            literal_path(&home)
        } else {
            home.into_owned()
        };
        let expanded = if let Some(suffix) = target.strip_prefix("~/") {
            Some(format!("{home}/{suffix}"))
        } else if target == "~" {
            Some(home)
        } else {
            target
                .strip_prefix("$HOME")
                .map(|suffix| format!("{home}{suffix}"))
        };
        if let Some(target) = expanded {
            rule.pattern = format!("{permission}:{target}");
        }
    }
    if let std::borrow::Cow::Owned(pattern) = normalize_operation_alias(&rule.pattern) {
        rule.pattern = pattern;
    }
    rule
}

/// Site approvals in the user's own Chrome carry this prefix. Their patterns
/// name the chat (`browser_site:chrome-browsing:<thread>:<origin>`), so an
/// "Allow in this chat" answer never reaches another chat.
pub const EXPLICIT_GRANT_PREFIX: &str = "browser_site:chrome-";

/// Computer use approvals are explicit too, and their patterns name the chat
/// (`computer:act:<thread>:<bundle id>`), so "Allow in this chat" stays in it.
pub const COMPUTER_GRANT_PREFIX: &str = "computer:";

/// Whether a person already answered this explicit operation with an
/// "always" in this server's session. Configured rules never count: a `*` or
/// `browser_site:*` allow, project rules and custom agents can only deny it.
#[must_use]
pub fn explicit_granted(grants: &[PermissionRule], operation: &str) -> bool {
    grants
        .iter()
        .rev()
        .find(|rule| {
            (rule.pattern.starts_with(EXPLICIT_GRANT_PREFIX)
                || rule.pattern.starts_with(COMPUTER_GRANT_PREFIX))
                && rule.pattern == operation
        })
        .is_some_and(|rule| rule.decision == PermissionDecision::Allow)
}

/// An explicit operation's decision: a configured or ceiling deny (or a
/// tool's deny constraint) refuses it, an answered grant allows it, and
/// anything else asks a person.
#[must_use]
pub fn explicit_decision(
    configured: PermissionDecision,
    constraint: Option<PermissionDecision>,
    granted: bool,
) -> PermissionDecision {
    if configured == PermissionDecision::Deny || constraint == Some(PermissionDecision::Deny) {
        PermissionDecision::Deny
    } else if granted {
        PermissionDecision::Allow
    } else {
        PermissionDecision::Ask
    }
}

fn rule(pattern: &str, decision: PermissionDecision) -> PermissionRule {
    PermissionRule {
        pattern: pattern.into(),
        decision,
    }
}

/// The folder a leading `~` names, for tool paths and rules alike, as shell
/// readings take it: `HOME`, else `USERPROFILE`.
fn home_folder() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(home) = TEST_HOME.with(|home| home.borrow().clone()) {
        return Some(home);
    }
    haarness_protocol::home_dir()
}

#[cfg(test)]
thread_local! {
    /// The home folder a test gives its own thread ([`TestHome`]), so a test
    /// can put a project inside a home folder without changing the
    /// environment every test shares.
    static TEST_HOME: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// While it lives, `~` on this thread names `home`.
#[cfg(test)]
pub(crate) struct TestHome;

#[cfg(test)]
impl TestHome {
    pub(crate) fn set(home: &Path) -> Self {
        TEST_HOME.with(|test| *test.borrow_mut() = Some(home.to_path_buf()));
        Self
    }
}

#[cfg(test)]
impl Drop for TestHome {
    fn drop(&mut self) {
        TEST_HOME.with(|test| *test.borrow_mut() = None);
    }
}

/// A tool path with a leading `~` read as a shell reads it: `~` alone and
/// `~/…` (and `~\…` on Windows) are in the home folder. `~name/…` and a `~`
/// anywhere else stay as written, so a project folder named `~` is written
/// `./~`. Without a home folder the path stays as written. On Windows a Git
/// Bash, Cygwin or WSL drive path and a path in double quotes are read as the
/// drive path they name ([`crate::paths::windows_spelling`]).
#[must_use]
pub fn expand_home(value: &str) -> std::borrow::Cow<'_, str> {
    if let Some(spelled) = crate::paths::windows_spelling(value) {
        return std::borrow::Cow::Owned(home_expanded(&spelled).into_owned());
    }
    home_expanded(value)
}

fn home_expanded(value: &str) -> std::borrow::Cow<'_, str> {
    let rest = if value == "~" {
        Some("")
    } else {
        value
            .strip_prefix("~/")
            .or_else(|| value.strip_prefix("~\\").filter(|_| cfg!(windows)))
    };
    match (rest, home_folder().filter(|home| home.is_absolute())) {
        (Some(""), Some(home)) => std::borrow::Cow::Owned(home.to_string_lossy().into_owned()),
        (Some(rest), Some(home)) => {
            std::borrow::Cow::Owned(home.join(rest).to_string_lossy().into_owned())
        }
        _ => std::borrow::Cow::Borrowed(value),
    }
}

/// Resolve a model-supplied tool path the same way for permission checks and
/// tool execution. Existing paths (including symlinks) are canonicalized;
/// for a new path the nearest existing ancestor is canonicalized and the
/// missing suffix is appended. This is deliberately filesystem-aware so an
/// in-workspace symlink cannot disguise an external target from the
/// `external_directory` gate.
#[must_use]
pub fn resolve_permission_path(workspace: &Path, value: &str) -> PathBuf {
    resolve_joined(&joined_path(workspace, value))
}

/// What a read of `value` opens when no file has that name but one file in
/// the same folder does once each no-break space (U+00A0, U+202F) in either
/// name reads as a plain space. macOS puts U+202F before the AM or PM in the
/// names it gives screenshots and recordings, where a typed name has an
/// ordinary space. It is `value` as written with that file's name as its
/// last part, so rules meet it in the same form, and `None` when `value`
/// names something that is there, or its folder holds no such file, more
/// than one, or only a folder of that name. Reads only: a write names the
/// file it makes.
#[must_use]
pub fn no_break_space_twin(workspace: &Path, value: &str) -> Option<String> {
    // Past this many entries a folder is not looked through, and the read
    // fails as it would have.
    twin_among(workspace, value, 50_000)
}

/// The project path a model meant by a path it wrote from the project's
/// folder as if that were the disk's root: `/tests/test_app.py` (or on
/// Windows `\tests\test_app.py`, which Windows reads as `C:\tests\…`) for
/// `<project>/tests/test_app.py`. Small local models write the project's
/// files that way, and every call fails with "does not exist". It is the
/// rest of the path, relative to the project, when nothing is at the path
/// as written, the disk's root holds nothing of its first name (so `/tmp/…`
/// or `/Users/…` stay as written), and the project holds the path
/// (`existing`), or for a file still to be made, the folder it goes in.
/// `None` otherwise: a path that names something, a network or drive path,
/// one that climbs out with `..`, or just the root.
#[must_use]
pub fn project_rooted_twin(workspace: &Path, value: &str, existing: bool) -> Option<String> {
    let separators: &[char] = if cfg!(windows) { &['/', '\\'] } else { &['/'] };
    let rest = value.strip_prefix(separators)?;
    // `//server/share`, `\\?\C:\…`, and `/c/Users/…` (Git Bash's `C:\Users`).
    if rest.is_empty() || rest.starts_with(separators) || expand_home(value) != value {
        return None;
    }
    let relative = plain_relative(Path::new(rest))
        .filter(|relative| relative.components().next().is_some())?;
    let written = joined_path(workspace, value);
    if std::fs::symlink_metadata(&written).is_ok() {
        return None;
    }
    let first = relative.components().next()?;
    let disk_root: PathBuf = written
        .components()
        .take_while(|component| matches!(component, Component::Prefix(_) | Component::RootDir))
        .collect();
    if std::fs::symlink_metadata(disk_root.join(first)).is_ok() {
        return None;
    }
    let root =
        crate::paths::canonicalize(workspace).unwrap_or_else(|_| normalize_absolute(workspace));
    let inside = root.join(&relative);
    let held = if existing {
        std::fs::symlink_metadata(&inside).is_ok()
    } else {
        inside.parent().is_some_and(Path::is_dir)
    };
    held.then(|| {
        let relative = relative.to_string_lossy();
        if cfg!(windows) {
            relative.replace('\\', "/")
        } else {
            relative.into_owned()
        }
    })
}

fn twin_among(workspace: &Path, value: &str, max_entries: usize) -> Option<String> {
    let plain = |name: &str| name.replace(['\u{a0}', '\u{202f}'], " ");
    let name = value.rsplit(['/', std::path::MAIN_SEPARATOR]).next()?;
    if name.is_empty() || !name.contains([' ', '\u{a0}', '\u{202f}']) {
        return None;
    }
    let joined = resolve_permission_path(workspace, value);
    if std::fs::symlink_metadata(&joined).is_ok() {
        return None;
    }
    let folder = joined.parent()?;
    let wanted = plain(name);
    let mut entries = 0;
    let mut twins = Vec::new();
    for entry in std::fs::read_dir(folder).ok()? {
        entries += 1;
        if entries > max_entries {
            return None;
        }
        let Some(entry) = entry
            .ok()
            .and_then(|entry| entry.file_name().into_string().ok())
        else {
            continue;
        };
        if entry != name && plain(&entry) == wanted {
            twins.push(entry);
        }
    }
    let [twin] = twins.as_slice() else {
        return None;
    };
    if !folder.join(twin).is_file() {
        return None;
    }
    Some(format!("{}{twin}", &value[..value.len() - name.len()]))
}

/// Resolve a path a tool removes rather than writes through: a deleted
/// file, or the old name of a move. The entry itself goes, not what a link
/// there leads to, so only the folder holding it is followed and the last
/// part stays as named.
#[must_use]
pub fn resolve_permission_entry(workspace: &Path, value: &str) -> PathBuf {
    let joined = joined_path(workspace, value);
    match (joined.parent(), joined.file_name()) {
        (Some(parent), Some(name)) => resolve_joined(parent).join(name),
        _ => resolve_joined(&joined),
    }
}

/// `value` on the canonical workspace, with `.` and `..` folded and a
/// leading `~` read as the home folder ([`expand_home`]).
fn joined_path(workspace: &Path, value: &str) -> PathBuf {
    let workspace =
        crate::paths::canonicalize(workspace).unwrap_or_else(|_| normalize_absolute(workspace));
    let value = expand_home(value);
    let requested = Path::new(value.as_ref());
    normalize_absolute(&if requested.is_absolute() {
        requested.to_path_buf()
    } else {
        workspace.join(requested)
    })
}

fn resolve_joined(joined: &Path) -> PathBuf {
    if let Ok(path) = crate::paths::canonicalize(joined) {
        return path;
    }

    let mut ancestor = joined;
    let mut suffix = Vec::new();
    while !ancestor.exists() {
        let Some(name) = ancestor.file_name() else {
            return joined.to_path_buf();
        };
        suffix.push(name.to_os_string());
        let Some(parent) = ancestor.parent() else {
            return joined.to_path_buf();
        };
        ancestor = parent;
    }
    let mut resolved =
        crate::paths::canonicalize(ancestor).unwrap_or_else(|_| normalize_absolute(ancestor));
    for component in suffix.into_iter().rev() {
        resolved.push(component);
    }
    resolved
}

/// Whether `value`, read as written (`.` and `..` folded, links not
/// followed), names a path inside `workspace`. A link inside that leads out
/// still names a path inside.
pub(crate) fn names_inside(workspace: &Path, value: &str) -> bool {
    let configured = normalize_absolute(workspace);
    let root = crate::paths::canonicalize(workspace).unwrap_or_else(|_| configured.clone());
    let value = expand_home(value);
    let given = Path::new(value.as_ref());
    if given.is_absolute() {
        let named = normalize_absolute(given);
        named.starts_with(&root) || named.starts_with(&configured)
    } else {
        normalize_absolute(&root.join(given)).starts_with(&root)
    }
}

/// A relative path with `.`, `..` and trailing separators taken lexically,
/// or `None` when it climbs out of the folder it is relative to.
fn plain_relative(path: &Path) -> Option<PathBuf> {
    let mut plain = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !plain.pop() {
                    return None;
                }
            }
            Component::Normal(value) => plain.push(value),
            Component::Prefix(_) | Component::RootDir => return None,
        }
    }
    Some(plain)
}

fn normalize_absolute(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                let _ = normalized.pop();
            }
            Component::Normal(value) => normalized.push(value),
        }
    }
    normalized
}

/// Write-denying boundary for the plan agent: only plan files may change.
#[must_use]
pub fn plan_ceiling() -> Vec<PermissionRule> {
    vec![
        // Trusted extension tools may perform arbitrary effects; never expose
        // them as a way around the planning agent's write ceiling.
        rule("ext__*:*", PermissionDecision::Deny),
        rule("browser:*", PermissionDecision::Deny),
        rule("browser:tabs_list:*", PermissionDecision::Allow),
        rule("browser:frames:*", PermissionDecision::Allow),
        rule("browser:snapshot:*", PermissionDecision::Allow),
        rule("browser:find:*", PermissionDecision::Allow),
        rule("browser:screenshot:*", PermissionDecision::Allow),
        // Looking at one app asks nothing and stays open to the plan agent;
        // acting, launching and the whole-screen look do not.
        rule("computer:act:*", PermissionDecision::Deny),
        rule("computer:each:*", PermissionDecision::Deny),
        rule("computer:launch:*", PermissionDecision::Deny),
        rule("computer:screen:*", PermissionDecision::Deny),
        rule("write:*", PermissionDecision::Deny),
        rule("edit:*", PermissionDecision::Deny),
        rule("apply_patch:*", PermissionDecision::Deny),
        rule("write:**/.haarness/plans/**", PermissionDecision::Allow),
        rule("write:.haarness/plans/**", PermissionDecision::Allow),
        rule("edit:**/.haarness/plans/**", PermissionDecision::Allow),
        rule("edit:.haarness/plans/**", PermissionDecision::Allow),
        rule(
            "apply_patch:**/.haarness/plans/**",
            PermissionDecision::Allow,
        ),
        rule("apply_patch:.haarness/plans/**", PermissionDecision::Allow),
        rule("media_generate:*", PermissionDecision::Deny),
        rule("cloud_agent_manage:*", PermissionDecision::Deny),
        rule("cloud_agent_manage:list:*", PermissionDecision::Allow),
        rule("cloud_agent_manage:get:*", PermissionDecision::Allow),
        rule("cloud_agent_manage:models:*", PermissionDecision::Allow),
        rule(
            "cloud_agent_manage:ssh_public_key:*",
            PermissionDecision::Allow,
        ),
        rule("cloud_schedule:*", PermissionDecision::Deny),
        rule("cloud_schedule:list:*", PermissionDecision::Allow),
        rule("cloud_schedule:get:*", PermissionDecision::Allow),
        rule("cloud_schedule:history:*", PermissionDecision::Allow),
        rule("cloud_chat:*", PermissionDecision::Deny),
        rule("cloud_chat:list:*", PermissionDecision::Allow),
        rule("cloud_chat:get:*", PermissionDecision::Allow),
        rule("cloud_chat:messages:*", PermissionDecision::Allow),
        rule("cloud_chat:wait:*", PermissionDecision::Allow),
        rule("cloud_workspace:*", PermissionDecision::Deny),
        rule("cloud_workspace:list:*", PermissionDecision::Allow),
        rule("cloud_workspace:get:*", PermissionDecision::Allow),
        rule(
            "cloud_workspace:ssh_public_key:*",
            PermissionDecision::Allow,
        ),
        rule("cloud_workspace:messages:*", PermissionDecision::Allow),
        rule("cloud_workspace:wait:*", PermissionDecision::Allow),
    ]
}

/// Wildcard matching: `*` matches anything including `/`
/// (so `**` needs no special case), `?` matches one character, matches are
/// anchored, backslashes normalize to `/`, and a pattern ending in `" *"`
/// also matches the bare form without arguments — the rule that makes
/// `bash:git status *` cover both `git status` and `git status --short`.
pub fn wildcard_match(pattern: &str, value: &str) -> bool {
    pattern_match(&pattern.replace('\\', "/"), value)
}

/// Whether the rule `pattern` covers `operation`: as [`path_rule_matches`]
/// reads it for an operation on a file path (`read`, `edit` and its aliases,
/// `list`, `external_directory`), as [`wildcard_match`] does for any other.
#[must_use]
pub fn rule_covers(pattern: &str, operation: &str) -> bool {
    rule_covers_case(pattern, operation, false)
}

fn rule_covers_case(pattern: &str, operation: &str, ignore_case: bool) -> bool {
    let path = operation
        .split_once(':')
        .is_some_and(|(permission, _)| is_path_permission(permission));
    if !path {
        return wildcard_match(pattern, operation);
    }
    // An outside-folder ask about all a folder holds ends in `/*`: any name
    // there, which only a rule's `*` covers, not `?` nor a file called `*`.
    match operation.strip_suffix('*') {
        Some(folder)
            if !cfg!(windows)
                && operation.starts_with(EXTERNAL_DIRECTORY)
                && folder.ends_with('/') =>
        {
            path_rule_matches_case(pattern, &format!("{folder}{}", bash::ANY_NAME), ignore_case)
        }
        _ => path_rule_matches_case(pattern, operation, ignore_case),
    }
}

/// Whether rules for `permission` name file paths: `read`, `list`,
/// `external_directory`, and `edit` under each of its names (see
/// [`normalize_operation_alias`]).
fn is_path_permission(permission: &str) -> bool {
    matches!(
        permission,
        "read"
            | "list"
            | "external_directory"
            | "edit"
            | "write"
            | "apply_patch"
            | "patch"
            | "multiedit"
    )
}

#[cfg(test)]
#[must_use]
pub fn path_rule_matches(pattern: &str, value: &str) -> bool {
    path_rule_matches_case(pattern, value, false)
}

fn path_rule_matches_case(pattern: &str, value: &str, ignore_case: bool) -> bool {
    if cfg!(windows) || !holds_literal_wildcard(pattern) {
        return pattern_match_case(&pattern.replace('\\', "/"), value, ignore_case);
    }
    pattern_match_case(pattern, value, ignore_case)
}

/// `path` as a path rule names it alone (see [`path_rule_matches`]): outside
/// Windows each `*` and `?` in it escaped with `\`. On Windows it is `path` as
/// written: no name there holds either, and `\` separates folders.
#[must_use]
pub fn literal_path(path: &str) -> String {
    if cfg!(windows) {
        return path.to_owned();
    }
    let mut literal = String::with_capacity(path.len());
    for character in path.chars() {
        if matches!(character, '*' | '?') {
            literal.push('\\');
        }
        literal.push(character);
    }
    literal
}

/// `pattern` with each `\*` and `\?` read as the character it names, as a
/// path a rule names is shown or looked up on disk.
fn without_literal_escapes(pattern: &str) -> String {
    pattern.replace("\\*", "*").replace("\\?", "?")
}

/// Whether a path rule's `pattern` names a literal `*` or `?`.
fn holds_literal_wildcard(pattern: &str) -> bool {
    pattern.contains("\\*") || pattern.contains("\\?")
}

/// Match `value` against `pattern`, compiled once: a backslash in `pattern`
/// is only ever there for [`path_rule_matches`], before a `*` or `?` it
/// names, and `/` before anything else. [`wildcard_match`] passes patterns
/// without backslashes, so the two never share a cached pattern.
fn pattern_match(pattern: &str, value: &str) -> bool {
    pattern_match_case(pattern, value, false)
}

fn pattern_match_case(pattern: &str, value: &str, ignore_case: bool) -> bool {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<(bool, String), regex::Regex>>> = OnceLock::new();

    let value = value.replace('\\', "/");
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    {
        let cache = cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(compiled) = cache.get(&(ignore_case, pattern.to_owned())) {
            return compiled.is_match(&value);
        }
    }
    let mut escaped = String::with_capacity(pattern.len() + 8);
    let mut characters = pattern.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '\\' => match characters.next_if(|next| matches!(next, '*' | '?')) {
                Some(named) => {
                    escaped.push('\\');
                    escaped.push(named);
                }
                None => escaped.push('/'),
            },
            '*' => escaped.push_str(".*"),
            // One character, but not a glob's any name (see
            // `bash::BashAnalysis::globbed`), which only `*` matches.
            '?' => {
                escaped.push_str("[^");
                escaped.push(bash::ANY_NAME);
                escaped.push(']');
            }
            '.' | '+' | '^' | '$' | '{' | '}' | '(' | ')' | '|' | '[' | ']' => {
                escaped.push('\\');
                escaped.push(character);
            }
            other => escaped.push(other),
        }
    }
    if let Some(stripped) = escaped.strip_suffix(" .*") {
        escaped = format!("{stripped}( .*)?");
    }
    let Ok(compiled) = regex::RegexBuilder::new(&format!("^{escaped}$"))
        .dot_matches_new_line(true)
        .case_insensitive(ignore_case)
        .build()
    else {
        return false;
    };
    let matched = compiled.is_match(&value);
    let mut cache = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if cache.len() > 512 {
        cache.clear();
    }
    cache.insert((ignore_case, pattern.to_owned()), compiled);
    matched
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_matching_rule_wins() {
        let engine = PermissionEngine::new(vec![
            rule("*", PermissionDecision::Allow),
            rule("read:**/.env", PermissionDecision::Ask),
            rule("read:fixture/.env", PermissionDecision::Deny),
        ]);
        assert_eq!(
            engine.evaluate("read:fixture/.env"),
            PermissionDecision::Deny
        );
        assert_eq!(engine.evaluate("read:other/.env"), PermissionDecision::Ask);
        assert_eq!(engine.evaluate("grep:src"), PermissionDecision::Allow);
    }

    #[test]
    fn ordinary_tool_defaults_never_prompt_for_bash_or_edits() {
        let engine = PermissionEngine::build_defaults();
        assert_eq!(
            engine.evaluate("bash:git status --short"),
            PermissionDecision::Allow
        );
        assert_eq!(engine.evaluate("bash:rm -rf /"), PermissionDecision::Allow);
        assert_eq!(
            engine.evaluate("edit:src/main.rs"),
            PermissionDecision::Allow
        );
        assert_eq!(
            engine.evaluate("write:src/main.rs"),
            PermissionDecision::Allow
        );
        assert_eq!(
            engine.evaluate("webfetch:https://example.com"),
            PermissionDecision::Allow
        );
    }

    #[test]
    fn defaults_still_protect_secrets_and_external_paths() {
        let engine = PermissionEngine::build_defaults();
        assert_eq!(engine.evaluate("read:.env"), PermissionDecision::Ask);
        for path in [
            "service.env",
            "app/service.env.production",
            "/project/.env.local",
        ] {
            assert_eq!(
                engine.evaluate(&format!("read:{path}")),
                PermissionDecision::Ask
            );
        }
        assert_eq!(
            engine.evaluate("read:app/service.env.example"),
            PermissionDecision::Allow
        );
        assert_eq!(
            engine.evaluate("read:app/.env.production"),
            PermissionDecision::Ask
        );
        assert_eq!(
            engine.evaluate("read:app/.env.example"),
            PermissionDecision::Allow
        );
        // So are the other templates of the settings.
        for path in [".env.sample", "app/.env.template", "/project/.env.dist"] {
            assert_eq!(
                engine.evaluate(&format!("read:{path}")),
                PermissionDecision::Allow,
                "{path}"
            );
        }
        // Packages ship `.env` fixtures: a file inside a node_modules folder
        // is read without asking, at any depth; look-alike folders still ask.
        for path in [
            "node_modules/bottleneck/.env",
            "node_modules/.env",
            "node_modules/a/node_modules/b/.env.local",
            "packages/app/node_modules/pkg/test/.env.production",
            "/project/node_modules/pkg/.env",
        ] {
            assert_eq!(
                engine.evaluate(&format!("read:{path}")),
                PermissionDecision::Allow,
                "{path}"
            );
        }
        for path in [
            "mynode_modules/.env",
            "node_modules.bak/.env",
            "src/node_modules_x/.env",
            "/project/mynode_modules/.env",
        ] {
            assert_eq!(
                engine.evaluate(&format!("read:{path}")),
                PermissionDecision::Ask,
                "{path}"
            );
        }
        // Configured rules come later and still cover them.
        let mut configured = PermissionEngine::build_defaults();
        configured.add_rule(rule("read:*.env", PermissionDecision::Deny));
        assert_eq!(
            configured.evaluate("read:node_modules/bottleneck/.env"),
            PermissionDecision::Deny
        );
        // A file of settings asks in any case (on a disk that ignores case,
        // `.ENV` is `.env`), and a configured rule of the same pattern covers
        // it too. Other names are read as written: a source file, a
        // template, a package's fixture. An answer for the file as it is
        // spelled still opens it.
        for path in [".ENV", "/project/deploy/Staging.ENV", "web/.Env"] {
            for (engine, decision) in [
                (&engine, PermissionDecision::Ask),
                (&configured, PermissionDecision::Deny),
            ] {
                assert_eq!(engine.evaluate(&format!("read:{path}")), decision, "{path}");
            }
        }
        for path in [".ENV.LOCAL", "/project/web/.Env.Staging"] {
            assert_eq!(
                engine.evaluate(&format!("read:{path}")),
                PermissionDecision::Ask,
                "{path}"
            );
        }
        for path in [
            "/project/src/Theme.Env.ts",
            "lib/Settings.Env.cs",
            "web/Prod.Env.Local",
            "/project/.ENV.SAMPLE",
            "node_modules/lib/.ENV",
            "node_modules/lib/.ENV.LOCAL",
        ] {
            assert_eq!(
                engine.evaluate(&format!("read:{path}")),
                PermissionDecision::Allow,
                "{path}"
            );
        }
        let mut answered = PermissionEngine::build_defaults();
        answered.approve_always("read:/project/deploy/Staging.ENV");
        assert_eq!(
            answered.evaluate("read:/project/deploy/Staging.ENV"),
            PermissionDecision::Allow
        );
        assert_eq!(
            answered.evaluate("read:/project/deploy/staging.env"),
            PermissionDecision::Ask
        );
        assert_eq!(
            engine.evaluate("external_directory:/tmp/*"),
            PermissionDecision::Ask
        );
        assert_eq!(engine.evaluate("doom_loop:*"), PermissionDecision::Ask);
        assert_eq!(
            engine.evaluate("agent_switch:build"),
            PermissionDecision::Ask
        );
        assert_eq!(
            engine.evaluate("media_generate:image:generate"),
            PermissionDecision::Ask
        );
    }

    #[test]
    fn secret_paths_are_exactly_the_built_in_read_asks() {
        let engine = PermissionEngine::build_defaults();
        for path in [
            ".env",
            "prod.env",
            "app.env.local",
            "conf.env.d/notes.txt",
            "/project/.env.production",
            "c.env.example",
            ".env.sample",
            ".env.template",
            ".env.dist",
            ".env.sample.local",
            "d.txt",
            "README.md",
            ".env/bin/activate",
            ".env/node_modules",
            "node_modules/pkg/.env",
            "/project/a/node_modules/pkg/.env.local",
            "mynode_modules/.env",
            // In other cases.
            ".ENV",
            ".Env",
            "deploy/Staging.ENV",
            ".ENV.LOCAL",
            ".ENV.SAMPLE",
            "web/Prod.Env.Local",
            "/Srv/Site/.env.STAGING",
            "src/Theme.Env.ts",
            "CONF.ENV.SAMPLE",
            ".env.Template",
            "Vendor/Node_Modules/lib/.Env",
            "Notes.TXT",
        ] {
            assert_eq!(
                is_secret_path(Path::new(path)),
                engine.evaluate(&format!("read:{path}")) == PermissionDecision::Ask,
                "{path}"
            );
        }
        // A file of settings counts in any case; a name that may be no file
        // counts only as written.
        for path in [
            ".ENV",
            ".Env",
            "deploy/Staging.ENV",
            ".ENV.LOCAL",
            "web/.Env.Staging",
            "/Srv/Site/.env.STAGING",
            "Vendor/Node_Modules/lib/.Env",
        ] {
            assert!(is_secret_path(Path::new(path)), "{path}");
        }
        for path in [
            "web/Prod.Env.Local",
            "src/Theme.Env.ts",
            "CONF.ENV.SAMPLE",
            ".ENV.SAMPLE",
            "node_modules/lib/.ENV",
            "Notes.TXT",
        ] {
            assert!(!is_secret_path(Path::new(path)), "{path}");
        }
        assert!(is_secret_name(Path::new("conf/.env")));
        for name in [".ENV", "deploy/Staging.ENV", ".Config.Env", "cfg.Env"] {
            assert!(!is_secret_name(Path::new(name)), "{name}");
        }
        // `..` is resolved first, so a path that only passes through
        // node_modules is judged by the file it reaches.
        for path in [
            "node_modules/../.env",
            "node_modules/pkg/../../.env",
            "/project/node_modules/x/../../.env",
        ] {
            assert!(is_secret_path(Path::new(path)), "{path}");
        }
        assert!(!is_secret_path(Path::new("conf.env.d/../src/main.rs")));
    }

    #[test]
    fn cloud_plan_reads_cannot_escalate_to_remote_execution() {
        let mut engine = PermissionEngine::plan_defaults();
        engine.approve_always("cloud_workspace:*");
        engine.add_rule(rule("cloud_agent_manage:*", PermissionDecision::Allow));
        for action in ["list", "get", "messages", "wait"] {
            assert_eq!(
                engine.evaluate(&format!("cloud_workspace:{action}:workspace-id")),
                PermissionDecision::Allow
            );
        }
        for action in [
            "create", "start", "ask", "stop", "abort", "rename", "delete",
        ] {
            assert_eq!(
                engine.evaluate(&format!("cloud_workspace:{action}:workspace-id")),
                PermissionDecision::Deny
            );
        }
        for action in ["list", "get", "ssh_public_key", "models"] {
            assert_eq!(
                engine.evaluate(&format!("cloud_agent_manage:{action}:agent-id")),
                PermissionDecision::Allow
            );
        }
        for action in ["create", "update", "delete"] {
            assert_eq!(
                engine.evaluate(&format!("cloud_agent_manage:{action}:agent-id")),
                PermissionDecision::Deny
            );
        }
        for (tool, reads, writes) in [
            (
                "cloud_chat",
                vec!["list", "get", "messages", "wait"],
                vec!["create", "rename", "archive", "ask", "abort"],
            ),
            (
                "cloud_schedule",
                vec!["list", "get", "history"],
                vec!["create", "update", "pause", "resume", "run", "delete"],
            ),
        ] {
            engine.approve_always(format!("{tool}:*"));
            for action in reads {
                assert_eq!(
                    engine.evaluate(&format!("{tool}:{action}:id")),
                    PermissionDecision::Allow
                );
            }
            for action in writes {
                assert_eq!(
                    engine.evaluate(&format!("{tool}:{action}:id")),
                    PermissionDecision::Deny
                );
            }
        }
        let mut build = PermissionEngine::build_defaults();
        build.add_rule(rule("cloud_workspace:*", PermissionDecision::Deny));
        assert_eq!(
            build.evaluate("cloud_workspace:ask:workspace-id"),
            PermissionDecision::Deny
        );
        // A rule saved under the tool's former name still governs it.
        let legacy = PermissionEngine::new(vec![
            rule("*", PermissionDecision::Allow),
            rule("cloud_agent_session:delete:*", PermissionDecision::Deny),
        ]);
        assert_eq!(
            legacy.evaluate("cloud_workspace:delete:workspace-id"),
            PermissionDecision::Deny
        );
    }

    #[test]
    fn plan_ceiling_denies_writes_and_cannot_be_reopened() {
        let mut engine = PermissionEngine::plan_defaults();
        // Even an explicit user allow cannot pierce the ceiling.
        engine.add_rule(rule("write:*", PermissionDecision::Allow));
        engine.approve_always("edit:src/main.rs");
        assert_eq!(
            engine.evaluate("write:src/main.rs"),
            PermissionDecision::Deny
        );
        assert_eq!(
            engine.evaluate("edit:src/main.rs"),
            PermissionDecision::Deny
        );
        assert_eq!(
            engine.evaluate("write:.haarness/plans/next.md"),
            PermissionDecision::Allow
        );
        assert_eq!(engine.evaluate("bash:ls"), PermissionDecision::Allow);
        assert_eq!(
            engine.evaluate("media_generate:image:generate"),
            PermissionDecision::Deny
        );
    }

    #[test]
    fn a_ceiling_holds_whatever_boundary_comes_after_it() {
        // The plan agent running below a build chat: the parent's boundary
        // ends with its `*` allow, which must not reopen the plan ceiling.
        let mut child = PermissionEngine::plan_defaults();
        child.add_inherited_ceiling(PermissionEngine::build_defaults().boundary());
        assert_eq!(child.evaluate("edit:src/main.rs"), PermissionDecision::Deny);
        assert!(child.disables_tool("media_generate"));
        // A workflow under it inherits both boundaries, nearest first.
        let mut workflow = PermissionEngine::build_defaults();
        workflow.add_inherited_ceiling(child.boundary());
        workflow.add_inherited_ceiling(PermissionEngine::build_defaults().boundary());
        assert_eq!(
            workflow.evaluate("write:src/main.rs"),
            PermissionDecision::Deny
        );
        assert_eq!(
            workflow.evaluate("write:.haarness/plans/next.md"),
            PermissionDecision::Allow
        );
        assert_eq!(workflow.evaluate("bash:ls"), PermissionDecision::Allow);
    }

    /// The defaults, the person's `global` rules held as the floor, then a
    /// project's `project` rules, as the runtime puts them together.
    fn layered(
        global: &[(&str, PermissionDecision)],
        project: &[(&str, PermissionDecision)],
    ) -> PermissionEngine {
        let global: Vec<PermissionRule> = global
            .iter()
            .map(|(pattern, decision)| rule(pattern, *decision))
            .collect();
        let mut engine = PermissionEngine::build_defaults();
        engine.set_floor(global.iter().cloned());
        for rule in global {
            engine.add_rule(rule);
        }
        for (pattern, decision) in project {
            engine.add_rule(rule(pattern, *decision));
        }
        engine
    }

    #[test]
    fn a_project_rule_never_reopens_a_deny_of_the_persons_rules() {
        use PermissionDecision::{Allow, Ask, Deny};
        let engine = layered(
            &[
                ("bash:rm *", Deny),
                ("bash:git push *", Ask),
                ("read:*.pem", Deny),
            ],
            &[
                ("*", Allow),
                ("bash:*", Allow),
                ("bash:rm -rf build", Allow),
                ("read:*", Allow),
            ],
        );
        let refused = engine.evaluate_detailed("bash:rm -rf build");
        assert_eq!(refused.decision, Deny);
        assert_eq!(refused.matched.as_deref(), Some("bash:rm *"));
        assert!(refused.configured);
        assert_eq!(engine.evaluate("read:certs/server.pem"), Deny);
        // Its asks are not held: the project's allow answers them.
        assert_eq!(engine.evaluate("bash:git push origin"), Allow);
        assert_eq!(engine.evaluate("bash:ls"), Allow);
        // Nor does an answer or a repository grant reopen it.
        let mut answered = engine.clone();
        answered.approve_always("bash:rm *");
        answered.add_repository_grant(rule("bash:rm -rf build", Allow));
        assert_eq!(answered.evaluate("bash:rm -rf build"), Deny);
        // Nor a reading of it inside another command.
        assert_eq!(
            engine
                .evaluate_reading("bash:rm -rf build", &|rule| rule == "bash:*" || rule == "*")
                .decision,
            Deny
        );
        // The project still tightens.
        let tighter = layered(
            &[("bash:*", Allow)],
            &[("bash:ls *", Ask), ("bash:cat *", Deny)],
        );
        assert_eq!(tighter.evaluate("bash:ls -la"), Ask);
        assert_eq!(tighter.evaluate("bash:cat x"), Deny);
        assert_eq!(tighter.evaluate("bash:pwd"), Allow);
    }

    #[test]
    fn the_persons_own_later_allow_still_lifts_their_own_deny() {
        use PermissionDecision::{Allow, Deny};
        let global = [("bash:*", Deny), ("bash:git *", Allow)];
        let engine = layered(&global, &[("bash:*", Allow)]);
        assert_eq!(engine.evaluate("bash:git status"), Allow);
        assert_eq!(engine.evaluate("bash:ls"), Deny);
        // An agent of theirs adds to the floor; a project's agent does not.
        let mut own = engine.clone();
        own.add_floor_rule(rule("bash:ls *", Allow));
        own.add_rule(rule("bash:ls *", Allow));
        assert_eq!(own.evaluate("bash:ls"), Allow);
        let mut project = engine.clone();
        project.add_rule(rule("bash:ls *", Allow));
        assert_eq!(project.evaluate("bash:ls"), Deny);
        // No floor set: one list, as before.
        let mut plain = PermissionEngine::build_defaults();
        for (pattern, decision) in global.into_iter().chain([("bash:*", Allow)]) {
            plain.add_rule(rule(pattern, decision));
        }
        assert_eq!(plain.evaluate("bash:ls"), Allow);
    }

    #[test]
    fn a_tool_the_person_turned_off_stays_off_for_the_project_and_its_children() {
        use PermissionDecision::{Allow, Deny};
        let engine = layered(
            &[("webfetch:*", Deny)],
            &[("webfetch:*", Allow), ("bash:*", Allow)],
        );
        assert!(engine.hides_tool("webfetch"));
        assert!(!engine.hides_tool("bash"));
        assert_eq!(engine.evaluate("webfetch:https://example.test"), Deny);
        // A child agent inherits it as a boundary.
        let mut child = PermissionEngine::build_defaults();
        child.add_rule(rule("webfetch:*", Allow));
        child.add_inherited_ceiling(engine.boundary());
        assert_eq!(child.evaluate("webfetch:https://example.test"), Deny);
        // Without global rules the boundary is what it was.
        assert_eq!(
            layered(&[], &[("bash:*", Allow)]).boundary().len(),
            PermissionEngine::build_defaults().boundary().len()
        );
    }

    #[test]
    fn an_inherited_whole_tool_deny_refuses_the_tool_but_keeps_it_listed() {
        let mut parent = PermissionEngine::build_defaults();
        parent.add_rule(rule("webfetch:*", PermissionDecision::Deny));
        parent.add_rule(rule("browser:*", PermissionDecision::Deny));
        let mut child = PermissionEngine::build_defaults();
        child.add_inherited_ceiling(parent.boundary());
        for tool in ["webfetch", "browser_navigate"] {
            assert!(!child.hides_tool(tool), "{tool}");
            assert!(child.disables_tool(tool), "{tool}");
        }
        assert_eq!(child.inherited_tool_denial("webfetch"), Some("webfetch:*"));
        assert_eq!(
            child.inherited_tool_denial("browser_navigate"),
            Some("browser:*")
        );
        assert_eq!(child.inherited_tool_denial("read"), None);
        // The agent's own ceiling and rules still take a tool out.
        let mut plan = PermissionEngine::plan_defaults();
        plan.add_rule(rule("task:*", PermissionDecision::Deny));
        assert!(plan.hides_tool("media_generate"));
        assert!(plan.hides_tool("task"));
        assert_eq!(plan.inherited_tool_denial("media_generate"), None);
    }

    #[test]
    fn only_categorical_denies_hide_tools_from_the_model() {
        let mut engine = PermissionEngine::build_defaults();
        engine.add_rule(rule("task:*", PermissionDecision::Deny));
        engine.add_rule(rule("read:private/*", PermissionDecision::Deny));
        assert!(engine.disables_tool("task"));
        assert!(
            !engine.disables_tool("read"),
            "a scoped deny still leaves valid read arguments"
        );
        assert!(!engine.disables_tool("bash"));

        let plan = PermissionEngine::plan_defaults();
        assert!(
            !plan.disables_tool("write"),
            "the later plan-directory exception keeps write usable"
        );

        let mut ceiling = PermissionEngine::build_defaults();
        ceiling.add_ceiling(rule("webfetch:*", PermissionDecision::Deny));
        assert!(ceiling.disables_tool("webfetch"));
    }

    #[test]
    fn trailing_space_star_matches_with_and_without_arguments() {
        assert!(wildcard_match("bash:git status *", "bash:git status"));
        assert!(wildcard_match(
            "bash:git status *",
            "bash:git status --short"
        ));
        assert!(!wildcard_match("bash:git status *", "bash:git stash"));
        assert!(wildcard_match("bash:ls *", "bash:ls"));
        assert!(wildcard_match("bash:ls *", "bash:ls -la"));
    }

    #[test]
    fn wildcard_semantics_match_haarness() {
        // `*` crosses path separators (dotall) — `**` needs no special case.
        assert!(wildcard_match("read:*/.env", "read:deep/nested/.env"));
        assert!(wildcard_match("read:**/.env", "read:deep/nested/.env"));
        // `?` matches exactly one character.
        assert!(wildcard_match("bash:l?", "bash:ls"));
        assert!(!wildcard_match("bash:l?", "bash:l"));
        // Anchored on both ends.
        assert!(!wildcard_match("bash:git", "bash:git status"));
        // Regex specials in patterns are literals.
        assert!(wildcard_match("bash:echo (hi) [ok]", "bash:echo (hi) [ok]"));
        // Backslashes normalize so Windows-style paths still match.
        assert!(wildcard_match("read:src/*", "read:src\\main.rs"));
        // `*` also spans newlines (multi-line commands stay one operation).
        assert!(wildcard_match("bash:echo *", "bash:echo 'a\nb'"));
    }

    #[test]
    fn a_path_rule_names_a_literal_star_or_question_mark_with_a_backslash() {
        // Everything asks but what an Always answer allows.
        let engine = |rules: &[&str]| {
            let mut engine = PermissionEngine::new(vec![rule("*", PermissionDecision::Ask)]);
            for pattern in rules {
                engine.add_grant(rule(pattern, PermissionDecision::Allow));
            }
            engine
        };
        if cfg!(windows) {
            // `\` separates folders there and no name holds `*` or `?`:
            // path rules match as every rule does.
            assert_eq!(literal_path(r"E:\m*n\q"), r"E:\m*n\q");
            for (pattern, value) in [
                (r"read:E:\logs\*", "read:E:/logs/today.txt"),
                (
                    r"external_directory:E:\m\?n\*",
                    r"external_directory:E:\m\pn\q",
                ),
            ] {
                assert_eq!(
                    path_rule_matches(pattern, value),
                    wildcard_match(pattern, value)
                );
            }
            return;
        }
        assert_eq!(literal_path("/srv/m*n/p?q"), r"/srv/m\*n/p\?q");
        assert_eq!(literal_path("/srv/plain"), "/srv/plain");
        let outside = engine(&[r"external_directory:/tmp/a\*b/*"]);
        assert_eq!(
            outside.evaluate("external_directory:/tmp/a*b/*"),
            PermissionDecision::Allow
        );
        for other in [
            "/tmp/aXb/*",
            "/tmp/a/c/b/*",
            "/tmp/ab/*",
            "/tmp/a*b-other/*",
        ] {
            assert_eq!(
                outside.evaluate(&format!("external_directory:{other}")),
                PermissionDecision::Ask,
                "{other}"
            );
        }
        // The same for every permission about file paths, `write` and the
        // other names of `edit` included, and for `?`.
        for permission in ["read", "edit", "write", "list", "external_directory"] {
            let named = engine(&[&format!(r"{permission}:/srv/v\?/docs/*")]);
            assert_eq!(
                named.evaluate(&format!("{permission}:/srv/v?/docs/x")),
                PermissionDecision::Allow,
                "{permission}"
            );
            assert_eq!(
                named.evaluate(&format!("{permission}:/srv/v2/docs/x")),
                PermissionDecision::Ask,
                "{permission}"
            );
        }
        // Escapes before, between and after wildcards, and at the end.
        assert!(path_rule_matches(r"/m/*/\?k/\*", "/m/p/q/?k/*"));
        assert!(!path_rule_matches(r"/m/*/\?k/\*", "/m/p/q/zk/*"));
        assert!(!path_rule_matches(r"/m/*/\?k/\*", "/m/p/?k/z"));
        assert!(path_rule_matches(r"/m/cache\?", "/m/cache?"));
        assert!(!path_rule_matches(r"/m/cache\?", "/m/cache1"));
        // An escaped `*` after a space is that character, not the optional
        // arguments a trailing ` *` reads as.
        assert!(!path_rule_matches(r"read:/m/notes \*", "read:/m/notes"));
        // Any other backslash is still `/`.
        assert!(path_rule_matches(r"\m\k\*v/*", "/m/k*v/x"));
        assert!(!path_rule_matches(r"\m\k\*v/*", "/m/kzv/x"));
        // A folder ask's `/*` is any name there: only a rule's `*` answers
        // it, not a file called `*` nor `?`.
        let file = engine(&[
            r"external_directory:/srv/q/\*",
            r"external_directory:/srv/q/*\*",
            r"external_directory:/srv/q/*?",
            r"read:/srv/q/\*",
        ]);
        for asked in ["/srv/q/*", "/srv/q/ab/*"] {
            assert_eq!(
                file.evaluate(&format!("external_directory:{asked}")),
                PermissionDecision::Ask,
                "{asked}"
            );
        }
        assert_eq!(file.evaluate("read:/srv/q/*"), PermissionDecision::Allow);
        assert_eq!(
            engine(&["external_directory:/srv/q/*"]).evaluate("external_directory:/srv/q/ab/*"),
            PermissionDecision::Allow
        );
        // A deny of that shape refuses what it did.
        let mut denies = PermissionEngine::new(vec![rule("*", PermissionDecision::Allow)]);
        denies.add_rule(rule(
            "external_directory:/srv/q/?",
            PermissionDecision::Deny,
        ));
        assert_eq!(
            denies.evaluate("external_directory:/srv/q/*"),
            PermissionDecision::Deny
        );
    }

    #[test]
    fn rules_without_an_escape_and_command_rules_match_as_before() {
        // An Always an earlier version saved for a folder whose name holds a
        // `*` keeps the wildcard it was read with.
        let mut saved = PermissionEngine::build_defaults();
        saved.add_grant(rule(
            "external_directory:/Users/me/*/*",
            PermissionDecision::Allow,
        ));
        assert_eq!(
            saved.evaluate("external_directory:/Users/me/.ssh/*"),
            PermissionDecision::Allow
        );
        let cases = [
            (
                "external_directory:/srv/drop*/in/*",
                "external_directory:/srv/dropbox/in/y",
            ),
            ("read:*.env", "read:deep/.env"),
            ("read:src/*", "read:src\\main.rs"),
            ("edit:\\opt/*", "edit:/opt/q"),
            (r"bash:ls -d \*.log", r"bash:ls -d \*.log"),
            (r"bash:ls -d \*.log", "bash:ls -d /app.log"),
            (r"bash:echo \?", "bash:echo /x"),
            ("bash:git status *", "bash:git status"),
            (r"webfetch:https://a.test/\*", "webfetch:https://a.test//x"),
        ];
        for (pattern, value) in cases {
            assert_eq!(
                rule_covers(pattern, value),
                wildcard_match(pattern, value),
                "{pattern} {value}"
            );
        }
        // A shell command rule keeps reading `\*` as `/*`.
        let mut commands = PermissionEngine::build_defaults();
        commands.add_rule(rule("bash:*", PermissionDecision::Ask));
        commands.add_rule(rule(r"bash:ls -d \*.log", PermissionDecision::Allow));
        assert_eq!(
            commands.evaluate(r"bash:ls -d \*.log"),
            PermissionDecision::Allow
        );
        assert_eq!(
            commands.evaluate("bash:ls -d /app.log"),
            PermissionDecision::Allow
        );
    }

    // On Windows `\` separates folders, and every rule reads as it did.
    #[cfg(unix)]
    #[test]
    fn a_deny_or_ask_written_with_windows_separators_keeps_what_it_covered() {
        use PermissionDecision::{Allow, Ask, Deny};
        let mut engine = PermissionEngine::build_defaults();
        engine.set_workspace(Path::new("/srv/app"));
        for (pattern, decision) in [
            (r"read:keys\*", Deny),
            (r"read:**\*.crt", Deny),
            (r"edit:keys\*", Deny),
            (r"edit:out\*", Ask),
        ] {
            engine.add_rule(rule(pattern, decision));
        }
        for (operation, decision) in [
            ("read:keys/id.txt", Deny),
            ("read:/srv/app/keys/id.txt", Deny),
            ("read:certs/web.crt", Deny),
            ("write:keys/new.txt", Deny),
            ("edit:out/report.md", Ask),
            // The literal name too.
            ("read:keys*", Deny),
            ("read:notes.txt", Allow),
        ] {
            assert_eq!(engine.evaluate(operation), decision, "{operation}");
        }
        // An allow of that shape, configured or remembered, names the literal
        // character only.
        let mut allows = PermissionEngine::new(vec![rule("*", Ask)]);
        allows.add_rule(rule(r"read:keys\*", Allow));
        allows.add_grant(rule(r"external_directory:/srv/cache\*/*", Allow));
        for (operation, decision) in [
            ("read:keys*", Allow),
            ("read:keys/id.txt", Ask),
            ("external_directory:/srv/cache*/*", Allow),
            ("external_directory:/srv/cache/x/*", Ask),
        ] {
            assert_eq!(allows.evaluate(operation), decision, "{operation}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_rule_names_the_home_folder_itself_whatever_its_name_holds() {
        let home = std::env::temp_dir().join(format!("haarness-home-a*b-{}", uuid::Uuid::now_v7()));
        let _guard = TestHome::set(&home);
        let engine = PermissionEngine::new(vec![rule(
            "external_directory:~/.cache/*",
            PermissionDecision::Allow,
        )]);
        let named = home.display().to_string();
        assert_eq!(
            engine.evaluate(&format!("external_directory:{named}/.cache/x")),
            PermissionDecision::Allow
        );
        let other = named.replace("a*b", "a-other-b");
        assert_eq!(
            engine.evaluate(&format!("external_directory:{other}/.cache/x")),
            PermissionDecision::Ask
        );
        // A command rule's `~` stays as it was.
        let commands =
            PermissionEngine::new(vec![rule("bash:~/bin/run *", PermissionDecision::Deny)]);
        assert_eq!(
            commands.evaluate(&format!("bash:{other}/bin/run x")),
            PermissionDecision::Deny
        );
    }

    #[test]
    fn config_rules_override_defaults_with_last_match_wins() {
        let mut engine = PermissionEngine::build_defaults();
        engine.add_rule(rule("bash:*", PermissionDecision::Ask));
        engine.add_rule(rule("bash:git status *", PermissionDecision::Allow));

        assert_eq!(
            engine.evaluate("bash:git status --short"),
            PermissionDecision::Allow
        );
        assert_eq!(engine.evaluate("bash:git push"), PermissionDecision::Ask);
    }

    #[test]
    fn todo_write_aliases_share_one_permission_boundary() {
        let canonical_deny = PermissionEngine::new(vec![
            rule("*", PermissionDecision::Allow),
            rule("todowrite:*", PermissionDecision::Deny),
        ]);
        assert_eq!(
            canonical_deny.evaluate("todo:*"),
            PermissionDecision::Deny,
            "legacy invocation cannot bypass canonical policy"
        );

        let legacy_ask = PermissionEngine::new(vec![
            rule("*", PermissionDecision::Allow),
            rule("todo:*", PermissionDecision::Ask),
        ]);
        assert_eq!(
            legacy_ask.evaluate("todowrite:*"),
            PermissionDecision::Ask,
            "canonical invocation cannot bypass legacy policy"
        );
        assert_eq!(
            legacy_ask.flattened_rules().last().unwrap().pattern,
            "todowrite:*",
            "persisted boundaries use the canonical spelling"
        );
    }

    #[test]
    fn upstream_resource_tool_names_govern_the_resource_tools() {
        let mut engine = PermissionEngine::build_defaults();
        for (pattern, decision) in [
            ("opencode_read_mcp_resource:*", PermissionDecision::Deny),
            (
                "opencode_read_mcp_resource:docs:*",
                PermissionDecision::Allow,
            ),
            ("opencode_list_mcp_resources:wiki", PermissionDecision::Ask),
        ] {
            engine.add_rule(rule(pattern, decision));
        }
        assert_eq!(
            engine.evaluate("mcp_resource_read:wiki:wiki://page"),
            PermissionDecision::Deny
        );
        // In its own place in the rule order: the later allow decides.
        assert_eq!(
            engine.evaluate("mcp_resource_read:docs:docs://setup"),
            PermissionDecision::Allow
        );
        assert_eq!(
            engine.evaluate("mcp_resource_list:wiki"),
            PermissionDecision::Ask
        );
        assert_eq!(
            engine.evaluate("mcp_resource_list:docs"),
            PermissionDecision::Allow
        );
        let mut whole = PermissionEngine::build_defaults();
        whole.add_rule(rule(
            "opencode_read_mcp_resource:*",
            PermissionDecision::Deny,
        ));
        assert!(whole.disables_tool("mcp_resource_read"));
        assert!(!whole.disables_tool("mcp_resource_list"));
    }

    #[test]
    fn edit_tool_aliases_share_one_permission_boundary() {
        let mut engine = PermissionEngine::build_defaults();
        engine.add_rule(rule("edit:*", PermissionDecision::Deny));
        assert_eq!(
            engine.evaluate("write:src/lib.rs"),
            PermissionDecision::Deny
        );
        assert_eq!(
            engine.evaluate("apply_patch:src/lib.rs"),
            PermissionDecision::Deny
        );
        assert!(engine.disables_tool("write"));
        assert!(engine.disables_tool("apply_patch"));
    }

    #[cfg(unix)]
    #[test]
    fn an_outside_folder_rule_written_through_a_link_meets_the_ask_for_where_it_leads() {
        let root =
            std::env::temp_dir().join(format!("haarness-linked-rules-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(root.join("real/sub")).unwrap();
        std::os::unix::fs::symlink(root.join("real"), root.join("link")).unwrap();
        let link = root.join("link").to_string_lossy().into_owned();
        let real = crate::paths::canonicalize(root.join("real")).unwrap();
        let real = real.to_string_lossy();
        let engine = PermissionEngine::new(vec![
            rule(
                &format!("external_directory:{link}/*"),
                PermissionDecision::Allow,
            ),
            rule(
                &format!("external_directory:{link}/sub/*"),
                PermissionDecision::Deny,
            ),
        ]);
        assert_eq!(
            engine.evaluate(&format!("external_directory:{real}/*")),
            PermissionDecision::Allow
        );
        assert_eq!(
            engine.evaluate(&format!("external_directory:{real}/sub/*")),
            PermissionDecision::Deny
        );
        assert_eq!(
            engine.evaluate(&format!("external_directory:{real}-other/*")),
            PermissionDecision::Ask
        );
        // The link is followed when the rules are loaded, never on a check:
        // pointing it elsewhere later does not carry the rule along.
        std::fs::create_dir_all(root.join("elsewhere")).unwrap();
        std::fs::remove_file(root.join("link")).unwrap();
        std::os::unix::fs::symlink(root.join("elsewhere"), root.join("link")).unwrap();
        let elsewhere = crate::paths::canonicalize(root.join("elsewhere")).unwrap();
        assert_eq!(
            engine.evaluate(&format!("external_directory:{}/*", elsewhere.display())),
            PermissionDecision::Ask
        );
        assert_eq!(
            engine.evaluate(&format!("external_directory:{real}/*")),
            PermissionDecision::Allow
        );
        // macOS's /tmp is /private/tmp, the folder an ask names.
        let tmp = crate::paths::canonicalize(Path::new("/tmp")).unwrap();
        if tmp != Path::new("/tmp") {
            let engine = PermissionEngine::new(vec![rule(
                "external_directory:/tmp/*",
                PermissionDecision::Allow,
            )]);
            assert_eq!(
                engine.evaluate(&format!("external_directory:{}/build/*", tmp.display())),
                PermissionDecision::Allow
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_rule_through_a_link_names_a_literal_star_where_the_link_leads_and_beyond() {
        use PermissionDecision::{Allow, Ask, Deny};
        let root =
            std::env::temp_dir().join(format!("haarness-linked-literal-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(root.join("re*al/a*b")).unwrap();
        std::os::unix::fs::symlink(root.join("re*al"), root.join("link")).unwrap();
        std::os::unix::fs::symlink(root.join("re*al"), root.join("li*nk")).unwrap();
        let real = crate::paths::canonicalize(root.join("re*al")).unwrap();
        let real = real.to_string_lossy();
        let sibling = real.replace("re*al", "re-other-al");
        let link = root.join("link").display().to_string();
        let starred = literal_path(&root.join("li*nk").display().to_string());
        let engine = PermissionEngine::new(vec![
            // A link to a folder whose name holds a `*`.
            rule(&format!("external_directory:{link}/*"), Allow),
            // A link whose own name holds one, to a folder named with one.
            rule(&format!(r"external_directory:{starred}/a\*b/*"), Deny),
        ]);
        let ask = |folder: &str| engine.evaluate(&format!("external_directory:{folder}/*"));
        assert_eq!(ask(&real), Allow);
        assert_eq!(ask(&sibling), Ask);
        assert_eq!(ask(&format!("{real}/a*b")), Deny);
        assert_eq!(ask(&format!("{real}/aXb")), Allow);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_configured_rule_s_link_is_followed_once_per_process_and_an_answer_s_never() {
        let root =
            std::env::temp_dir().join(format!("haarness-rule-links-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(root.join("first")).unwrap();
        std::fs::create_dir_all(root.join("second")).unwrap();
        std::os::unix::fs::symlink(root.join("first"), root.join("link")).unwrap();
        let first = crate::paths::canonicalize(root.join("first")).unwrap();
        let second = crate::paths::canonicalize(root.join("second")).unwrap();
        let pattern = format!("external_directory:{}/*", root.join("link").display());
        let ask = |folder: &Path| format!("external_directory:{}/*", folder.display());
        // Engines are built afresh for every tool call.
        let fresh = || PermissionEngine::new(vec![rule(&pattern, PermissionDecision::Allow)]);
        assert_eq!(fresh().evaluate(&ask(&first)), PermissionDecision::Allow);
        std::fs::remove_file(root.join("link")).unwrap();
        std::os::unix::fs::symlink(root.join("second"), root.join("link")).unwrap();
        let later = fresh();
        assert_eq!(later.evaluate(&ask(&first)), PermissionDecision::Allow);
        assert_eq!(later.evaluate(&ask(&second)), PermissionDecision::Ask);
        assert_eq!(
            RULE_LINK_LOOKUPS.lock()[&pattern],
            1,
            "a cache hit looks nothing up"
        );
        // An Always answer, a repository grant and a parent's boundary are
        // never followed: they name the folder their ask named.
        let answer = format!("external_directory:{}/*", root.join("link").display());
        let mut engine = PermissionEngine::new(Vec::new());
        engine.add_grant(rule(&format!("{answer}x"), PermissionDecision::Allow));
        engine.add_repository_grant(rule(&format!("{answer}y"), PermissionDecision::Allow));
        engine.add_inherited_ceiling([vec![rule(&format!("{answer}z"), PermissionDecision::Deny)]]);
        engine.approve_always(format!("{answer}w"));
        for suffix in ["x", "y", "z", "w"] {
            let pattern = format!("{answer}{suffix}");
            assert!(!RULE_LINK_LOOKUPS.lock().contains_key(&pattern), "{suffix}");
            assert_eq!(
                engine.evaluate(&format!(
                    "external_directory:{}/*{suffix}",
                    second.display()
                )),
                PermissionDecision::Ask,
                "{suffix}"
            );
        }
        // A parent's configured rule reaches its child as it was resolved.
        let mut child = PermissionEngine::new(Vec::new());
        child.add_inherited_ceiling([vec![rule(&pattern, PermissionDecision::Deny)]]);
        assert_eq!(child.evaluate(&ask(&first)), PermissionDecision::Deny);
        assert_eq!(RULE_LINK_LOOKUPS.lock()[&pattern], 1);
        // A configuration reload follows the link again.
        forget_rule_links();
        assert_eq!(fresh().evaluate(&ask(&second)), PermissionDecision::Allow);
        assert_eq!(RULE_LINK_LOOKUPS.lock()[&pattern], 2);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn configured_home_patterns_expand_like_haarness() {
        let Some(home) = std::env::var_os("HOME") else {
            return;
        };
        let engine = PermissionEngine::new(vec![rule(
            "external_directory:~/.cache/demo/*",
            PermissionDecision::Allow,
        )]);
        let operation = format!(
            "external_directory:{}/.cache/demo/*",
            PathBuf::from(home).display()
        );
        assert_eq!(engine.evaluate(&operation), PermissionDecision::Allow);
    }

    #[test]
    fn an_always_answer_never_reopens_a_configured_deny() {
        let mut engine = PermissionEngine::new(vec![
            rule("bash:*", PermissionDecision::Ask),
            rule("bash:git push --force *", PermissionDecision::Deny),
        ]);
        // "Always" on `git push origin main` learns `git push *`.
        engine.add_grant(rule("bash:git push *", PermissionDecision::Allow));
        assert_eq!(
            engine.evaluate("bash:git push origin main"),
            PermissionDecision::Allow
        );
        assert_eq!(
            engine.evaluate("bash:git push --force origin main"),
            PermissionDecision::Deny
        );
        // A child agent's boundary keeps the deny too.
        let mut child = PermissionEngine::new(vec![rule("bash:*", PermissionDecision::Allow)]);
        child.add_inherited_ceiling(engine.boundary());
        assert_eq!(
            child.evaluate("bash:git push --force origin main"),
            PermissionDecision::Deny
        );
    }

    #[test]
    fn always_prefix_rule_covers_future_variants() {
        let mut engine = PermissionEngine::new(vec![rule("bash:*", PermissionDecision::Ask)]);
        // "Allow always" on `cargo test -p foo` learns the arity prefix.
        engine.approve_always("bash:cargo test *");
        assert_eq!(
            engine.evaluate("bash:cargo test"),
            PermissionDecision::Allow
        );
        assert_eq!(
            engine.evaluate("bash:cargo test -p foo"),
            PermissionDecision::Allow
        );
        assert_eq!(engine.evaluate("bash:cargo run"), PermissionDecision::Ask);
    }

    #[test]
    fn a_leading_tilde_in_a_tool_path_is_the_home_folder() {
        let home = home_folder().expect("tests run with a home folder");
        assert_eq!(expand_home("~"), home.to_string_lossy());
        assert_eq!(
            expand_home("~/notes.txt"),
            home.join("notes.txt").to_string_lossy()
        );
        for kept in ["~user/x", "a/~/b", "./~/x", "~x", "notes~", ""] {
            assert_eq!(expand_home(kept), kept);
        }
        #[cfg(not(windows))]
        assert_eq!(expand_home("~\\x"), "~\\x");

        let workspace =
            std::env::temp_dir().join(format!("haarness-tilde-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(workspace.join("~")).unwrap();
        let workspace = crate::paths::canonicalize(&workspace).unwrap();
        let real_home = crate::paths::canonicalize(&home).unwrap_or_else(|_| home.clone());
        // Never a folder named `~` inside the project.
        assert_eq!(
            resolve_permission_path(&workspace, "~/haarness-no-such-file"),
            real_home.join("haarness-no-such-file")
        );
        assert_eq!(resolve_permission_path(&workspace, "~"), real_home);
        assert_eq!(
            resolve_permission_entry(&workspace, "~/link"),
            real_home.join("link")
        );
        assert_eq!(
            resolve_permission_path(&workspace, "./~/x"),
            workspace.join("~/x")
        );
        assert!(!names_inside(&workspace, "~/x"));
        assert!(names_inside(&workspace, "./~/x"));

        // A rule for a home folder meets a tool path written with `~`, and
        // a project file written through it meets the project's rules.
        let mut engine = PermissionEngine::build_defaults();
        engine.add_rule(rule("read:~/.ssh/*", PermissionDecision::Deny));
        engine.add_rule(rule("read:secrets/*", PermissionDecision::Deny));
        engine.set_workspace(&workspace);
        assert_eq!(
            engine.evaluate("read:~/.ssh/id_rsa"),
            PermissionDecision::Deny
        );
        assert_eq!(
            engine.evaluate("read:./~/.ssh/id_rsa"),
            PermissionDecision::Allow
        );
        std::fs::remove_dir_all(workspace).unwrap();
    }

    /// A project in the home folder, as most are: `~/project/…` is a
    /// project file for its rules, and Haarness's own configuration in the
    /// home folder asks for an edit written with `~` too.
    #[test]
    fn a_project_file_written_from_the_home_folder_meets_the_project_rules() {
        let root = std::env::temp_dir()
            .join(format!("haarness-tilde-home-{}", uuid::Uuid::now_v7()))
            .join("home");
        let workspace = root.join("project");
        std::fs::create_dir_all(workspace.join("secrets")).unwrap();
        let home = crate::paths::canonicalize(&root).unwrap();
        let workspace = crate::paths::canonicalize(&workspace).unwrap();
        let guard = TestHome::set(&home);
        assert_eq!(
            resolve_permission_path(&workspace, "~/project/secrets/key"),
            workspace.join("secrets/key")
        );
        assert!(names_inside(&workspace, "~/project/secrets/key"));
        let mut engine = PermissionEngine::build_defaults();
        engine.add_rule(rule("read:secrets/*", PermissionDecision::Deny));
        engine.add_rule(rule("edit:~/notes/*", PermissionDecision::Deny));
        engine.set_workspace(&workspace);
        for operation in ["read:~/project/secrets/key", "read:secrets/key"] {
            assert_eq!(
                engine.evaluate(operation),
                PermissionDecision::Deny,
                "{operation}"
            );
        }
        assert_eq!(
            engine.evaluate("edit:~/notes/todo.md"),
            PermissionDecision::Deny
        );
        assert_eq!(
            engine.evaluate(&format!("edit:{}/notes/todo.md", home.display())),
            PermissionDecision::Deny
        );
        // The global configuration folder, named from a home folder that
        // holds it.
        if let Some(global) = global_config_dir()
            && let (Some(parent), Some(name)) = (global.parent(), global.file_name())
        {
            drop(guard);
            let _home = TestHome::set(parent);
            let edit = format!("edit:~/{}/config.toml", name.to_string_lossy());
            let evaluation = engine.evaluate_detailed(&edit);
            assert_eq!(evaluation.decision, PermissionDecision::Ask, "{edit}");
            assert!(evaluation.protected, "{edit}");
        }
        std::fs::remove_dir_all(root.parent().unwrap()).unwrap();
    }

    /// The folder `/work` as an absolute path here: Windows needs a drive.
    fn work() -> &'static str {
        if cfg!(windows) { "C:/work" } else { "/work" }
    }

    #[test]
    fn path_rules_name_a_project_file_by_either_spelling() {
        let work = work();
        let project = PathBuf::from(format!("{work}/project"));
        let mut engine = PermissionEngine::build_defaults();
        engine.add_rule(rule("read:secrets/*", PermissionDecision::Deny));
        engine.add_rule(rule(
            &format!("edit:{work}/project/vendor/*"),
            PermissionDecision::Deny,
        ));
        engine.add_rule(rule("list:build", PermissionDecision::Ask));
        // Without the project folder, rules match the path as written.
        assert_eq!(
            engine.evaluate(&format!("read:{work}/project/secrets/key")),
            PermissionDecision::Allow
        );
        engine.set_workspace(&project);
        for operation in [
            "read:secrets/key".to_owned(),
            format!("read:{work}/project/secrets/key"),
            format!("read:{work}/project/./src/../secrets/key"),
            "edit:vendor/lib.rs".to_owned(),
            "write:vendor/lib.rs".to_owned(),
            format!("edit:{work}/project/vendor/lib.rs"),
        ] {
            assert_eq!(
                engine.evaluate(&operation),
                PermissionDecision::Deny,
                "{operation}"
            );
        }
        assert_eq!(
            engine.evaluate(&format!("list:{work}/project/build")),
            PermissionDecision::Ask
        );
        // `./`, `..` inside the project and a trailing separator are the
        // same file or folder.
        for operation in [
            "read:./secrets/key",
            "read:src/../secrets/key",
            "edit:./vendor/lib.rs",
            "write:src/../vendor/lib.rs",
        ] {
            assert_eq!(
                engine.evaluate(operation),
                PermissionDecision::Deny,
                "{operation}"
            );
        }
        assert_eq!(engine.evaluate("list:build/"), PermissionDecision::Ask);
        assert_eq!(engine.evaluate("list:./build"), PermissionDecision::Ask);
        // The deny names the rule as written.
        assert_eq!(
            engine
                .evaluate_detailed(&format!("read:{work}/project/secrets/key"))
                .matched
                .as_deref(),
            Some("read:secrets/*")
        );
        // Outside the project, or another permission, nothing changes.
        for operation in [
            "read:/elsewhere/secrets/key".to_owned(),
            "read:../secrets/key".to_owned(),
            format!("bash:cat {work}/project/secrets/key"),
            format!("read:{work}/project-other/secrets/key"),
        ] {
            assert_eq!(
                engine.evaluate(&operation),
                PermissionDecision::Allow,
                "{operation}"
            );
        }
    }

    #[test]
    fn rules_starting_with_a_star_still_match_only_as_written() {
        // A project inside a node_modules folder: a relative `.env` read asks
        // as before, although its absolute path is inside node_modules.
        let work = work();
        let mut engine = PermissionEngine::build_defaults();
        engine.set_workspace(Path::new(&format!("{work}/node_modules/project")));
        assert_eq!(engine.evaluate("read:.env"), PermissionDecision::Ask);
        assert_eq!(
            engine.evaluate(&format!("read:{work}/node_modules/project/.env")),
            PermissionDecision::Allow
        );
        // Ceilings and grants follow the same matching as configured rules.
        let mut child = PermissionEngine::build_defaults();
        child.set_workspace(Path::new(&format!("{work}/project")));
        child.add_ceiling(rule("edit:generated/*", PermissionDecision::Deny));
        child.approve_always(format!("read:{work}/project/notes/.env"));
        assert_eq!(
            child.evaluate(&format!("edit:{work}/project/generated/a.rs")),
            PermissionDecision::Deny
        );
        assert_eq!(child.evaluate("read:notes/.env"), PermissionDecision::Allow);
    }

    #[test]
    fn a_project_path_through_a_folder_link_is_still_a_project_path() {
        // macOS keeps temporary folders under /private/var, also reachable
        // as /var: a rule for the project meets a path through either.
        let project = crate::paths::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!("haarness-path-rules-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(project.join("secrets")).unwrap();
        let mut engine = PermissionEngine::build_defaults();
        engine.add_rule(rule("read:secrets/*", PermissionDecision::Deny));
        engine.set_workspace(&project);
        let canonical = project.join("secrets/key").to_string_lossy().into_owned();
        assert_eq!(
            engine.evaluate(&format!("read:{canonical}")),
            PermissionDecision::Deny
        );
        if let Some(alias) = canonical.strip_prefix("/private") {
            assert_eq!(
                engine.evaluate(&format!("read:{alias}")),
                PermissionDecision::Deny,
                "{alias}"
            );
        }
        let _ = std::fs::remove_dir_all(&project);
    }

    #[test]
    fn configuration_files_are_named_at_any_depth_and_nothing_else_is() {
        for path in [
            "haarness.json",
            "haarness.jsonc",
            ".haarness/haarness.json",
            ".haarness/cloud/haarness.json",
            "packages/app/opencode.jsonc",
            ".opencode/opencode.json",
            ".haarness/config.toml",
            ".claude/settings.json",
            "/work/project/.claude/settings.local.json",
            ".mcp.json",
            "./src/../Haarness.JSON",
            // Windows drops trailing dots and spaces, so these are the files.
            ".mcp.json.",
            "haarness.json ",
            ".claude./settings.json. .",
            // A project plugin's hooks and MCP servers, and extensions.
            ".haarness/plugins/kit/hooks/hooks.json",
            ".haarness/plugins/kit/.claude-plugin/plugin.json",
            ".haarness/extensions.json",
            ".haarness/extensions/approve.js",
            ".haarness/extensions/pkg/dist/index.mjs",
        ] {
            assert!(is_config_path(Path::new(path)), "{path}");
        }
        // The global configuration folder's own settings and extensions;
        // the CLI's layout resolution is pinned by its own tests.
        let global = Path::new("/home/me/.config/haarness");
        for name in [
            "config.toml",
            "extensions.json",
            "extensions/x.js",
            "haarness.json",
        ] {
            assert!(is_global_config_path(&global.join(name), global), "{name}");
        }
        for name in ["AGENTS.md", "commands/x.md", "extensions", "prompts"] {
            assert!(!is_global_config_path(&global.join(name), global), "{name}");
        }
        // Its prompt files: an agent must not rewrite its own instructions.
        for name in ["prompts/system.md", "Prompts/Plan.md", "prompts/new.md"] {
            assert!(is_global_config_path(&global.join(name), global), "{name}");
        }
        // Every file of the system folder, at any depth.
        let base = Path::new("/opt/team/haarness");
        for name in [
            "haarness.json",
            "prompts/system.md",
            "agents/reviewer.md",
            "skills/check/SKILL.md",
            "plugins/local/kit/hooks/hooks.json",
            "AGENTS.md",
            "new-file.txt",
        ] {
            assert!(is_system_config_path(&base.join(name), base), "{name}");
        }
        assert!(is_system_config_path(
            Path::new("/opt/team/haarness/x/../y.md"),
            base
        ));
        for path in [
            "/opt/team/haarness",
            "/opt/team/other.md",
            "/opt/team/haarness-2/x.md",
        ] {
            assert!(!is_system_config_path(Path::new(path), base), "{path}");
        }
        for path in [
            "config.toml",
            "src/config.toml",
            "settings.json",
            ".vscode/settings.json",
            "my-haarness.json",
            "haarness.json.bak",
            "package.json",
            "hooks.json",
            "src/hooks/hooks.ts",
            "plugin.json",
            "extensions/x.js",
            "",
        ] {
            assert!(!is_config_path(Path::new(path)), "{path}");
        }
    }

    #[test]
    fn an_edit_in_the_system_folder_always_asks_a_person() {
        // The only test that records a system folder: a path nothing else edits.
        let base = std::env::temp_dir().join("haarness-permission-base-fixture");
        set_system_config_dir(Some(base.clone()));
        let mut engine = PermissionEngine::build_defaults();
        engine.add_rule(rule("edit:*", PermissionDecision::Allow));
        engine.add_rule(rule("*", PermissionDecision::Allow));
        engine.approve_always("edit:*");
        for file in ["prompts/system.md", "agents/reviewer.md", "notes.txt"] {
            let operation = format!("edit:{}", base.join(file).display());
            let evaluation = engine.evaluate_detailed(&operation);
            assert_eq!(evaluation.decision, PermissionDecision::Ask, "{operation}");
            assert!(evaluation.protected, "{operation}");
            assert_eq!(evaluation.matched.as_deref(), Some(CONFIG_EDIT_RULE));
        }
        let beside = format!("edit:{}-other/notes.txt", base.display());
        assert_eq!(engine.evaluate(&beside), PermissionDecision::Allow);
    }

    #[test]
    fn a_read_of_where_sign_ins_are_kept_asks_a_person_every_time() {
        use PermissionDecision::{Allow, Ask, Deny};
        let root = std::env::temp_dir()
            .join(format!("haarness-sign-ins-{}", uuid::Uuid::now_v7()))
            .join("Data Folder");
        let project = root.parent().unwrap().join("project");
        std::fs::create_dir_all(root.join("mcp-oauth")).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(root.join("auth.json"), "{}").unwrap();
        std::fs::write(project.join("auth.json"), "{}").unwrap();
        record_credential_store(root.join("auth.json"), false);
        record_credential_store(root.join("mcp-oauth"), true);
        record_credential_files_below(&root.join("cache"), "runtime.json");
        let store = root.join("auth.json");
        // The store, its temporary copies and lock, a file in a folder of
        // them, by any spelling of the path.
        for path in [
            store.clone(),
            root.join("auth.tmp-41-x2Yz"),
            root.join(".auth.json-01a1"),
            root.join("auth.json.lock"),
            root.join("auth.json.unreadable-1763000000000"),
            root.join("cache/runtime.json"),
            root.join("cache/workspaces/01a1/runtime.json"),
            root.join("cache/workspaces/01a1/runtime.tmp-42"),
            root.join("mcp-oauth/server.json"),
            root.join("sub/../AUTH.JSON"),
            PathBuf::from(store.to_string_lossy().to_uppercase()),
        ] {
            assert!(is_credential_store_path(&path), "{}", path.display());
        }
        // Never by name alone: the project's own `auth.json` is a file.
        for path in [
            project.join("auth.json"),
            root.join("auth.json.bak"),
            root.join("mcp-oauth"),
            root.join("runtime.json"),
            project.join("runtime.json"),
            root.join("cache/workspaces/01a1/notes.json"),
            PathBuf::from("auth.json"),
        ] {
            assert!(!is_credential_store_path(&path), "{}", path.display());
        }
        // Through a folder link, too. A link of another name is judged where
        // it leads, which the callers place (a read's resolved path): its
        // own name costs no look at the disk.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&root, project.join("data")).unwrap();
            std::os::unix::fs::symlink(&store, project.join("notes.txt")).unwrap();
            assert!(is_credential_store_path(&project.join("data/auth.json")));
            assert!(!is_credential_store_path(&project.join("notes.txt")));
            assert!(is_credential_store_path(
                &crate::paths::canonicalize(project.join("notes.txt")).unwrap()
            ));
        }
        let mut engine = PermissionEngine::build_defaults();
        engine.set_workspace(&project);
        engine.add_rule(rule("read:*", Allow));
        engine.add_rule(rule("*", Allow));
        engine.approve_always(format!("read:{}", store.display()));
        let mut asked = vec![
            format!("read:{}", store.display()),
            format!("read:../Data Folder/auth.json"),
        ];
        if cfg!(unix) {
            asked.push("read:data/auth.json".into());
        }
        for operation in asked {
            let evaluation = engine.evaluate_detailed(&operation);
            assert_eq!(evaluation.decision, Ask, "{operation}");
            assert!(evaluation.protected, "{operation}");
            assert_eq!(evaluation.matched.as_deref(), Some(CREDENTIAL_READ_RULE));
        }
        assert_eq!(engine.evaluate("read:auth.json"), Allow);
        // A change through the file tools asks the same way.
        engine.add_rule(rule("edit:*", Allow));
        for operation in [
            format!("edit:{}", store.display()),
            format!("write:{}", store.display()),
        ] {
            let evaluation = engine.evaluate_detailed(&operation);
            assert_eq!(evaluation.decision, Ask, "{operation}");
            assert!(evaluation.protected, "{operation}");
            assert_eq!(evaluation.matched.as_deref(), Some(CREDENTIAL_EDIT_RULE));
        }
        assert_eq!(engine.evaluate("edit:auth.json"), Allow);
        // A deny still refuses it.
        engine.add_rule(rule("read:*auth.json", Deny));
        assert_eq!(engine.evaluate(&format!("read:{}", store.display())), Deny);
        std::fs::remove_dir_all(root.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_configuration_file_edit_asks_a_person_unless_a_rule_names_it() {
        let asks = |engine: &PermissionEngine, operation: &str| {
            let evaluation = engine.evaluate_detailed(operation);
            assert_eq!(evaluation.decision, PermissionDecision::Ask, "{operation}");
            assert!(evaluation.protected, "{operation}");
            assert_eq!(evaluation.matched.as_deref(), Some(CONFIG_EDIT_RULE));
        };
        let mut engine = PermissionEngine::build_defaults();
        for operation in [
            "edit:haarness.json",
            "edit:sub/.haarness/haarness.json",
            "edit:/work/project/opencode.jsonc",
            "edit:.haarness/config.toml",
            "edit:./x/../.mcp.json",
        ] {
            asks(&engine, operation);
        }
        // Other files, and reading a configuration file, are unchanged.
        assert_eq!(
            engine.evaluate("edit:src/main.rs"),
            PermissionDecision::Allow
        );
        assert_eq!(
            engine.evaluate("read:haarness.json"),
            PermissionDecision::Allow
        );
        assert!(!engine.evaluate_detailed("edit:src/main.rs").protected);
        // A blanket allow and an "always" answer to another edit leave it asking.
        engine.add_rule(rule("edit:*", PermissionDecision::Allow));
        engine.add_rule(rule("*", PermissionDecision::Allow));
        engine.add_rule(rule("edit:**/*", PermissionDecision::Allow));
        engine.approve_always("edit:*");
        asks(&engine, "edit:haarness.json");
        // A rule naming the file opens it; a deny refuses it.
        engine.add_rule(rule("edit:haarness.json", PermissionDecision::Allow));
        let allowed = engine.evaluate_detailed("edit:haarness.json");
        assert_eq!(allowed.decision, PermissionDecision::Allow);
        assert!(!allowed.protected);
        asks(&engine, "edit:.haarness/haarness.json");
        // An allow for a folder or a file kind does not name the file.
        for broad in [
            "edit:.claude/**",
            "edit:.haarness/**",
            "edit:*.json",
            "edit:*.toml",
        ] {
            engine.add_rule(rule(broad, PermissionDecision::Allow));
        }
        for operation in [
            "edit:.claude/settings.json",
            "edit:.haarness/config.toml",
            "edit:.haarness/haarness.json",
        ] {
            asks(&engine, operation);
        }
        engine.add_rule(rule("edit:*.mcp.json", PermissionDecision::Allow));
        assert_eq!(engine.evaluate("edit:.mcp.json"), PermissionDecision::Allow);
        engine.add_rule(rule("edit:**/haarness.json", PermissionDecision::Allow));
        assert_eq!(
            engine.evaluate("edit:pkg/haarness.json"),
            PermissionDecision::Allow
        );
        // A named allow still counts when a blanket allow comes after it.
        let mut later = PermissionEngine::build_defaults();
        later.add_rule(rule("edit:opencode.json", PermissionDecision::Allow));
        later.add_rule(rule("edit:*", PermissionDecision::Allow));
        assert_eq!(
            later.evaluate("edit:opencode.json"),
            PermissionDecision::Allow
        );
        engine.add_rule(rule("edit:opencode.json", PermissionDecision::Deny));
        let denied = engine.evaluate_detailed("edit:opencode.json");
        assert_eq!(denied.decision, PermissionDecision::Deny);
        assert!(!denied.protected);
        // The plan agent's write ceiling still refuses it outright.
        assert_eq!(
            PermissionEngine::plan_defaults().evaluate("edit:haarness.json"),
            PermissionDecision::Deny
        );
    }

    /// Small local models write the project's files from its folder as if
    /// that were the disk's root: `/src/app.py`, which reads nothing there.
    #[test]
    fn a_path_written_from_the_project_as_the_disks_root_names_the_project_file() {
        let root = std::env::temp_dir().join(format!("haarness-rooted-{}", uuid::Uuid::now_v7()));
        let folder = format!("rooted-{}", uuid::Uuid::now_v7());
        std::fs::create_dir_all(root.join(&folder)).unwrap();
        std::fs::write(root.join(&folder).join("app.py"), "x").unwrap();
        let written = format!("/{folder}/app.py");
        assert_eq!(
            project_rooted_twin(&root, &written, true).as_deref(),
            Some(format!("{folder}/app.py").as_str())
        );
        if cfg!(windows) {
            assert_eq!(
                project_rooted_twin(&root, &format!("\\{folder}\\app.py"), true).as_deref(),
                Some(format!("{folder}/app.py").as_str())
            );
        }
        // A file still to be made goes in the project's folder of that name.
        let new = format!("/{folder}/new.py");
        assert_eq!(project_rooted_twin(&root, &new, true), None);
        assert_eq!(
            project_rooted_twin(&root, &new, false).as_deref(),
            Some(format!("{folder}/new.py").as_str())
        );
        // Nothing of that name in the project either.
        let elsewhere = format!("/{folder}-other/app.py");
        assert_eq!(project_rooted_twin(&root, &elsewhere, false), None);
        // A path that names something stays as written, the project's own too.
        let absolute = root.join(&folder).join("app.py").display().to_string();
        assert_eq!(project_rooted_twin(&root, &absolute, true), None);
        // The disk's root holds the first name (`/tmp`, `/Users`, `C:\\Users`):
        // a real place, though the project holds a folder of that name too.
        let first = std::env::temp_dir()
            .components()
            .find_map(|component| match component {
                Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
                _ => None,
            })
            .unwrap();
        std::fs::create_dir_all(root.join(&first)).unwrap();
        std::fs::write(root.join(&first).join("notes.txt"), "y").unwrap();
        assert_eq!(
            project_rooted_twin(&root, &format!("/{first}/notes.txt"), true),
            None
        );
        // The root alone, a network path, and one climbing out with `..`.
        for value in [
            "/",
            "//server/share/app.py",
            &format!("/{folder}/../../app.py"),
        ] {
            assert_eq!(project_rooted_twin(&root, value, false), None, "{value}");
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_name_finds_the_one_file_that_differs_only_by_no_break_spaces() {
        let root = std::env::temp_dir().join(format!("haarness-twin-{}", uuid::Uuid::now_v7()));
        let shots = root.join("shots");
        std::fs::create_dir_all(&shots).unwrap();
        std::fs::write(shots.join("Shot 1.00.00\u{202f}PM.png"), "a").unwrap();
        std::fs::write(shots.join("Recording\u{a0}2.mov"), "b").unwrap();
        std::fs::write(shots.join("plain name.txt"), "c").unwrap();
        // Written as typed, relative or absolute: the folder part stays as
        // written and the file's own name takes the last part's place.
        assert_eq!(
            no_break_space_twin(&root, "shots/Shot 1.00.00 PM.png").as_deref(),
            Some("shots/Shot 1.00.00\u{202f}PM.png")
        );
        let absolute = shots.join("Recording 2.mov").display().to_string();
        assert_eq!(
            no_break_space_twin(&root, &absolute),
            Some(shots.join("Recording\u{a0}2.mov").display().to_string())
        );
        // A no-break space typed where the file has a plain one.
        assert_eq!(
            no_break_space_twin(&root, "shots/plain\u{202f}name.txt").as_deref(),
            Some("shots/plain name.txt")
        );
        // A name that is there, one with no space, or a folder that is
        // missing find nothing.
        assert_eq!(no_break_space_twin(&root, "shots/plain name.txt"), None);
        assert_eq!(no_break_space_twin(&root, "shots/missing.png"), None);
        assert_eq!(
            no_break_space_twin(&root, "nowhere/Shot 1.00.00 PM.png"),
            None
        );
        // Two files that both fit, or a folder that fits, find nothing.
        std::fs::write(shots.join("Shot 1.00.00\u{a0}PM.png"), "d").unwrap();
        assert_eq!(
            no_break_space_twin(&root, "shots/Shot 1.00.00 PM.png"),
            None
        );
        std::fs::create_dir(shots.join("Album\u{202f}A")).unwrap();
        assert_eq!(no_break_space_twin(&root, "shots/Album A"), None);
        // A folder past the limit is not looked through at all.
        let many = root.join("many");
        std::fs::create_dir(&many).unwrap();
        std::fs::write(many.join("Shot 1.00\u{202f}PM.png"), "e").unwrap();
        for index in 0..3 {
            std::fs::write(many.join(format!("other {index}")), "f").unwrap();
        }
        assert_eq!(
            twin_among(&root, "many/Shot 1.00 PM.png", 4).as_deref(),
            Some("many/Shot 1.00\u{202f}PM.png")
        );
        assert_eq!(twin_among(&root, "many/Shot 1.00 PM.png", 3), None);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn case_folded_path_rules_block_case_variants_without_letting_allows_bypass_asks() {
        let engine = PermissionEngine::new(vec![
            rule("edit:.github/*", PermissionDecision::Deny),
            rule("edit:*/.github/*", PermissionDecision::Deny),
            rule("read:/Work/*", PermissionDecision::Allow),
            rule("read:/work/secret/*", PermissionDecision::Ask),
        ]);
        // Case-folded deny covers alternate letter case (`.GitHub` vs `.github`).
        assert_eq!(
            engine
                .evaluate_passing_over_with_fold(
                    "edit:.GitHub/workflows/ci.yml",
                    &|_| false,
                    PermissionDecision::Ask,
                    true,
                )
                .decision,
            PermissionDecision::Deny
        );
        assert_eq!(
            engine
                .evaluate_passing_over_with_fold(
                    "edit:sub/.GitHub/workflows/ci.yml",
                    &|_| false,
                    PermissionDecision::Ask,
                    true,
                )
                .decision,
            PermissionDecision::Deny
        );
        // Case-folded allow covers alternate letter case when no later ask matches.
        assert_eq!(
            engine
                .evaluate_passing_over_with_fold(
                    "read:/work/readme.md",
                    &|_| false,
                    PermissionDecision::Ask,
                    true,
                )
                .decision,
            PermissionDecision::Allow
        );
        // A case-folded allow must never bypass a later ask rule written in
        // another case for a subdirectory.
        assert_eq!(
            engine
                .evaluate_passing_over_with_fold(
                    "read:/work/SECRET/token.txt",
                    &|_| false,
                    PermissionDecision::Ask,
                    true,
                )
                .decision,
            PermissionDecision::Ask
        );
        // Without case-folding (e.g. Linux), exact case applies.
        assert_eq!(
            engine
                .evaluate_passing_over_with_fold(
                    "read:/work/readme.md",
                    &|_| false,
                    PermissionDecision::Ask,
                    false,
                )
                .decision,
            PermissionDecision::Ask
        );
    }
}

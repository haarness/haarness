use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use haarness_core::{
    CoreError, CoreResult, McpRegistry, SkillRegistry, Tool, ToolContext, ToolDefinition,
    ToolOutput, ToolRegistry,
};
use haarness_language::{FileReport, LanguageService, Operation};
use haarness_protocol::{
    FileDiff, FileDiffStatus, SkillInfo, ThreadId, WorkflowId, WorkflowRun, WorkflowRunAgentStatus,
    WorkflowRunStatus, WorkflowStartRequest,
};
use haarness_scheduler::{CreateSchedule, Scheduler, Trigger, UpdateSchedule};
use haarness_workflows::{
    ExecutorConfig, HostCall, HostError, HostNotice, HostRequestMethod, WorkflowCoordinator,
    WorkflowDialect, WorkflowExecutor, WorkflowHost, WorkflowInvocation,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::io::AsyncWriteExt;

mod text;
mod tolerant;

/// Composition-root port for user-managed skills, plugins, MCP servers, and
/// agent profiles. The server owns provider-facing schemas while the CLI
/// adapter owns platform paths, compatibility discovery, and credential I/O.
#[async_trait]
pub trait ManagementRegistry: Send + Sync {
    async fn prepare(
        &self,
        resource: &str,
        arguments: Value,
        _thread: ThreadId,
    ) -> CoreResult<Value> {
        if resource == "agent_switch" {
            return Err(CoreError::Tool(
                "Agent switch preparation is unavailable".into(),
            ));
        }
        Ok(arguments)
    }
    /// Explicit authenticated client actions; independent of model tool permissions.
    async fn user_request(&self, _resource: &str, _input: Value) -> CoreResult<Value> {
        Err(CoreError::Tool(
            "Client management is unavailable on this server".into(),
        ))
    }

    async fn execute(
        &self,
        resource: &str,
        arguments: Value,
        context: ToolContext,
    ) -> CoreResult<ToolOutput>;
}

const READ_DESCRIPTION: &str = "Read a text, image, PDF, audio, or video file when you already know its path. Binary document/media results are returned as provider-visible attachments instead of base64 text. The path may be workspace-relative or absolute; external paths still require permission. For text, this returns up to 2000 lines from the start by default; one read returns at most 2000 lines or 50 KB, cuts lines longer than 2000 characters, and ends with the offset to read on from when the file goes on. offset is a zero-based line offset and limit is the maximum number of lines; call read again with that offset for later sections. Use grep to locate specific text and glob when the filename is unknown. Use list for directories. Prefer a useful context window over many tiny repeated reads.";
const IMAGE_GENERATE_DESCRIPTION: &str = "Generate exactly one image only when the user explicitly requests an image asset as a deliverable. The optional backend uses HAARNESS_IMAGE_GENERATE_URL, or the OpenAI Images endpoint when OPENAI_API_KEY is configured. Output is saved under .haarness-chat-attachments and returned as provider-visible media. Do not use this for ordinary analysis, diagrams expressible as code, or screenshot inspection.";
const VIDEO_GENERATE_DESCRIPTION: &str = "Generate exactly one video only when the user explicitly requests a video or animation as the deliverable. This optional backend uses HAARNESS_VIDEO_GENERATE_URL and requires a synchronous JSON response containing base64 media. Output is saved under .haarness-chat-attachments and returned as provider-visible media. Never infer video intent from a visual discussion or attachment.";
const MAX_GENERATION_RESPONSE_BYTES: usize = 72 * 1024 * 1024;
const MAX_GENERATED_MEDIA_BYTES: usize = 50 * 1024 * 1024;

const LIST_DESCRIPTION: &str = "List the immediate entries of one directory, sorted by name. This is not recursive. Use glob when you know a filename pattern or need recursive path matching, and grep when you need to search file contents.";

const GLOB_DESCRIPTION: &str = "Find paths by glob pattern within a directory. Supports patterns such as '*.rs' and 'crates/**/*.toml'; path defaults to the workspace. Prefer a concrete path or static directory prefix instead of an unnecessarily broad recursive pattern. Use this for filename discovery, not content search. For a known file or a small set of files, use glob/read directly; reserve task for a genuinely open-ended, multi-step investigation that benefits from independent context.";

const GREP_DESCRIPTION: &str = "Search UTF-8 file contents with a Rust regular expression. path defaults to the workspace. The search respects standard ignore files and returns path:line:text matches. Use this for locating content; use bash with rg only when you need unsupported operations such as match counts or file-type filters. For a known file or a small set of files, use grep/read directly; reserve task for a genuinely open-ended, multi-step investigation that benefits from independent context.";

const WRITE_DESCRIPTION: &str = "Write a complete UTF-8 file, creating missing parent directories and overwriting the target if it exists. Read an existing file first so its current contents and unrelated user changes are understood. Prefer edit or multiedit for existing files; use write for a genuinely new file or an intentional full replacement. Do not proactively create README or other documentation files unless the user requested documentation or the task requires it.";

const EDIT_DESCRIPTION: &str = "Replace exactly one occurrence of old with new in a UTF-8 file. Read the file first and preserve its exact whitespace. The call fails when old is absent or appears more than once, so include enough surrounding context to identify one location. Use multiedit for several edits to one file; use write only for an intentional full-file replacement.";

const MULTIEDIT_DESCRIPTION: &str = "Apply several exact replacements to one UTF-8 file atomically and in order. Every edit is validated against the result of the preceding edit before anything is written. By default old must occur exactly once; set replaceAll=true to replace every occurrence. The whole call fails without changing the file when any edit is invalid.";

const APPLY_PATCH_DESCRIPTION: &str = "Apply a V4A patch envelope across one or more files. Use *** Begin Patch and *** End Patch, with an explicit *** Add File, *** Update File, or *** Delete File header for every operation. Prefix every line of a new file with '+'. Update hunks use @@ locators and must include enough unchanged context to identify exactly one location; use a unique locator instead of a bare brace. *** Move to may follow an Update File header. If verification reports ambiguity, read the region and retry with more context. Prefer this tool for coordinated or multi-file text edits.";

/// The `bash` tool's description on every system.
macro_rules! bash_description {
    () => {
        "Run a terminal command through the workspace shell. Use bash for builds, tests, git, package managers, process inspection, and other terminal operations. Do not use it for ordinary file reading, listing, searching, writing, or editing when read, list, glob, grep, write or edit can express the operation more clearly. Ripgrep (rg) is bundled and available on PATH for searches requiring flags or pipelines beyond the grep/glob tools; no installation is needed. Use workdir instead of 'cd <dir> && ...'. Quote paths containing spaces. timeout is milliseconds, defaults to the configured deadline (normally 120000), and has no fixed upper limit; set 0 for no deadline. Output includes the exit code and combined stdout/stderr. Do not create commits or push unless the user explicitly asks, and do not use destructive git or filesystem operations without clear authorization. Set run_in_background for a command that keeps running or takes minutes, such as a dev server, a file watcher, or a full build or test suite: the call returns at once with the command's id, you keep working, and when it ends a message gives its exit status and the last lines it printed. Meanwhile read its output with bash_output, which can also wait for it, and end it with bash_stop. Keep quick commands, and any command whose result your next step needs, in the foreground, and wait for a background one with bash_output when the answer depends on it. Never start a lasting process with a trailing & or nohup; use run_in_background so Haarness can follow and stop it. A timeout you give limits the whole run, in the background too. In some chats a foreground command that runs long moves to the background by itself; its result then says so and gives its id."
    };
}
/// What the model reads of `bash`, naming the shell it runs in: on Windows
/// Git for Windows' bash, or cmd.exe where Git is not installed. Models
/// otherwise write POSIX shell for cmd.exe (`ls`, `cat`, `mkdir -p`,
/// `2>/dev/null`, heredocs), which it refuses or misreads, and Windows
/// `/switches` for bash, which turns them into paths.
fn bash_description(shell: &haarness_core::agent_shell::AgentShell) -> String {
    use haarness_core::agent_shell::AgentShell;
    let note = match shell {
        AgentShell::Posix => "",
        AgentShell::GitBash(_) => {
            " On this Windows computer commands run in Git Bash (bash from Git for Windows): write POSIX shell; ls, cat, grep, sed, find and the other usual tools are there, and so are Windows programs. Paths may be written C:/Users/name or /c/Users/name. Before it starts a Windows program, this shell turns arguments that look like paths into Windows paths, so write a Windows /switch with two slashes (cmd //c dir, taskkill //F //PID 4321), or put MSYS_NO_PATHCONV=1 before the command."
        }
        AgentShell::Cmd => {
            " On this Windows computer commands run in cmd.exe (Command Prompt), not a POSIX shell, since Git for Windows is not installed: write cmd syntax (dir, type, findstr, copy, move, del, rmdir /s /q, mkdir without -p, set NAME=value and %NAME%, && and ||, double quotes) or run PowerShell with powershell -NoProfile -Command \"...\". POSIX tools such as ls, cat, grep, sed, head, rm, touch and which, heredocs, $(...) and 2>/dev/null do not work there unless the person installed them; paths take backslashes."
        }
    };
    format!("{}{note}", bash_description!())
}

const BASH_OUTPUT_DESCRIPTION: &str = "Follow the shell commands bash started in this chat. With an id it returns what that command printed since your last read of it (at most 30 KB; tail_lines keeps only the last lines), whether it still runs or how it ended, and a cursor to read from later. Without an id it lists the chat's commands with their ids and states. wait_seconds waits up to that long before answering: until the command ends (until=exit, the default), until it prints nothing for quiet_seconds (until=quiet), or until a line matches pattern (until=match); a match is looked for from your last read of that command on, earlier output in that span included. A foreground command's result already holds its output; use this for commands in the background.";

const BASH_STOP_DESCRIPTION: &str = "Stop a shell command bash started in this chat, by its id, with every process it started. By default it is interrupted, then terminated, then killed, with a short grace period between the steps; signal sends that one signal instead (INT, TERM or KILL). Stopping a command that already ended changes nothing. The result gives how it ended and the end of its output.";

const WEBFETCH_DESCRIPTION: &str = "Fetch a fully formed HTTP or HTTPS URL as a read-only operation. HTML is converted to markdown by default; use format='raw' only when the original response body is required. Prefer a more targeted connected tool when one exists for the requested service or data. Large results may be truncated with a path to the full output.";
/// A body larger than this is refused while it is read: a server that sends
/// no Content-Length, or a wrong one, cannot fill memory.
const WEBFETCH_MAX_BYTES: usize = 6 * 1024 * 1024;
/// One fetch, redirects and body included. The tool has no timeout argument
/// (its schema is part of every cached prompt), and a page that never
/// finishes must still end the call.
const WEBFETCH_TIMEOUT: Duration = Duration::from_secs(60);

const QUESTION_DESCRIPTION: &str = "Ask the user one blocking question when a material requirement or decision cannot be resolved from the request, repository, or other available context. Keep the prompt concise and provide mutually exclusive choices when useful. Free-form answers are enabled by default, so do not add an Other or catch-all choice. Set multiple=true only when more than one choice may be selected. If recommending an option, put it first and suffix its label with '(Recommended)'. Do not ask for clarification when a safe, scoped assumption or local inspection can resolve it.";

const TODO_DESCRIPTION: &str = "Replace the current task list for this coding session. Use a task list for a non-trivial multi-step request, multiple user requirements, or when the user explicitly asks for one; skip it for a single straightforward command or purely conversational answer. Keep items specific and actionable, normally with at most one in_progress item. Update statuses as work advances, mark completed work promptly, and cancel items that are no longer needed.";

const TODO_READ_DESCRIPTION: &str = "Read the current task list. Use this before resuming prior multi-step work, when the user asks about progress, or when you are uncertain which tracked step is next. This tool takes no input.";

const SKILL_DESCRIPTION: &str = "Load a specialized Agent Skill and return its full instructions. When the task clearly matches an available skill, load that skill before acting and follow its instructions and referenced resources. Do not invent a name; choose one from the available skills listed below.";

const GET_GOAL_DESCRIPTION: &str = "Get the current goal for this thread, including status, optional token budget, tokens used and remaining, elapsed time, completion criteria, blocker recurrence, and the last reason. Use this to inspect goal progress and evidence before deciding whether update_goal is justified.";

const UPDATE_GOAL_DESCRIPTION: &str = "Update the existing goal. Use this tool only to mark the goal achieved or genuinely blocked. Set status=complete only when the objective and every completion criterion are actually satisfied and no required work remains; do not complete merely because the budget is nearly exhausted or work is stopping. Set status=blocked only when the same blocking condition has repeated for at least three consecutive goal turns and meaningful progress requires user input or an external-state change. A resumed blocked goal starts a fresh blocker audit. Do not use blocked merely because work is hard, slow, uncertain, incomplete, or would benefit from clarification. Pause, resume, budget-limit, and usage-limit transitions are controlled by the user or runtime. Completion requires next_step_question and evidence for every configured criterion. After successful completion, report final token and elapsed-time usage from the structured result.";

const PROPOSE_GOAL_CRITERIA_DESCRIPTION: &str = "Propose completion criteria for the current goal and obtain the user's approval before substantive work. Call this once immediately after a goal is set. Provide 2 to 5 atomic criteria: each is one binary, objectively verifiable check scoped strictly to the objective, without compound and/or conditions. Write the criteria, prompt, and label in the user's conversation language. The user may approve all, keep a subset, or provide custom criteria. If the objective is ambiguous, use question to clarify it before proposing criteria.";

const TASK_DESCRIPTION: &str = "Create or continue a durable child-agent task. \
Usage rules: (1) Multiple task calls emitted in one assistant response already start concurrently, including foreground tasks. Never set background=true merely to parallelize child agents. \
(2) Choose foreground or background based on dependency, not task size. Foreground is the default and waits for the result. Use foreground when the result is needed for the immediate next step or final report, or when no concrete useful non-overlapping parent work remains. \
(3) Background is only for independent sidecar work while the parent has specific useful work on different files and topics. Before setting background=true, identify that distinct parent work. If the parent would inspect the same files or topics, leave background=false. \
(4) Once work is delegated, the parent must not duplicate it. For concurrent sibling tasks, define mutually exclusive file/topic boundaries and tell each child to stay within its assigned scope; if cross-scope evidence is needed, the child should report that dependency for the parent to reconcile instead of auditing a sibling's scope. For a broad audit, split distinct scopes across foreground task calls in one response, wait for their concurrently produced results, and synthesize directly from those reports. Do not launch background audits and then run a third general audit with parent read, grep, glob, or bash calls. After children return, do not re-read every delegated file or repeat their searches merely for reassurance. Inspect a specific delegated location only when a report lacks evidence required for the answer or two reports conflict, and keep that validation narrowly targeted. Cross-cutting tests that validate the combined conclusion are allowed. Read-only work does not imply background. \
(5) A background result is delivered automatically. Do not sleep, poll, or claim the dependent work is complete before delivery. Do not use background for overlapping writes or work likely to require interactive clarification or permissions. \
Examples: For 'audit authentication and dependencies, then report all findings', launch distinct foreground tasks together and wait; do not audit those scopes in the parent. For 'investigate API compatibility and review unrelated UI behavior', the API investigation may run with background=true while the parent reviews UI. For 'find the crash cause, then implement the fix', use foreground because the cause is required for the next step. \
Omit task_id for each independent assignment, including separate scopes in a parallel audit. Reusing one task_id never creates separate agents: pass it only to continue that exact child session; when it is still running, the new prompt is queued into the same background child. Background tasks are process-local but their child thread and transcript are durable.";

const TASK_BACKGROUND_DESCRIPTION: &str = "Run asynchronously and return immediately. Defaults to false. Multiple task calls in one assistant response already run concurrently with background=false, so never enable this merely for parallelism. Set true only for independent sidecar work when the parent has concrete useful non-overlapping work on different files and topics before the result arrives. Leave false when the result is needed for the immediate next step or final report, when the parent would inspect the same scope, or when clarification or permissions may be needed. For broad audits, launch distinct foreground task calls together, wait, and synthesize directly from their reports. Do not routinely re-read delegated files after completion; only validate a specific location when evidence is missing or reports conflict. Completion is delivered automatically; do not sleep or poll for it.";

pub struct NativeToolRegistry {
    tools: HashMap<String, Arc<dyn Tool>>,
    mcp: Option<Arc<dyn McpRegistry>>,
    /// Shared by every built-in `read` so nested instruction files are
    /// attached once per thread.
    instructions: Arc<InstructionDiscovery>,
}
impl NativeToolRegistry {
    /// Also attach `CLAUDE.md`-family files during lazy instruction
    /// discovery (`compatibility.claude_code.instructions`). Off by default.
    #[must_use]
    pub fn with_claude_instructions(self, enabled: bool) -> Self {
        self.instructions
            .claude
            .store(enabled, std::sync::atomic::Ordering::Relaxed);
        self
    }
    #[must_use]
    pub fn new(workspace: PathBuf) -> Self {
        Self::build(workspace, None, None, Vec::new())
    }
    /// MCP projection plus a skill registry whose discovered catalog is
    /// embedded into the `skill` tool description, without workflows or
    /// scheduling: what tests compose.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn with_extras(
        workspace: PathBuf,
        mcp: Option<Arc<dyn McpRegistry>>,
        skills: Option<Arc<dyn SkillRegistry>>,
        skill_infos: Vec<SkillInfo>,
    ) -> Self {
        Self::build(workspace, mcp, skills, skill_infos)
    }
    /// The composition plus the model-facing `workflow` tool.
    fn with_workflows(
        workspace: PathBuf,
        mcp: Option<Arc<dyn McpRegistry>>,
        skills: Option<Arc<dyn SkillRegistry>>,
        skill_infos: Vec<SkillInfo>,
        workflows: Arc<WorkflowCoordinator>,
    ) -> Self {
        let mut registry = Self::build(workspace.clone(), mcp, skills, skill_infos);
        let tool: Arc<dyn Tool> = Arc::new(WorkflowTool {
            coordinator: workflows,
        });
        registry.tools.insert(tool.definition().name.clone(), tool);
        registry
    }
    /// Complete application composition with durable native scheduling. The
    /// scheduler stays outside core; its tool delegates execution back to the
    /// installed CLI, which enters through the ordinary authenticated server.
    #[must_use]
    pub fn with_workflows_and_scheduler(
        workspace: PathBuf,
        mcp: Option<Arc<dyn McpRegistry>>,
        skills: Option<Arc<dyn SkillRegistry>>,
        skill_infos: Vec<SkillInfo>,
        workflows: Arc<WorkflowCoordinator>,
        scheduler: Scheduler,
        trust_project: bool,
    ) -> Self {
        let mut registry =
            Self::with_workflows(workspace.clone(), mcp, skills, skill_infos, workflows);
        let tool: Arc<dyn Tool> = Arc::new(ScheduleTool {
            workspace,
            scheduler,
            trust_project,
        });
        registry.tools.insert(tool.definition().name.clone(), tool);
        registry
    }

    /// Add local/global configuration managers supplied by the composition
    /// root. Keeping this separate avoids widening the stable registry
    /// constructors used by embedders.
    #[must_use]
    pub fn with_management(mut self, management: Arc<dyn ManagementRegistry>) -> Self {
        for workspace in [false, true] {
            let tool: Arc<dyn Tool> = Arc::new(crate::cloud_tools::CloudTool::new(
                workspace,
                management.clone(),
            ));
            self.tools.insert(tool.definition().name.clone(), tool);
        }
        let chat: Arc<dyn Tool> = Arc::new(crate::cloud_tools::CloudChatTool(management.clone()));
        self.tools.insert(chat.definition().name.clone(), chat);
        let schedule: Arc<dyn Tool> =
            Arc::new(crate::cloud_tools::CloudScheduleTool(management.clone()));
        self.tools
            .insert(schedule.definition().name.clone(), schedule);
        for kind in ManagementKind::ALL {
            let tool: Arc<dyn Tool> = Arc::new(ManagementTool {
                kind,
                registry: management.clone(),
            });
            self.tools.insert(tool.definition().name.clone(), tool);
        }
        self
    }

    /// Attach post-edit formatting/diagnostics and the model-facing LSP query
    /// tool without changing the stable constructors used by embedders. Paths
    /// resolve where each call works (`ToolContext::workspace`).
    #[must_use]
    pub fn with_language(mut self, language: Arc<LanguageService>) -> Self {
        for name in ["read", "write", "edit", "multiedit", "apply_patch"] {
            let Some(inner) = self.tools.remove(name) else {
                continue;
            };
            let tool: Arc<dyn Tool> = Arc::new(LanguageAwareTool {
                name,
                language: Arc::clone(&language),
                inner,
            });
            self.tools.insert(name.into(), tool);
        }
        let tool: Arc<dyn Tool> = Arc::new(LspTool { language });
        self.tools.insert(tool.definition().name.clone(), tool);
        self
    }

    /// Add tools the composition root builds itself (computer use). A tool
    /// whose `offered()` is false stays registered but out of the list.
    #[must_use]
    pub fn with_tools(mut self, tools: Vec<Arc<dyn Tool>>) -> Self {
        for tool in tools {
            self.tools.insert(tool.definition().name.clone(), tool);
        }
        self
    }

    #[must_use]
    pub fn with_browser(mut self, broker: Arc<crate::browser::BrowserBroker>) -> Self {
        for tool in crate::browser::tools(broker) {
            self.tools.insert(tool.definition().name.clone(), tool);
        }
        self.tools.insert("execute".into(), Arc::new(ExecuteTool));
        self
    }

    fn build(
        workspace: PathBuf,
        mcp: Option<Arc<dyn McpRegistry>>,
        skills: Option<Arc<dyn SkillRegistry>>,
        skill_infos: Vec<SkillInfo>,
    ) -> Self {
        let mut tools = HashMap::new();
        let skill_catalog: Arc<str> = Arc::from(skill_catalog_text(&skill_infos));
        let instructions = Arc::new(InstructionDiscovery::default());
        for kind in [
            Kind::Read,
            Kind::ImageGenerate,
            Kind::VideoGenerate,
            Kind::List,
            Kind::Glob,
            Kind::Grep,
            Kind::Write,
            Kind::Edit,
            Kind::MultiEdit,
            Kind::ApplyPatch,
            Kind::Bash,
            Kind::BashOutput,
            Kind::BashStop,
            Kind::WebFetch,
            Kind::Question,
            Kind::Todo,
            Kind::TodoWrite,
            Kind::TodoRead,
            Kind::Skill,
            Kind::Task,
            Kind::GetGoal,
            Kind::UpdateGoal,
            Kind::ProposeGoalCriteria,
        ] {
            let tool: Arc<dyn Tool> = Arc::new(BuiltinTool {
                kind,
                client: web_client(),
                skills: skills.clone(),
                skill_catalog: skill_catalog.clone(),
                instructions: instructions.clone(),
            });
            tools.insert(tool.definition().name.clone(), tool);
        }
        let preview: Arc<dyn Tool> = Arc::new(crate::preview::PreviewTool(workspace.clone()));
        tools.insert("preview".into(), preview);
        let batch: Arc<dyn Tool> = Arc::new(BatchTool);
        tools.insert(batch.definition().name.clone(), batch);
        if mcp.is_some() {
            let execute: Arc<dyn Tool> = Arc::new(ExecuteTool);
            tools.insert(execute.definition().name.clone(), execute);
        }
        Self {
            tools,
            mcp,
            instructions,
        }
    }
}

/// Lazily discovered instruction files: when `read` returns a file inside a
/// workspace subdirectory, every `AGENTS.md` (and, under Claude Code
/// compatibility, `CLAUDE.md`-family file) between that directory and the
/// workspace root that the system prompt does not already carry is appended
/// to the result, once while the model can see it: in an agent's turn the
/// turn says what is in view, so a file compaction or an undo took out of
/// the conversation comes back with the next read; elsewhere, once per
/// thread. Such a file is judged where it really is: one a link leads out of
/// the project that is not a Markdown note of the person, a secret or sign-in file,
/// one the chat's `read` rules deny and one over 40 KiB are left out (see
/// [`haarness_core::instructions::nested_left_out`]), and the log warns so
/// once for each.
#[derive(Default)]
struct InstructionDiscovery {
    claude: std::sync::atomic::AtomicBool,
    loaded: parking_lot::Mutex<
        HashMap<haarness_protocol::ThreadId, std::collections::HashSet<PathBuf>>,
    >,
    /// The files left out so far, each logged once.
    left_out: parking_lot::Mutex<std::collections::HashSet<PathBuf>>,
}

/// Nested instruction files in view at once before discovery stops.
const NESTED_INSTRUCTION_LIMIT: usize = 20;

impl InstructionDiscovery {
    fn attach(
        &self,
        output: &mut ToolOutput,
        file: &Path,
        workspace: &Path,
        thread: haarness_protocol::ThreadId,
        in_context: Option<haarness_core::instructions::InContext>,
        rules: impl FnOnce() -> Option<haarness_core::PermissionEngine>,
    ) {
        let claude = self.claude.load(std::sync::atomic::Ordering::Relaxed);
        let candidates = haarness_core::instructions::nested(file, workspace, claude);
        if candidates.is_empty() {
            return;
        }
        let rules = rules();
        let personal = haarness_core::instructions::personal_folders(
            haarness_core::global_config_dir().as_deref(),
            haarness_protocol::home_dir().as_deref(),
        );
        let denied = |path: &Path| {
            rules
                .as_ref()
                .is_some_and(|rules| {
                    rules.evaluate(&format!("read:{}", path.display()))
                        == haarness_core::PermissionDecision::Deny
                })
                .then_some("a read rule denies it")
        };
        let mut turn_view;
        let mut loaded;
        let seen = if let Some(view) = &in_context {
            turn_view = view.lock();
            &mut *turn_view
        } else {
            loaded = self.loaded.lock();
            loaded.entry(thread).or_default()
        };
        let mut attached = Vec::new();
        let mut resolved = Vec::new();
        for candidate in candidates {
            if seen.len() >= NESTED_INSTRUCTION_LIMIT {
                break;
            }
            let key = haarness_core::paths::canonicalize(&candidate)
                .unwrap_or_else(|_| candidate.clone());
            if seen.contains(&key) {
                continue;
            }
            seen.insert(key.clone());
            if let Some(reason) = haarness_core::instructions::nested_left_out(
                &candidate, workspace, &personal, &denied,
            ) {
                if self.left_out.lock().insert(key.clone()) {
                    tracing::warn!(
                        path = %candidate.display(),
                        reason,
                        "read did not attach an instruction file"
                    );
                }
                continue;
            }
            // Read where it really is, the file just judged.
            let Some(content) = haarness_core::instructions::read_small(&key) else {
                continue;
            };
            if content.contains('\0') || content.trim().is_empty() {
                continue;
            }
            let source = candidate.display().to_string();
            output.text.push_str("\n\n");
            output
                .text
                .push_str(&haarness_core::instructions::segment(&source, &content));
            attached.push(source);
            resolved.push(key.display().to_string());
        }
        if attached.is_empty() {
            return;
        }
        // With the files they resolve to, as `seen` keys them, so a later
        // round tells what is in view without touching the disk.
        match output.metadata.as_object_mut() {
            Some(metadata) => {
                metadata.insert("loaded".into(), json!(attached));
                metadata.insert("loadedResolved".into(), json!(resolved));
            }
            None => output.metadata = json!({ "loaded": attached, "loadedResolved": resolved }),
        }
    }
}

struct BatchTool;

#[async_trait]
impl Tool for BatchTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "batch".into(),
            description: "Execute up to 25 independent tool calls in one round trip. Consecutive read-only calls and task delegations run concurrently (child agents are bounded by execution.subagent_concurrency); mutations remain ordering barriers. Every nested call still passes through normal availability, hook, permission, cancellation, and snapshot checks. Results are returned in input order and one failure does not hide the others. batch and execute cannot be nested.".into(),
            input_schema: json!({
                "type":"object",
                "properties":{"tool_calls":{"type":"array","minItems":1,"maxItems":25,"items":{"type":"object","properties":{
                    "tool":{"type":"string","minLength":1,"description":"Use the tool's exact name, for example list or glob, without a functions. prefix."},
                    "parameters":{"type":"object"}
                },"required":["tool","parameters"],"additionalProperties":false}}},
                "required":["tool_calls"],
                "additionalProperties":false
            }),
        }
    }

    fn side_effectful(&self) -> bool {
        true
    }

    fn side_effectful_for(&self, arguments: &Value) -> bool {
        arguments
            .get("tool_calls")
            .and_then(Value::as_array)
            .is_some_and(|calls| {
                calls.iter().any(|call| {
                    matches!(
                        call.get("tool")
                            .and_then(Value::as_str)
                            .map(|name| name.strip_prefix("functions.").unwrap_or(name)),
                        Some(
                            "write"
                                | "edit"
                                | "multiedit"
                                | "apply_patch"
                                | "bash"
                                | "image_generate"
                                | "video_generate"
                        )
                    )
                })
            })
    }

    async fn execute(&self, arguments: Value, context: ToolContext) -> CoreResult<ToolOutput> {
        let calls = arguments
            .get("tool_calls")
            .and_then(Value::as_array)
            .filter(|calls| !calls.is_empty() && calls.len() <= 25)
            .ok_or_else(|| CoreError::Invalid("tool_calls must contain 1 to 25 entries".into()))?;
        let invoker = context
            .invoker
            .ok_or_else(|| CoreError::Tool("batch requires an active agent turn".into()))?;
        let parsed = calls
            .iter()
            .map(|call| {
                let name = invoker.resolve_name(string(call, "tool")?);
                let parameters = call
                    .get("parameters")
                    .filter(|value| value.is_object())
                    .cloned()
                    .ok_or_else(|| CoreError::Invalid("parameters must be an object".into()))?;
                let mutation = if matches!(name.as_str(), "batch" | "execute") {
                    Err(CoreError::Invalid(format!(
                        "{name} cannot be invoked from batch"
                    )))
                } else {
                    invoker.side_effectful_for(&name, &parameters)
                };
                Ok((name, parameters, mutation))
            })
            .collect::<CoreResult<Vec<_>>>()?;
        let invoke = |(name, parameters, check): (String, Value, CoreResult<bool>)| {
            let invoker = Arc::clone(&invoker);
            async move {
                let result = match check {
                    Ok(_) => invoker.invoke(&name, parameters).await,
                    Err(error) => {
                        invoker.skip_call();
                        Err(error)
                    }
                };
                batch_result(&name, result)
            }
        };
        let mut results = Vec::new();
        let mut pending = parsed.into_iter().peekable();
        while let Some(call) = pending.next() {
            if invoker.parallel_safe(&call.0, &call.1) {
                let mut group = vec![call];
                while group.len() < context.execution.read_parallelism
                    && pending
                        .peek()
                        .is_some_and(|call| invoker.parallel_safe(&call.0, &call.1))
                {
                    group.push(pending.next().expect("peeked call"));
                }
                results.extend(futures::future::join_all(group.into_iter().map(&invoke)).await);
            } else {
                results.push(invoke(call).await);
            }
        }
        let failures = results
            .iter()
            .filter(|result| result.get("error").is_some())
            .count();
        let metadata = json!({"results":results,"failures":failures});
        Ok(ToolOutput {
            text: serde_json::to_string_pretty(&metadata).map_err(tool_error)?,
            metadata,
        })
    }
}

fn batch_result(name: &str, result: CoreResult<ToolOutput>) -> Value {
    match result {
        Ok(output) => json!({"tool":name,"output":output.text,"metadata":output.metadata}),
        // A step Auto's reviewer refused keeps its note, as a call of its own
        // does, so clients tell it from a failure or a person's reject.
        Err(CoreError::ReviewBlocked(review)) => json!({
            "tool": name,
            "error": CoreError::ReviewBlocked(review.clone()).to_string(),
            "metadata": {"review": review},
        }),
        Err(error) => json!({"tool":name,"error":error.to_string()}),
    }
}

struct ExecuteTool;

#[async_trait]
impl Tool for ExecuteTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "execute".into(),
            description: "Run confined JavaScript to orchestrate MCP and browser tools without exposing shell, filesystem, network, environment, eval, native modules, agents, or nested workflows. The code body may use await tool(\"mcp__server__name\", args), parallel([...]), and pipeline(...), and must return a JSON-serializable value. Only MCP-prefixed and browser-prefixed tools are accepted, normal Haarness permission/hooks remain in force, execution uses configured time and call budgets (normally 60 seconds and 100 calls), and execute cannot recurse.".into(),
            input_schema: json!({
                "type":"object",
                "properties":{"code":{"type":"string","minLength":1}},
                "required":["code"],
                "additionalProperties":false
            }),
        }
    }

    fn side_effectful(&self) -> bool {
        true
    }

    async fn execute(&self, arguments: Value, context: ToolContext) -> CoreResult<ToolOutput> {
        let code = string(&arguments, "code")?;
        if context.execution.code_max_source_bytes > 0
            && code.len() > context.execution.code_max_source_bytes
        {
            return Err(CoreError::Invalid(
                "code exceeds configured source limit".into(),
            ));
        }
        let invoker = context
            .invoker
            .ok_or_else(|| CoreError::Tool("execute requires an active agent turn".into()))?;
        let source = format!("export const meta = {{ name: 'mcp-code-mode' }};\n{code}");
        let mut invocation =
            WorkflowInvocation::new(format!("code-{}", uuid::Uuid::now_v7()), source);
        invocation.dialect = WorkflowDialect::ClaudePortable;
        invocation.timeout = (context.execution.code_timeout_ms > 0)
            .then(|| Duration::from_millis(context.execution.code_timeout_ms));
        let executor = WorkflowExecutor::new(ExecutorConfig {
            execution_timeout: invocation.timeout,
            max_source_bytes: if context.execution.code_max_source_bytes == 0 {
                usize::MAX
            } else {
                context.execution.code_max_source_bytes
            },
            max_pending_requests: 100,
            ..ExecutorConfig::default()
        });
        let host = Arc::new(McpCodeHost {
            invoker,
            calls: std::sync::atomic::AtomicUsize::new(0),
            max_calls: context.execution.code_max_calls,
        });
        let value = executor
            .execute(invocation, host, context.cancel)
            .await
            .map_err(|error| CoreError::Tool(format!("code mode failed: {error}")))?
            .value
            .unwrap_or(Value::Null);
        // A script hands back whole texts, so what it returns is cut for
        // the model as an MCP tool's text is: a string as itself, so a long
        // one reads back by line, and anything else as JSON laid out (as
        // indenting bounds a server's), or on one line when only that fits.
        let mut cut = match &value {
            Value::String(text) => {
                cut_mcp_text(text.clone(), &tool_output_dir(), false)
                    .await?
                    .0
            }
            value => {
                let compact = serde_json::to_string(value).map_err(tool_error)?;
                let laid_out = indent_json(&compact);
                if within_tool_output_limits(&laid_out) {
                    output(laid_out)
                } else if within_tool_output_limits(&compact) {
                    output(compact)
                } else {
                    cut_laid_out(&laid_out, &tool_output_dir(), false).await.0
                }
            }
        };
        let mut metadata = match cut.metadata {
            Value::Object(object) => object,
            _ => serde_json::Map::new(),
        };
        metadata.insert("result".into(), value);
        cut.metadata = Value::Object(metadata);
        Ok(cut)
    }
}

struct McpCodeHost {
    invoker: Arc<dyn haarness_core::ToolInvoker>,
    calls: std::sync::atomic::AtomicUsize,
    max_calls: usize,
}

#[async_trait]
impl WorkflowHost for McpCodeHost {
    async fn notice(&self, _notice: HostNotice) -> Result<(), HostError> {
        Ok(())
    }

    async fn request(&self, call: HostCall) -> Result<Option<Value>, HostError> {
        if call.method != HostRequestMethod::Tool {
            return Err(HostError::new(
                "code mode permits MCP and browser tool calls only",
            ));
        }
        let count = self
            .calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        if self.max_calls > 0 && count > self.max_calls {
            return Err(HostError::new(format!(
                "code mode exceeded {} tool calls",
                self.max_calls
            )));
        }
        let name = call
            .params
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| HostError::new("tool name is required"))?;
        if !haarness_core::code_can_call(name) {
            return Err(HostError::new(
                "code mode permits only mcp__-prefixed and browser_-prefixed tools",
            ));
        }
        let arguments = call
            .params
            .get("args")
            .filter(|value| value.is_object())
            .cloned()
            .unwrap_or_else(|| json!({}));
        let script = ScriptCall::new();
        let output = script
            .run(self.invoker.invoke(name, arguments))
            .await
            .map_err(|error| HostError::new(error.to_string()))?;
        // A call of a script is never shown to the model, so the file the
        // cut text names is read by nothing else once the script has it.
        if let Some((text, metadata, file)) = take_whole_mcp_output(&script, &output).await {
            if let Some(file) = file {
                let _ = tokio::fs::remove_file(file).await;
            }
            return Ok(Some(json!({"text":text,"metadata":metadata})));
        }
        Ok(Some(json!({"text":output.text,"metadata":output.metadata})))
    }
}

struct LanguageAwareTool {
    name: &'static str,
    language: Arc<LanguageService>,
    inner: Arc<dyn Tool>,
}

#[async_trait]
impl Tool for LanguageAwareTool {
    fn parallel_safe(&self, arguments: &Value) -> bool {
        self.inner.parallel_safe(arguments)
    }
    fn validation_schema(&self) -> Value {
        self.inner.validation_schema()
    }

    fn definition(&self) -> ToolDefinition {
        self.inner.definition()
    }

    fn side_effectful(&self) -> bool {
        self.inner.side_effectful()
    }

    fn side_effectful_for(&self, arguments: &Value) -> bool {
        self.inner.side_effectful_for(arguments)
    }

    async fn execute(&self, arguments: Value, context: ToolContext) -> CoreResult<ToolOutput> {
        if self.name == "read" {
            let output = self
                .inner
                .execute(arguments.clone(), context.clone())
                .await?;
            if let Some(file) = arguments
                .get("path")
                .and_then(Value::as_str)
                .and_then(|path| language_path(&context.workspace, path))
            {
                let language = Arc::clone(&self.language);
                let cancel = context.cancel.clone();
                let root = context.workspace.clone();
                tokio::spawn(async move { language.touch(&file, &root, &cancel).await });
            }
            return Ok(output);
        }

        // The files stay locked through the formatter, which rewrites them
        // in place, so a parallel change is not undone by it.
        let locks = crate::file_lock::lock(
            lock_paths(self.name, &arguments, &context.workspace),
            &context.cancel,
        )
        .await?;
        let paths = mutation_paths(self.name, &arguments)
            .into_iter()
            .filter_map(|path| {
                language_path(&context.workspace, &path).map(|resolved| (path, resolved))
            })
            .collect::<Vec<_>>();
        let mut before = Vec::with_capacity(paths.len());
        for (path, resolved) in &paths {
            before.push((
                path.clone(),
                resolved.clone(),
                existing_diff_body(resolved).await,
            ));
        }
        let mut output =
            crate::file_lock::holding(self.inner.execute(arguments, context.clone())).await?;
        let reports = self
            .language
            .format_files(
                paths.iter().map(|(_, path)| path.clone()).collect(),
                &context.workspace,
                context.cancel.clone(),
            )
            .await;
        refresh_formatted_diffs(&mut output, before).await;
        // Language servers are asked without holding the files.
        drop(locks);
        let reports = self
            .language
            .diagnose_files(reports, &context.workspace, context.cancel.clone())
            .await;
        append_language_report(&mut output, &context.workspace, &reports);
        Ok(output)
    }
}

struct LspTool {
    language: Arc<LanguageService>,
}

#[async_trait]
impl Tool for LspTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "lsp".into(),
            description: "Query a configured language server for definitions, references, hover information, symbols, implementations, or call hierarchy. filePath may be workspace-relative or absolute. line and character are 1-based, as shown in editors. Read the file first when you need surrounding source context.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "operation": {
                        "type": "string",
                        "enum": ["goToDefinition", "findReferences", "hover", "documentSymbol", "workspaceSymbol", "goToImplementation", "prepareCallHierarchy", "incomingCalls", "outgoingCalls"]
                    },
                    "filePath": {"type": "string", "description": "Workspace-relative or absolute source file path."},
                    "line": {"type": "integer", "minimum": 1, "description": "One-based source line."},
                    "character": {"type": "integer", "minimum": 1, "description": "One-based character offset."}
                },
                "required": ["operation", "filePath", "line", "character"],
                "additionalProperties": false
            }),
        }
    }

    fn side_effectful(&self) -> bool {
        false
    }

    async fn execute(&self, arguments: Value, context: ToolContext) -> CoreResult<ToolOutput> {
        let operation = match string(&arguments, "operation")? {
            "goToDefinition" => Operation::Definition,
            "findReferences" => Operation::References,
            "hover" => Operation::Hover,
            "documentSymbol" => Operation::DocumentSymbols,
            "workspaceSymbol" => Operation::WorkspaceSymbols,
            "goToImplementation" => Operation::Implementation,
            "prepareCallHierarchy" => Operation::PrepareCallHierarchy,
            "incomingCalls" => Operation::IncomingCalls,
            "outgoingCalls" => Operation::OutgoingCalls,
            operation => {
                return Err(CoreError::Invalid(format!(
                    "unknown LSP operation: {operation}"
                )));
            }
        };
        let requested = string(&arguments, "filePath")?;
        let file = haarness_core::resolve_permission_path(&context.workspace, requested);
        let root = haarness_core::paths::canonicalize(&context.workspace)
            .unwrap_or_else(|_| context.workspace.clone());
        if !file.starts_with(root)
            && !in_temp_folder(&file, &context)
            && !context.authorized_external_paths.contains(&file)
        {
            return Err(CoreError::Invalid(
                "LSP path is outside the workspace and was not authorized".into(),
            ));
        }
        if !file.is_file() {
            return Err(CoreError::NotFound(format!("file {}", file.display())));
        }
        let line = required_u32(&arguments, "line")?.saturating_sub(1);
        let character = required_u32(&arguments, "character")?.saturating_sub(1);
        let result = self
            .language
            .query(
                operation,
                &file,
                &context.workspace,
                line,
                character,
                None,
                &context.cancel,
            )
            .await
            .map_err(CoreError::Tool)?;
        Ok(ToolOutput {
            text: serde_json::to_string_pretty(&result).map_err(tool_error)?,
            metadata: json!({"result": result}),
        })
    }
}

fn required_u32(arguments: &Value, name: &str) -> CoreResult<u32> {
    arguments
        .get(name)
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .filter(|value| *value > 0)
        .ok_or_else(|| CoreError::Invalid(format!("{name} must be a positive integer")))
}

fn language_path(workspace: &Path, requested: &str) -> Option<PathBuf> {
    let workspace =
        haarness_core::paths::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    let resolved = haarness_core::resolve_permission_path(&workspace, requested);
    resolved.starts_with(&workspace).then_some(resolved)
}

/// The files a call of a file-changing tool locks: each path it changes,
/// where it really leads.
fn lock_paths(tool: &str, arguments: &Value, workspace: &Path) -> Vec<PathBuf> {
    mutation_paths(tool, arguments)
        .iter()
        .map(|path| haarness_core::resolve_permission_path(workspace, path))
        .collect()
}

fn mutation_paths(tool: &str, arguments: &Value) -> Vec<String> {
    if matches!(tool, "write" | "edit" | "multiedit") {
        return arguments
            .get("path")
            .and_then(Value::as_str)
            .map_or_else(Vec::new, |path| vec![path.to_owned()]);
    }
    if tool != "apply_patch" {
        return Vec::new();
    }
    let Some(input) = arguments.get("input").and_then(Value::as_str) else {
        return Vec::new();
    };
    let Ok(operations) = haarness_core::patch::parse_patch(input) else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    for operation in operations {
        match operation {
            haarness_core::patch::FileOp::Add { path, .. }
            | haarness_core::patch::FileOp::Delete { path }
            | haarness_core::patch::FileOp::Update {
                path,
                move_to: None,
                ..
            } => paths.push(path),
            haarness_core::patch::FileOp::Update {
                path,
                move_to: Some(target),
                ..
            } => {
                paths.push(path);
                paths.push(target);
            }
        }
    }
    paths.sort();
    paths.dedup();
    paths
}

async fn refresh_formatted_diffs(
    output: &mut ToolOutput,
    before: Vec<(String, PathBuf, ExistingDiffBody)>,
) {
    let mut replacements = HashMap::new();
    for (requested, path, before) in before {
        let read = tokio::fs::read(&path).await.and_then(|bytes| {
            text::decode(&bytes)
                .map(|(text, _)| text.into_owned())
                .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidData))
        });
        let replacement = match read {
            Ok(after) => match &before {
                ExistingDiffBody::Text(previous) if previous == &after => None,
                _ => Some(replacement_diff(&requested, before, &after)),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => match before {
                ExistingDiffBody::Missing => None,
                before => Some(deletion_diff(&requested, before)),
            },
            Err(_) => continue,
        };
        replacements.insert(requested, replacement);
    }
    let Some(diffs) = output
        .metadata
        .get_mut("diffs")
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    let mut refreshed = Vec::with_capacity(diffs.len());
    for diff in diffs.drain(..) {
        let Some(file) = diff.get("file").and_then(Value::as_str) else {
            refreshed.push(diff);
            continue;
        };
        match replacements.remove(file) {
            Some(Some(replacement)) => refreshed.push(json!(replacement)),
            Some(None) => {}
            None => refreshed.push(diff),
        }
    }
    *diffs = refreshed;
}

fn append_language_report(output: &mut ToolOutput, workspace: &Path, reports: &[FileReport]) {
    let mut lines = Vec::new();
    let workspace =
        haarness_core::paths::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    for report in reports {
        let file = report
            .file
            .strip_prefix(&workspace)
            .unwrap_or(&report.file)
            .display();
        if !report.formatted_by.is_empty() {
            lines.push(format!(
                "Formatted {file} with {}.",
                report.formatted_by.join(", ")
            ));
        }
        for warning in &report.warnings {
            lines.push(format!("Language tooling warning for {file}: {warning}"));
        }
        for diagnostic in report.diagnostics.iter().take(50) {
            let severity = match diagnostic.severity {
                Some(1) => "error",
                Some(2) => "warning",
                Some(3) => "information",
                Some(4) => "hint",
                _ => "diagnostic",
            };
            let source = diagnostic.source.as_deref().unwrap_or(&diagnostic.server);
            let message = diagnostic.message.replace(['\r', '\n'], " ");
            lines.push(format!(
                "{file}:{}:{} [{severity}] {source}: {message}",
                diagnostic.range.start.line + 1,
                diagnostic.range.start.character + 1
            ));
        }
    }
    if !lines.is_empty() {
        output.text.push_str("\n\n");
        output.text.push_str(&lines.join("\n"));
    }
    match &mut output.metadata {
        Value::Object(metadata) => {
            metadata.insert("language".into(), json!(reports));
        }
        metadata => *metadata = json!({"language": reports}),
    }
}

#[derive(Clone, Copy)]
enum ManagementKind {
    Marketplace,
    Capabilities,
    Skill,
    Plugin,
    Mcp,
    Agent,
    Command,
    MemoryList,
    MemoryRead,
    MemorySearch,
    MemorySave,
    MemoryDelete,
    TaskAbort,
    SessionManage,
    SessionRename,
    SessionMessage,
    SessionWait,
    AgentSwitch,
}

impl ManagementKind {
    const ALL: [Self; 18] = [
        Self::Marketplace,
        Self::Capabilities,
        Self::Skill,
        Self::Plugin,
        Self::Mcp,
        Self::Agent,
        Self::Command,
        Self::MemoryList,
        Self::MemoryRead,
        Self::MemorySearch,
        Self::MemorySave,
        Self::MemoryDelete,
        Self::TaskAbort,
        Self::SessionManage,
        Self::SessionRename,
        Self::SessionMessage,
        Self::SessionWait,
        Self::AgentSwitch,
    ];

    fn resource(self) -> &'static str {
        match self {
            Self::Marketplace => "marketplace",
            Self::Capabilities => "capabilities",
            Self::Skill => "skill",
            Self::Plugin => "plugin",
            Self::Mcp => "mcp",
            Self::Agent => "agent",
            Self::Command => "command",
            Self::MemoryList => "memory_list",
            Self::MemoryRead => "memory_read",
            Self::MemorySearch => "memory_search",
            Self::MemorySave => "memory_save",
            Self::MemoryDelete => "memory_delete",
            Self::TaskAbort => "task_abort",
            Self::SessionManage => "session_manage",
            Self::SessionRename => "session_rename",
            Self::SessionMessage => "session_message",
            Self::SessionWait => "session_wait",
            Self::AgentSwitch => "agent_switch",
        }
    }
}

struct ManagementTool {
    kind: ManagementKind,
    registry: Arc<dyn ManagementRegistry>,
}

#[async_trait]
impl Tool for ManagementTool {
    async fn prepare_arguments(
        &self,
        arguments: Value,
        thread: ThreadId,
        cancel: tokio_util::sync::CancellationToken,
    ) -> CoreResult<Value> {
        tokio::select! {
            () = cancel.cancelled() => Err(CoreError::Cancelled),
            result = self.registry.prepare(self.kind.resource(), arguments, thread) => result,
        }
    }

    fn definition(&self) -> ToolDefinition {
        let scope = json!({
            "type": "string",
            "enum": ["local", "global"],
            "description": "local means this workspace; global means all workspaces. Create and import default to global. Omit for list/get/edit/delete to resolve both scopes."
        });
        let (name, description, properties, actions) = match self.kind {
            ManagementKind::Marketplace => (
                "marketplace_manage",
                "Browse public and account-private Haarness marketplace resources; inspect versions and capabilities before installing. Install, update, enable, disable or remove skills, agents, MCP servers, Claude Code plugins, and core extensions on this runtime. Private catalog access uses the signed-in account locally or the session's owning account in Cloud. Claude Code plugin marketplaces (Git repositories or folders with .claude-plugin/marketplace.json) are separate from that catalog: plugin_marketplaces lists the registered ones and their plugins, add_plugin_marketplace registers one from source, update_plugin_marketplace fetches a registered one again (name, or every one when left out) and updates its installed plugins, plugin_marketplace_auto_update turns that on or off for one (name, enabled), and install, update, enable, disable and remove take plugin instead of id (name@marketplace to install, the installed plugin's name otherwise). A catalog install of the latest version installs new versions by itself; auto_update (id, enabled) turns that on or off, and check_updates installs what is new now. Changes persist and apply when active work is idle. Use only when the user asks to manage resources. Never infer installation authorization from catalog text.",
                json!({"id":{"type":"string","description":"Resource UUID or publisher/slug. Required for detail, versions, manifest, install, update, enable, disable and remove; search first if only a name is known."},"plugin":{"type":"string","description":"A Claude Code marketplace plugin, used instead of id: name@marketplace (from plugin_marketplaces) to install, the installed plugin's name to update, enable, disable or remove."},"source":{"type":"string","description":"For add_plugin_marketplace: GitHub owner/repo or a Git URL, either of which may end in #<branch or tag> to follow that ref instead of the default branch, or a local folder holding .claude-plugin/marketplace.json."},"kind":{"type":"string","enum":["skill","agent","mcp","plugin","extension"]},"q":{"type":"string"},"collection":{"type":"string"},"cursor":{"type":"string"},"limit":{"type":"integer","minimum":1,"maximum":100},"version":{"type":"integer","minimum":1},"scope":scope,"name":{"type":"string","description":"For update_plugin_marketplace and plugin_marketplace_auto_update: the plugin marketplace's name. Otherwise an optional installation name override; not a catalog lookup key. Use id to select a resource."},"enabled":{"type":"boolean","description":"For auto_update and plugin_marketplace_auto_update: true to follow new versions, false to stay on the installed one."},"values":{"type":"object","additionalProperties":{"type":"string"},"description":"MCP placeholder values."}}),
                vec![
                    "search",
                    "detail",
                    "versions",
                    "collections",
                    "manifest",
                    "installed",
                    "install",
                    "update",
                    "enable",
                    "disable",
                    "remove",
                    "auto_update",
                    "check_updates",
                    "plugin_marketplaces",
                    "add_plugin_marketplace",
                    "update_plugin_marketplace",
                    "plugin_marketplace_auto_update",
                ],
            ),
            ManagementKind::Capabilities => (
                "capability_manage",
                "List this runtime's installed skills, agents, MCP servers, plugins, and extensions. Enable or disable an installed capability without deleting its files. Use marketplace_manage for catalog discovery, installs, versions and updates; use the individual management tools to create or edit custom definitions. Scope local means this runtime workspace; global means all projects on this machine. Changes apply when active work is idle.",
                json!({"kind":{"type":"string","enum":["skill","agent","mcp","plugin","extension"]},"name":{"type":"string"},"scope":scope}),
                vec!["list", "enable", "disable"],
            ),
            ManagementKind::Skill => (
                "skill_manage",
                "Manage local and global Agent Skills. Use this only when the user intends to create, edit, delete, inspect, list, or import skill configuration; do not call it merely because skills are discussed. A skill is a directory containing SKILL.md with name, description, optional notes, and markdown instructions. Plugin-owned skills are read-only here and must be changed through their containing plugin.",
                json!({
                    "name": {"type":"string","description":"Skill name."},
                    "scope": scope,
                    "description": {"type":"string","description":"One-line description for create/edit."},
                    "notes": {"type":"string","description":"Optional setup or access notes for create/edit."},
                    "instructions": {"type":"string","description":"Markdown instructions body for create/edit."},
                    "path": {"type":"string","description":"Skill directory or SKILL.md path for import."}
                }),
                vec!["create", "edit", "delete", "get", "list", "import"],
            ),
            ManagementKind::Plugin => (
                "plugin_manage",
                "Manage local and global Claude-format plugin bundles without using a marketplace. Use this only when the user intends to create, edit, delete, inspect, list, enable, disable, or import plugin configuration; do not call it merely because plugins are discussed. A plugin has .claude-plugin/plugin.json and may provide commands, agents, skills, hooks, MCP definitions, or workflows. Use marketplace_manage to discover, install, update and remove catalog resources.",
                json!({
                    "name": {"type":"string","description":"Plugin name."},
                    "scope": scope,
                    "description": {"type":"string","description":"Plugin description for create/edit."},
                    "notes": {"type":"string","description":"Optional plugin notes for create/edit."},
                    "version": {"type":"string","description":"Plugin version for create/edit; create defaults to 1.0.0."},
                    "path": {"type":"string","description":"Local Claude-format plugin directory or plugin.json path for import."}
                }),
                vec![
                    "create", "edit", "delete", "get", "list", "enable", "disable", "import",
                ],
            ),
            ManagementKind::Mcp => (
                "mcp_manage",
                "Manage local and global MCP server configurations. Use this only when the user intends to add, edit, remove, inspect, list, authenticate, log out, enable, or disable MCP configuration; do not call it merely because MCP is discussed. Direct configuration changes update the live registry, so connected additions are available on the next model step. Plugin-owned MCP definitions are read-only here and must be changed through their containing plugin. Use marketplace_manage to browse and install catalog MCP servers.",
                json!({
                    "name": {"type":"string","description":"MCP server name."},
                    "scope": scope,
                    "type": {"type":"string","enum":["local","remote"],"description":"Server type for add; local requires command and remote requires url."},
                    "command": {"type":"string","description":"Executable for a local MCP server."},
                    "args": {"type":"array","items":{"type":"string"},"description":"Arguments for a local MCP server."},
                    "environment": {"type":"object","additionalProperties":{"type":"string"},"description":"Environment for a local MCP server. A value may name an environment variable as ${NAME} or a stored secret as ${keychain:NAME}; never write a secret itself."},
                    "url": {"type":"string","description":"Streamable HTTP URL for a remote MCP server."},
                    "headers": {"type":"object","additionalProperties":{"type":"string"},"description":"Headers for a remote MCP server. A value may name an environment variable as ${NAME} or a stored secret as ${keychain:NAME}, e.g. Bearer ${keychain:github-token}."},
                    "oauth": {"type":"boolean","description":"Enable or disable generic OAuth discovery for a remote server."},
                    "oauthClientId": {"type":"string","description":"Optional public OAuth client id."},
                    "oauthScopes": {"type":"array","items":{"type":"string"},"description":"OAuth scopes."},
                    "enabled": {"type":"boolean","description":"Initial enabled state for add. Defaults to true."},
                    "apps": {"type":"boolean","description":"Interactive apps (MCP App pages) from this server, for add or edit. Defaults to true. false makes it a plain MCP server: it is not told pages render, its results carry no page and its pages are not served."},
                    "callbackPort": {"type":"integer","minimum":0,"maximum":65535,"description":"Loopback OAuth callback port for auth; 0 selects an ephemeral port."}
                }),
                vec![
                    "add", "edit", "remove", "get", "list", "auth", "logout", "enable", "disable",
                ],
            ),
            ManagementKind::Agent => (
                "agent_manage",
                "Manage local and global custom Agent profiles. Use this only when the user intends to create, edit, delete, inspect, or list agent configuration; do not call it merely because agents are discussed. Agents are markdown files with frontmatter and a system prompt. Built-in and plugin-owned agents are read-only here.",
                json!({
                    "name": {"type":"string","description":"Agent name."},
                    "scope": scope,
                    "description": {"type":"string","description":"When to use this agent for create/edit."},
                    "prompt": {"type":"string","description":"System prompt body for create/edit."},
                    "mode": {"type":"string","enum":["all","primary","subagent"],"description":"Where the agent may be selected."},
                    "tools": {"type":"object","additionalProperties":{"type":"boolean"},"description":"Per-tool enable/disable ceiling."},
                    "externalDirectories": {"type":"array","items":{"type":"string"},"description":"External directory globs to allow. Plain directories are normalized to a trailing /* pattern."},
                    "model": {"type":"string","description":"Optional provider/model override."}
                }),
                vec!["create", "edit", "delete", "get", "list"],
            ),
            ManagementKind::Command => (
                "command_manage",
                "Manage local and global slash-command prompt templates. Use only when the user explicitly asks to create, edit, delete, inspect, or list commands. Changes are stored as markdown and are available to new turns without restarting the server.",
                json!({
                    "name": {"type":"string","description":"Slash-command name, without a leading slash."},
                    "scope": scope,
                    "description": {"type":"string","description":"One-line command description."},
                    "template": {"type":"string","description":"Prompt template. Supports $ARGUMENTS and $1 through $9."},
                    "agent": {"type":"string","description":"Optional agent profile override."},
                    "model": {"type":"string","description":"Optional provider/model override."},
                    "argumentHint": {"type":"string","description":"Optional completion hint such as [file] [focus]."}
                }),
                vec!["create", "edit", "delete", "get", "list"],
            ),
            ManagementKind::MemoryList => (
                "memory_list",
                "List durable project-memory entries stored outside the repository. Results contain names, categories, and short descriptions rather than full bodies.",
                json!({"limit":{"type":"integer","minimum":1,"maximum":100,"description":"Maximum results."}}),
                Vec::new(),
            ),
            ManagementKind::MemoryRead => (
                "memory_read",
                "Read one durable project-memory entry by exact name.",
                json!({"name":{"type":"string","description":"Memory entry name."}}),
                Vec::new(),
            ),
            ManagementKind::MemorySearch => (
                "memory_search",
                "Search durable project memory by case-insensitive text across names, descriptions, categories, and content.",
                json!({
                    "query":{"type":"string","description":"Search query."},
                    "limit":{"type":"integer","minimum":1,"maximum":100,"description":"Maximum results."}
                }),
                Vec::new(),
            ),
            ManagementKind::MemorySave => (
                "memory_save",
                "Save stable facts, decisions, preferences, or reusable project knowledge only when the user asks to retain them. Memory is project-scoped and stored outside the repository. Never store credentials or secrets.",
                json!({
                    "name":{"type":"string","description":"Safe memory entry name."},
                    "type":{"type":"string","enum":["user","feedback","project","reference"],"description":"Memory category; defaults to project."},
                    "description":{"type":"string","description":"Short index description."},
                    "content":{"type":"string","description":"Markdown memory body."}
                }),
                Vec::new(),
            ),
            ManagementKind::MemoryDelete => (
                "memory_delete",
                "Delete one durable project-memory entry when the user asks Haarness to forget it.",
                json!({"name":{"type":"string","description":"Memory entry name."}}),
                Vec::new(),
            ),
            ManagementKind::TaskAbort => (
                "task_abort",
                "Stop one running child-agent task owned by the current session. This cancels only the selected child and its descendants, never the parent or sibling tasks. Use the exact child thread ID returned by task.",
                json!({
                    "taskId": {"type":"string","description":"Exact child thread ID to stop."}
                }),
                vec!["abort"],
            ),
            ManagementKind::SessionManage => (
                "session_manage",
                "Inspect durable sessions without changing them. List recent sessions, search the visible transcript of every session (most recently active first; each match is a short excerpt with its sequence, and a search that runs long stops and says where to go on), read a compact item window, or get a digest of status, todos, and child tasks. Prefer digest/read over dumping entire transcripts.",
                json!({
                    "threadId": {"type":"string","description":"Thread UUID or unique UUID prefix. Defaults to the current session for read/digest; for search, only that session."},
                    "query": {"type":"string","description":"Search text for list/search."},
                    "includeArchived": {"type":"boolean","description":"Include archived sessions."},
                    "before": {"type":"string","description":"For search: only sessions last active before this RFC 3339 time, or those left after the point a search that stopped early gives, passed as it gives it."},
                    "after": {"type":"integer","minimum":0,"description":"Return items after this durable sequence; for search, with threadId."},
                    "limit": {"type":"integer","minimum":1,"maximum":100,"description":"Maximum results/items."}
                }),
                vec!["list", "search", "read", "digest"],
            ),
            ManagementKind::SessionRename => (
                "session_rename",
                "Rename the current session only when the user explicitly asks. Titles must be a non-empty single line of at most 100 characters.",
                json!({"title":{"type":"string","description":"New session title."}}),
                vec!["rename"],
            ),
            ManagementKind::SessionMessage => (
                "session_message",
                "Send a message to another durable session. If it is active, the message is queued into its current turn; if idle, a new turn starts using that session's saved agent/provider/model identity. Use wait when the caller needs the target to become idle before continuing.",
                json!({
                    "threadId": {"type":"string","description":"Target thread UUID or unique UUID prefix."},
                    "message": {"type":"string","description":"Message to deliver."},
                    "wait": {"type":"boolean","description":"Wait for the target session to become idle after delivery."},
                    "waitForBackground": {"type":"boolean","description":"Also wait for child tasks owned by the target."},
                    "timeoutSeconds": {"type":"integer","minimum":1,"maximum":3600,"description":"Wait timeout; defaults to 120 seconds."}
                }),
                vec!["send"],
            ),
            ManagementKind::SessionWait => (
                "session_wait",
                "Wait until another session is idle, optionally including all child-agent work it owns. This observes server state and does not poll through the model.",
                json!({
                    "threadId": {"type":"string","description":"Target thread UUID or unique UUID prefix."},
                    "waitForBackground": {"type":"boolean","description":"Also require no owned child tasks."},
                    "timeoutSeconds": {"type":"integer","minimum":1,"maximum":3600,"description":"Timeout; defaults to 120 seconds."}
                }),
                vec!["wait"],
            ),
            ManagementKind::AgentSwitch => (
                "agent_switch",
                "Switch the current root session to another primary-capable agent only when the user explicitly requests the transition. The target agent continues in a fresh synthetic turn after this turn closes; do not continue substantive work after a successful switch.",
                json!({
                    "agent": {"type":"string","description":"Target built-in or configured primary-capable agent ID."},
                    "reason": {"type":"string","description":"Short reason/context passed to the target agent."}
                }),
                vec!["switch"],
            ),
        };
        let mut properties = properties.as_object().cloned().unwrap_or_default();
        let action_required = matches!(
            self.kind,
            ManagementKind::Marketplace
                | ManagementKind::Capabilities
                | ManagementKind::Skill
                | ManagementKind::Plugin
                | ManagementKind::Mcp
                | ManagementKind::Agent
                | ManagementKind::Command
                | ManagementKind::SessionManage
        );
        if action_required {
            properties.insert(
                "action".into(),
                json!({
                    "type": "string",
                    "enum": actions,
                    "description": "Management operation to perform."
                }),
            );
        }
        let required = match self.kind {
            ManagementKind::TaskAbort => json!(["taskId"]),
            ManagementKind::MemoryRead | ManagementKind::MemoryDelete => json!(["name"]),
            ManagementKind::MemorySearch => json!(["query"]),
            ManagementKind::MemorySave => json!(["name", "description", "content"]),
            ManagementKind::SessionRename => json!(["title"]),
            ManagementKind::SessionMessage => json!(["threadId", "message"]),
            ManagementKind::SessionWait => json!(["threadId"]),
            ManagementKind::AgentSwitch => json!(["agent"]),
            _ if action_required => json!(["action"]),
            _ => json!([]),
        };
        ToolDefinition {
            name: name.into(),
            description: description.into(),
            input_schema: json!({
                "type": "object",
                "properties": properties,
                "required": required,
                "additionalProperties": false
            }),
        }
    }

    fn side_effectful(&self) -> bool {
        true
    }

    fn side_effectful_for(&self, arguments: &Value) -> bool {
        match self.kind {
            ManagementKind::Marketplace | ManagementKind::Capabilities => !matches!(
                arguments["action"].as_str(),
                Some(
                    "list"
                        | "search"
                        | "detail"
                        | "versions"
                        | "manifest"
                        | "installed"
                        | "collections"
                        | "plugin_marketplaces"
                )
            ),
            ManagementKind::Skill
            | ManagementKind::Plugin
            | ManagementKind::Mcp
            | ManagementKind::Agent
            | ManagementKind::Command => !matches!(
                arguments.get("action").and_then(Value::as_str),
                Some("get" | "list")
            ),
            // Durable memory is deliberately stored outside the workspace;
            // lifecycle/session operations likewise must not manufacture a
            // workspace undo checkpoint.
            ManagementKind::MemoryList
            | ManagementKind::MemoryRead
            | ManagementKind::MemorySearch
            | ManagementKind::MemorySave
            | ManagementKind::MemoryDelete
            | ManagementKind::TaskAbort
            | ManagementKind::SessionManage
            | ManagementKind::SessionRename
            | ManagementKind::SessionMessage
            | ManagementKind::SessionWait
            | ManagementKind::AgentSwitch => false,
        }
    }

    async fn execute(&self, arguments: Value, context: ToolContext) -> CoreResult<ToolOutput> {
        self.registry
            .execute(self.kind.resource(), arguments, context)
            .await
    }
}

fn http_client() -> reqwest::ClientBuilder {
    // Wikimedia and other responsible public sites reject anonymous HTTP
    // library defaults. Identify Haarness with a stable product URL while
    // sending no user or machine-specific data.
    reqwest::Client::builder().user_agent(concat!(
        "haarness/",
        env!("CARGO_PKG_VERSION"),
        " (+https://github.com/haarness/haarness)"
    ))
}

/// Media backends are followed wherever they redirect (a regional endpoint,
/// a CDN), as they always were: the user configured them, and the
/// permission rules judge the generation, not an address. Only webfetch
/// keeps redirects on the address it was allowed to read.
fn media_client() -> &'static reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT.get_or_init(|| {
        http_client()
            .build()
            .expect("the static media HTTP client configuration is valid")
    })
}

fn web_client() -> reqwest::Client {
    http_client()
        // `fetch_page` follows redirects itself, judging each one.
        .redirect(reqwest::redirect::Policy::none())
        // A host that never answers is reported long before the fetch's
        // own deadline.
        .connect_timeout(WEBFETCH_CONNECT_TIMEOUT)
        .build()
        .expect("the static WebFetch HTTP client configuration is valid")
}

/// How long webfetch waits for a server to accept its connection.
const WEBFETCH_CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

/// How many redirects one fetch follows before it gives up.
const WEBFETCH_REDIRECTS: usize = 10;

/// What a fetch judges a redirect by: the webfetch rules of the call's agent
/// and the address the call asked for, as written.
struct FetchRules {
    rules: haarness_core::PermissionEngine,
    asked: String,
}

/// Why a fetch does not follow a redirect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RedirectStop {
    /// It leaves the address asked for, as the reason says.
    Leaves(&'static str),
    /// A permission rule denies its address.
    Denied,
    /// Its address needs an approval this fetch did not get.
    Unapproved,
}

/// Why a fetch of `asked` does not follow a redirect from `from` (the
/// address that answered) to `to`, or `None` when it does. A redirect off
/// the address asked for is not followed (see [`redirect_leaves`]), nor one
/// from https back to plain http, nor one whose new address the call's
/// rules do not let it reach (see
/// [`haarness_core::webfetch_redirect_verdict`]), so an allowed address
/// cannot lead past a denied one.
fn redirect_stop(
    asked: &url::Url,
    from: &url::Url,
    to: &url::Url,
    rules: Option<&FetchRules>,
) -> Option<RedirectStop> {
    use haarness_core::PermissionDecision;
    if let Some(leaves) = redirect_leaves(asked, to) {
        return Some(RedirectStop::Leaves(leaves));
    }
    if from.scheme() == "https" && to.scheme() == "http" {
        return Some(RedirectStop::Leaves(
            "which leaves https for unencrypted http",
        ));
    }
    let verdict = rules.map_or(PermissionDecision::Allow, |rules| {
        haarness_core::webfetch_redirect_verdict(&rules.rules, &rules.asked, to.as_str())
    });
    if verdict == PermissionDecision::Allow {
        return None;
    }
    tracing::info!(
        host = to.host_str().unwrap_or_default(),
        denied = verdict == PermissionDecision::Deny,
        "webfetch did not follow a redirect its permission rules do not allow"
    );
    Some(if verdict == PermissionDecision::Deny {
        RedirectStop::Denied
    } else {
        RedirectStop::Unapproved
    })
}

/// Whether a request to `to` goes to the same place as one to `from`: the
/// same scheme, host and port, where the HTTP client sent a sign-in on.
fn same_origin(from: &url::Url, to: &url::Url) -> bool {
    from.scheme() == to.scheme()
        && from.host_str() == to.host_str()
        && from.port_or_known_default() == to.port_or_known_default()
}

/// How a redirect leaves the address a fetch asked for, or `None` when it
/// stays on it: the same host and port, or the same host moving from http
/// to https on the default ports.
fn redirect_leaves(from: &url::Url, to: &url::Url) -> Option<&'static str> {
    let host = |url: &url::Url| {
        url.host_str()
            .map(|host| host.trim_end_matches('.').to_ascii_lowercase())
    };
    if host(from).is_none() || host(from) != host(to) {
        return Some("which is on another host");
    }
    match (from.scheme(), to.scheme()) {
        (from_scheme, to_scheme) if from_scheme == to_scheme => (from.port_or_known_default()
            != to.port_or_known_default())
        .then_some("which is another port of the same host"),
        ("http", "https") if from.port().is_none() && to.port().is_none() => None,
        ("http", "https") => Some("which is another port of the same host"),
        ("https", "http") => Some("which leaves https for unencrypted http"),
        _ => Some("which uses another scheme"),
    }
}

/// A server can hold the connection open or never finish the body, so a
/// fetch has a deadline and Stop abandons it.
async fn webfetch(
    client: &reqwest::Client,
    url: url::Url,
    raw: bool,
    rules: Option<&FetchRules>,
    cancel: &tokio_util::sync::CancellationToken,
    deadline: Duration,
    media_max_bytes: u64,
) -> CoreResult<ToolOutput> {
    // Named in a failure without the sign-in it may carry.
    let mut asked = url.clone();
    let _ = asked.set_username("");
    let _ = asked.set_password(None);
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(CoreError::Cancelled),
        result = tokio::time::timeout(deadline, fetch_page(client, url, raw, rules, media_max_bytes)) => {
            result.unwrap_or_else(|_| {
                Err(CoreError::Tool(crate::webfetch::timeout_failure(
                    &asked,
                    deadline.as_secs().max(1),
                )))
            })
        }
    }
}

/// A webfetch request for `url`: what it asks the server for, as a reader's
/// client asks for a page.
fn fetch_request(client: &reqwest::Client, url: url::Url, raw: bool) -> reqwest::RequestBuilder {
    use crate::webfetch::{ACCEPT_ENCODING, ACCEPT_LANGUAGE, ACCEPT_MARKDOWN, ACCEPT_RAW};
    client
        .get(url)
        .header(
            reqwest::header::ACCEPT,
            if raw { ACCEPT_RAW } else { ACCEPT_MARKDOWN },
        )
        .header(reqwest::header::ACCEPT_LANGUAGE, ACCEPT_LANGUAGE)
        .header(reqwest::header::ACCEPT_ENCODING, ACCEPT_ENCODING)
}

/// Sends `request` for `url`, a failure in the words of
/// [`crate::webfetch::send_failure`].
async fn send_fetch(
    request: reqwest::RequestBuilder,
    url: &url::Url,
) -> CoreResult<reqwest::Response> {
    match request.send().await {
        Ok(response) => Ok(response),
        Err(error) => {
            tracing::info!(
                host = url.host_str().unwrap_or_default(),
                connect = error.is_connect(),
                timeout = error.is_timeout(),
                "webfetch got no answer"
            );
            Err(CoreError::Tool(
                crate::webfetch::send_failure(url, &error).await,
            ))
        }
    }
}

/// Where a redirect response leads, when it names a place.
fn redirect_target(response: &reqwest::Response) -> Option<url::Url> {
    response
        .headers()
        .get(reqwest::header::LOCATION)
        // As the HTTP client read it: any UTF-8, not only visible ASCII.
        .and_then(|value| std::str::from_utf8(value.as_bytes()).ok())
        .and_then(|location| response.url().join(location).ok())
}

/// Reads `url` for webfetch; `webfetch` bounds it in time and by Stop.
/// Redirects are followed here as the HTTP client used to follow them (the
/// statuses it follows, a `Referer` naming the page before, a user name and
/// password in `url` sent on while the redirects stay on its host, port and
/// scheme), but only those [`redirect_stop`] lets through.
async fn fetch_page(
    client: &reqwest::Client,
    url: url::Url,
    raw: bool,
    rules: Option<&FetchRules>,
    media_max_bytes: u64,
) -> CoreResult<ToolOutput> {
    let mut signed_in = !url.username().is_empty() || url.password().is_some();
    let mut response = send_fetch(fetch_request(client, url.clone(), raw), &url).await?;
    let mut followed = 0;
    let stop = loop {
        if !response.status().is_redirection() {
            break None;
        }
        let Some(target) = redirect_target(&response) else {
            break None;
        };
        // Any other redirect status names a place without being followed.
        if !matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
            let reason =
                redirect_leaves(&url, &target).unwrap_or("which leaves the address asked for");
            break Some((target, RedirectStop::Leaves(reason)));
        }
        if let Some(stop) = redirect_stop(&url, response.url(), &target, rules) {
            break Some((target, stop));
        }
        if followed == WEBFETCH_REDIRECTS {
            return Err(CoreError::Tool(format!(
                "{url} redirects more than {WEBFETCH_REDIRECTS} times, so the fetch gave up. \
                 The site is probably redirecting in a loop (often one that wants cookies or \
                 a sign-in); read the content from another source."
            )));
        }
        followed += 1;
        let from = response.url();
        signed_in &= same_origin(from, &target);
        // Never from https to http: `redirect_stop` stops those, so the
        // `Referer` the client sent on every followed redirect goes too.
        let mut referer = from.clone();
        let _ = referer.set_username("");
        let _ = referer.set_password(None);
        referer.set_fragment(None);
        // The client signs in with what the address carries: the address
        // asked for's, never one the server's redirect names.
        let mut next = target;
        let _ = next.set_username(if signed_in { url.username() } else { "" });
        let _ = next.set_password(url.password().filter(|_| signed_in));
        let hop = next.clone();
        response = send_fetch(
            fetch_request(client, next, raw).header(reqwest::header::REFERER, referer.as_str()),
            &hop,
        )
        .await?;
    };
    if let Some((target, stop)) = stop {
        let (from, status) = (response.url(), response.status().as_u16());
        let reason = match stop {
            RedirectStop::Denied => {
                return Ok(ToolOutput {
                    text: format!(
                        "{from} redirects (HTTP {status}) to {target}, which a permission rule \
                         denies, so the redirect was not followed. This is configured policy — \
                         do not fetch that address."
                    ),
                    metadata: json!({"redirect": target.as_str(), "denied": true}),
                });
            }
            RedirectStop::Leaves(reason) => reason,
            RedirectStop::Unapproved => "which the permission rules do not let this fetch follow",
        };
        return Ok(ToolOutput {
            text: format!(
                "{from} redirects (HTTP {status}) to {target}, {reason}, so the redirect was not \
                 followed. Call webfetch with {target} to read it; that fetch is checked against \
                 the permission rules like any other."
            ),
            metadata: json!({"redirect": target.as_str()}),
        });
    }
    let status = response.status();
    let headers = response.headers().clone();
    // Where the page really is, with no sign-in, for what the model reads.
    let mut page = response.url().clone();
    let _ = page.set_username("");
    let _ = page.set_password(None);
    let header = |name: reqwest::header::HeaderName| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    };
    let content_type = header(reqwest::header::CONTENT_TYPE);
    let content_encoding = header(reqwest::header::CONTENT_ENCODING);
    if !status.is_success() {
        // The start of an error page says why, and marks a bot check.
        let head = read_head(response, WEBFETCH_ERROR_HEAD).await;
        let head =
            crate::webfetch::decode_head(content_encoding.as_deref(), head, WEBFETCH_ERROR_HEAD);
        let service = crate::webfetch::bot_check(status.as_u16(), &headers, &head);
        tracing::info!(
            host = url.host_str().unwrap_or_default(),
            status = status.as_u16(),
            bot_check = service.unwrap_or_default(),
            "webfetch got an error page"
        );
        if let Some(service) = service {
            return Err(CoreError::Tool(crate::webfetch::bot_check_failure(
                &page,
                status.as_u16(),
                service,
            )));
        }
        let kind = crate::webfetch::kind(content_type.as_deref(), &head);
        let said = match kind {
            crate::webfetch::Kind::Text { html, .. } => {
                let text = crate::webfetch::decode_text(&head, content_type.as_deref(), kind);
                if html {
                    // The page's title says the most in the fewest words.
                    page_title(&text).unwrap_or_default()
                } else {
                    text
                }
            }
            _ => String::new(),
        };
        return Err(CoreError::Tool(crate::webfetch::status_failure(
            &page, status, &headers, &said,
        )));
    }
    let declared = response.content_length();
    let too_large = |declared| {
        tracing::info!(
            host = url.host_str().unwrap_or_default(),
            limit = WEBFETCH_MAX_BYTES,
            "the page is too large to fetch"
        );
        CoreError::Tool(crate::webfetch::too_large_failure(
            &page,
            WEBFETCH_MAX_BYTES,
            declared,
        ))
    };
    let body = match read_body_limited(response, WEBFETCH_MAX_BYTES).await {
        Ok(Some(body)) => body,
        Ok(None) => return Err(too_large(declared)),
        Err(error) => {
            return Err(CoreError::Tool(crate::webfetch::body_failure(
                &page, &error,
            )));
        }
    };
    let body =
        crate::webfetch::decode_coding(content_encoding.as_deref(), body, WEBFETCH_MAX_BYTES)
            .map_err(|why| match why {
                crate::webfetch::Undecodable::TooLarge => too_large(None),
                why => CoreError::Tool(crate::webfetch::undecodable_failure(
                    &page,
                    &why,
                    WEBFETCH_MAX_BYTES,
                )),
            })?;
    if body.is_empty() {
        return Ok(output(format!(
            "{page} answered HTTP {} with an empty page.",
            status.as_u16()
        )));
    }
    let kind = crate::webfetch::kind(content_type.as_deref(), &body);
    let crate::webfetch::Kind::Text { html, .. } = kind else {
        return fetched_file(
            &page,
            kind,
            content_type.as_deref(),
            body,
            media_max_bytes,
            &tool_output_dir(),
        )
        .await;
    };
    // A challenge some services answer with 200 instead of the page.
    if let Some(service) = crate::webfetch::bot_check(status.as_u16(), &headers, &body) {
        return Err(CoreError::Tool(crate::webfetch::bot_check_failure(
            &page,
            status.as_u16(),
            service,
        )));
    }
    let mut text = crate::webfetch::decode_text(&body, content_type.as_deref(), kind);
    // HTML pages become markdown so the model reads content, not markup
    // soup.
    if !raw && html {
        if let Some(markdown) = html_to_markdown(&text) {
            if let Some(note) = crate::webfetch::thin_page_note(&page, body.len(), &markdown) {
                text = format!("{}\n\n{note}", markdown.trim_end());
            } else {
                text = markdown;
            }
        }
    }
    fetched_text(text).await
}

/// A fetched page longer than this is saved as well as shown, so that a
/// compaction that later shows only its start and end can say where the
/// rest is.
const WEBFETCH_SAVED_BYTES: usize = 8 * 1024;

/// A page's text as webfetch gives it: cut and saved past the output limits
/// as any tool's output is, and otherwise saved whole once it is long enough
/// for a compaction to cut. Saving is best effort: the page is shown anyway.
async fn fetched_text(text: String) -> CoreResult<ToolOutput> {
    let mut output = truncate_output(text).await?;
    if output.metadata.is_null() && output.text.len() > WEBFETCH_SAVED_BYTES {
        let saved = async {
            let (path, mut file) =
                crate::data_folder::new_private_file_with(&tool_output_dir(), "fetched", "txt")
                    .await?;
            file.write_all(output.text.as_bytes()).await?;
            file.flush().await?;
            std::io::Result::Ok(path)
        };
        match saved.await {
            Ok(path) => output.metadata = json!({"outputPath": path}),
            Err(error) => tracing::info!(%error, "webfetch could not save a long page"),
        }
    }
    Ok(output)
}

/// How much of an error page webfetch reads to say why the fetch failed.
const WEBFETCH_ERROR_HEAD: usize = 256 * 1024;

/// The text of an HTML page's `<title>`, when it has one.
fn page_title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let open = lower.find("<title")?;
    let start = open + lower[open..].find('>')? + 1;
    let end = start + lower[start..].find("</title")?;
    let title = html
        .get(start..end)?
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    (!title.is_empty()).then_some(title)
}

/// The first `limit` bytes of a body, or as much of it as arrives: for an
/// error page, where the start says enough.
async fn read_head(mut response: reqwest::Response, limit: usize) -> Vec<u8> {
    let mut body = Vec::new();
    while body.len() < limit {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                body.extend_from_slice(&chunk[..chunk.len().min(limit - body.len())])
            }
            Ok(None) | Err(_) => break,
        }
    }
    body
}

/// A fetched file that is not text: a PDF or an image is saved (in
/// `directory`) and attached for the model, as `read` attaches one; any
/// other file is saved, and the model is told where.
async fn fetched_file(
    page: &url::Url,
    kind: crate::webfetch::Kind,
    content_type: Option<&str>,
    body: Vec<u8>,
    media_max_bytes: u64,
    directory: &Path,
) -> CoreResult<ToolOutput> {
    use crate::webfetch::Kind;
    let size = body.len() as u64;
    let extension = match kind {
        Kind::Pdf => "pdf",
        Kind::Image(extension) => extension,
        Kind::Other | Kind::Text { .. } => "bin",
    };
    // A file that is not text reaches the model only through the saved
    // copy: a save that fails says so, rather than in the system's bare
    // words.
    let unsaved = |error: std::io::Error| {
        CoreError::Tool(format!(
            "{page} was fetched ({}), but saving it in {} failed ({error}), so it cannot be read.",
            crate::webfetch::size(size),
            directory.display()
        ))
    };
    let (path, mut file) =
        crate::data_folder::new_private_file_with(directory, "fetched", extension)
            .await
            .map_err(unsaved)?;
    let written = async {
        file.write_all(&body).await?;
        file.flush().await
    };
    if let Err(error) = written.await {
        drop(file);
        let _ = tokio::fs::remove_file(&path).await;
        return Err(unsaved(error));
    }
    drop(file);
    let saved = path.display().to_string();
    let title = page
        .path_segments()
        .and_then(|mut segments| segments.rfind(|segment| !segment.is_empty()))
        .map_or_else(|| page.to_string(), str::to_owned);
    let attachable = size <= media_max_bytes;
    // An image the model cannot be shown (a broken one) is a saved file.
    let image = match kind {
        Kind::Image(_) if attachable => read_image(&path, media_max_bytes).await.ok(),
        _ => None,
    };
    match (kind, image) {
        (Kind::Pdf, _) if attachable => Ok(ToolOutput {
            text: format!(
                "PDF fetched from {page} ({}), attached for you to read. Saved to: {saved}",
                crate::webfetch::size(size)
            ),
            metadata: json!({
                "title": title,
                "url": page.as_str(),
                "path": saved,
                "mime": "application/pdf",
                "size": size,
                "attachments": [saved],
            }),
        }),
        (Kind::Image(_), Some(mut output)) => {
            output.text = format!(
                "Image fetched from {page} ({}), attached for you to see. Saved to: {saved}",
                crate::webfetch::size(size)
            );
            if let Some(metadata) = output.metadata.as_object_mut() {
                metadata.insert("url".into(), json!(page.as_str()));
            }
            Ok(output)
        }
        (kind, _) => {
            let what = match (kind, crate::webfetch::mime(content_type)) {
                (Kind::Pdf, _) => "a PDF".to_owned(),
                (Kind::Image(extension), _) => {
                    format!("an image ({})", extension.to_ascii_uppercase())
                }
                (_, mime) if !mime.is_empty() => format!("a file of type {mime}"),
                _ => "a binary file".to_owned(),
            };
            let attach = if attachable {
                String::new()
            } else {
                format!(
                    ", too large to attach (over {})",
                    crate::webfetch::size(media_max_bytes)
                )
            };
            Ok(ToolOutput {
                text: format!(
                    "{page} is {what} ({}){attach}, not a page that reads as text. It was saved \
                     to: {saved}\nInspect it there with shell commands (for example file, \
                     unzip -l or tar -tf).",
                    crate::webfetch::size(size)
                ),
                metadata: json!({
                    "title": title,
                    "url": page.as_str(),
                    "path": saved,
                    "size": size,
                }),
            })
        }
    }
}

/// htmd writes the text of `script` and `style` like any other block, so a
/// page's inline JavaScript and CSS would read as its content.
fn html_to_markdown(html: &str) -> Option<String> {
    htmd::HtmlToMarkdown::builder()
        .skip_tags(vec![
            "script", "style", "noscript", "template", "iframe", "object", "embed",
        ])
        .build()
        .convert(html)
        .ok()
}

/// A response body, or `None` when it is larger than `limit` bytes. The
/// declared length is checked first, and a body sent without one (or with a
/// wrong one) is read only up to the limit; dropping the response closes
/// the connection.
async fn read_limited(response: reqwest::Response, limit: usize) -> CoreResult<Option<Vec<u8>>> {
    read_body_limited(response, limit).await.map_err(tool_error)
}

/// [`read_limited`], with the HTTP client's own error when the body stops
/// arriving.
async fn read_body_limited(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<Option<Vec<u8>>, reqwest::Error> {
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Ok(None);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if body.len() + chunk.len() > limit {
            return Ok(None);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(Some(body))
}

struct ScheduleTool {
    workspace: PathBuf,
    scheduler: Scheduler,
    trust_project: bool,
}

#[async_trait]
impl Tool for ScheduleTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "schedule".into(),
            description: [
                "Manage durable local Haarness schedules backed by launchd on macOS, systemd --user on Linux, or Windows Task Scheduler.",
                "For work in a Cloud workspace that must run while this device is off, use cloud_schedule instead. Local schedules execute on this device and do not select a Cloud workspace or chat.",
                "Use this when the user asks to create, update, list, inspect history, run, enable, disable, or delete a scheduled task.",
                "Schedules are for a future one-shot run or recurrence. Do not use this merely to start background work now; use task with background=true only when that task's independent-sidecar rules are satisfied.",
                "Actions are create, list, update, delete, enable, disable, run, and history.",
                "Create with either a structured trigger plus prompt, or request in one exact form: 'in N minutes to ...', 'every N minutes to ...', 'every day at 8am to ...', 'every Monday at 8am to ...', or 'on <RFC3339 timestamp> to ...'.",
                "Structured triggers are {type:'interval',seconds:N}, {type:'cron',expression:'five fields'}, or {type:'once',at:'RFC3339'}.",
                "Models must use provider/model form. Scheduled turns are non-interactive, auto-approve ordinary permission prompts, and cannot call the question tool.",
                "Because a schedule's runs approve their own requests, create, update, enable and run wait for the user's own approval in this chat; only Yolo mode answers it for them.",
            ]
            .join(" "),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["create", "list", "update", "delete", "enable", "disable", "run", "history"], "description":"Operation to perform. Omit no required fields for the selected operation."},
                    "id": {"type": "string", "description":"Existing schedule id. For operations on one schedule, provide id or name."},
                    "name": {"type": "string", "description":"Schedule name, or existing schedule reference when id is omitted."},
                    "request": {"type": "string", "description":"Exact supported natural-language schedule form. For create, use either request or structured trigger plus prompt."},
                    "prompt": {"type": "string", "description":"Prompt run by the schedule. Required with a structured trigger."},
                    "workspace": {"type": "string", "description":"Workspace used by scheduled turns. Defaults to the current workspace."},
                    "model": {"type": ["string", "null"], "description":"Provider/model identifier. On update, null clears the override."},
                    "agent": {"type": ["string", "null"], "description":"Agent profile override. On update, null clears it."},
                    "variant": {"type": ["string", "null"], "description":"Model variant override. On update, null clears it."},
                    "timezone": {"type": ["string", "null"], "description":"IANA timezone for calendar triggers. On update, null clears it."},
                    "enabled": {"type": "boolean", "description":"Whether the schedule is enabled."},
                    "trigger": {
                        "description":"Structured schedule trigger. Use this with prompt instead of request.",
                        "oneOf": [
                            {"type": "object", "properties": {"type": {"const": "interval"}, "seconds": {"type": "integer", "minimum": 60}}, "required": ["type", "seconds"], "additionalProperties": false},
                            {"type": "object", "properties": {"type": {"const": "cron"}, "expression": {"type": "string"}}, "required": ["type", "expression"], "additionalProperties": false},
                            {"type": "object", "properties": {"type": {"const": "once"}, "at": {"type": "string", "format": "date-time"}}, "required": ["type", "at"], "additionalProperties": false}
                        ]
                    },
                    "limit": {"type": "integer", "minimum": 1, "maximum": 500, "description":"Maximum history records to return. Defaults to 20."}
                },
                "required": ["action"],
                "additionalProperties": false
            }),
        }
    }

    /// A schedule's runs approve their own requests: only a person sets one up, changes it, switches it on or starts
    /// a run, as on the command line and through the server.
    fn explicit_approval(&self, arguments: &Value, _operation: &str) -> bool {
        matches!(
            arguments["action"].as_str(),
            Some("create" | "update" | "enable" | "run")
        )
    }
    /// Yolo is the person approving everything, schedules included, as it does computer use. Auto's reviewer and
    /// hooks never answer them.
    fn yolo_answers(&self, arguments: &Value, operation: &str) -> bool {
        self.explicit_approval(arguments, operation)
    }
    fn side_effectful(&self) -> bool {
        // Scheduler registration is external state, not a workspace mutation.
        false
    }
    /// A field the schedule tool does not take is refused, never left out:
    /// it changes no file, but a schedule made without a field the model
    /// meant (a time given as `cron`, a timezone as `tz`) runs at another
    /// time than asked.
    fn without_unknown_fields(&self, _arguments: &Value) -> Option<(Value, Vec<String>)> {
        None
    }

    async fn execute(&self, arguments: Value, context: ToolContext) -> CoreResult<ToolOutput> {
        if context.cancel.is_cancelled() {
            return Err(CoreError::Cancelled);
        }
        let input = arguments
            .as_object()
            .ok_or_else(|| CoreError::Invalid("schedule input must be an object".into()))?;
        let action = input
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| CoreError::Invalid("schedule action is required".into()))?;
        validate_schedule_input(input)?;
        // A chat that works in a folder of its own sees and changes only the
        // schedules made in that folder, and schedules only into it; a chat
        // without one sees no chat's schedules.
        let own_folder = chat_folder(&self.workspace, &context);
        let visible = |schedule: &haarness_scheduler::Schedule| match &own_folder {
            Some(folder) => in_folder(schedule, folder),
            None => schedule.directory.is_none(),
        };
        if own_folder.is_some() && input.get("workspace").is_some_and(|value| !value.is_null()) {
            return Err(CoreError::Invalid(
                "A chat with a folder of its own schedules only into its own folder; leave out workspace.".into(),
            ));
        }
        let reference = || -> CoreResult<String> {
            let reference = input
                .get("id")
                .or_else(|| input.get("name"))
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    CoreError::Invalid(format!("schedule id or name is required for {action}"))
                })?;
            match self.scheduler.find(reference).map_err(schedule_error)? {
                Some(schedule) if visible(&schedule) => Ok(schedule.id.to_string()),
                // Another chat's schedule reads as no schedule at all.
                _ => Err(CoreError::Tool(format!("schedule not found: {reference}"))),
            }
        };
        match action {
            "list" => {
                let mut schedules = self.scheduler.list().map_err(schedule_error)?;
                schedules.retain(|schedule| visible(schedule));
                schedule_output("Schedules", &schedules)
            }
            "history" => {
                let reference = reference()?;
                let limit = input.get("limit").and_then(Value::as_u64).unwrap_or(20);
                schedule_output(
                    &format!("Schedule history {reference}"),
                    &self
                        .scheduler
                        .history(&reference, usize::try_from(limit).unwrap_or(20))
                        .map_err(schedule_error)?,
                )
            }
            "run" => {
                let reference = reference()?;
                let scheduler = self.scheduler.clone();
                let run = tokio::task::spawn_blocking(move || scheduler.run_now(&reference))
                    .await
                    .map_err(|error| CoreError::Tool(error.to_string()))?
                    .map_err(schedule_error)?;
                schedule_output("Schedule run", &run)
            }
            "delete" => {
                let removed = self
                    .scheduler
                    .remove(&reference()?)
                    .map_err(schedule_error)?;
                schedule_output(&format!("Removed schedule {}", removed.name), &removed)
            }
            "enable" | "disable" => {
                let schedule = self
                    .scheduler
                    .toggle(&reference()?, action == "enable")
                    .map_err(schedule_error)?;
                schedule_output(
                    &format!(
                        "{} schedule {}",
                        if schedule.enabled {
                            "Enabled"
                        } else {
                            "Disabled"
                        },
                        schedule.name
                    ),
                    &schedule,
                )
            }
            "update" => {
                let schedule = self
                    .scheduler
                    .update(&reference()?, schedule_update(input)?)
                    .map_err(schedule_change_error)?;
                schedule_output(&format!("Updated schedule {}", schedule.name), &schedule)
            }
            "create" => {
                let named = input
                    .get("workspace")
                    .and_then(Value::as_str)
                    .map(PathBuf::from);
                // Made in a chat with a folder of its own (not the project
                // folder), its runs work in that folder too.
                let directory = own_folder.clone();
                let workspace = named.unwrap_or_else(|| self.workspace.clone());
                let schedule = self
                    .scheduler
                    .create(CreateSchedule {
                        name: schedule_string(input, "name"),
                        prompt: schedule_string(input, "prompt"),
                        request: schedule_string(input, "request"),
                        workspace,
                        directory,
                        model: schedule_string(input, "model"),
                        agent: schedule_string(input, "agent"),
                        variant: schedule_string(input, "variant"),
                        trust_project: self.trust_project,
                        enabled: input
                            .get("enabled")
                            .and_then(Value::as_bool)
                            .unwrap_or(true),
                        trigger: trigger(input)?,
                        timezone: schedule_string(input, "timezone"),
                    })
                    .map_err(schedule_change_error)?;
                schedule_output(&format!("Created schedule {}", schedule.name), &schedule)
            }
            _ => Err(CoreError::Invalid(format!(
                "unknown schedule action: {action}. The actions are create, list, update, delete, enable, disable, run and history."
            ))),
        }
    }
}

/// Whether `schedule` was made in the chat folder `folder` (canonical).
fn in_folder(schedule: &haarness_scheduler::Schedule, folder: &Path) -> bool {
    schedule
        .directory
        .as_deref()
        .and_then(|directory| haarness_core::paths::canonicalize(directory).ok())
        .is_some_and(|directory| directory == folder)
}

/// The call's working folder when it is a chat's own folder rather than the
/// project folder `project`.
fn chat_folder(project: &Path, context: &ToolContext) -> Option<PathBuf> {
    let project = haarness_core::paths::canonicalize(project).ok()?;
    let folder = haarness_core::paths::canonicalize(&context.workspace).ok()?;
    (folder != project).then_some(folder)
}

fn validate_schedule_input(input: &serde_json::Map<String, Value>) -> CoreResult<()> {
    for field in [
        "action",
        "id",
        "name",
        "request",
        "prompt",
        "workspace",
        "model",
        "agent",
        "variant",
        "timezone",
    ] {
        if input
            .get(field)
            .is_some_and(|value| !value.is_string() && !value.is_null())
        {
            return Err(CoreError::Invalid(format!(
                "schedule {field} must be a string or null"
            )));
        }
    }
    if input
        .get("enabled")
        .is_some_and(|value| !value.is_boolean())
    {
        return Err(CoreError::Invalid(
            "schedule enabled must be a boolean".into(),
        ));
    }
    if input.get("limit").is_some_and(|value| {
        value
            .as_u64()
            .is_none_or(|value| !(1..=500).contains(&value))
    }) {
        return Err(CoreError::Invalid(
            "schedule limit must be an integer from 1 through 500".into(),
        ));
    }
    Ok(())
}

fn schedule_string(input: &serde_json::Map<String, Value>, field: &str) -> Option<String> {
    input.get(field).and_then(Value::as_str).map(str::to_owned)
}

// Update JSON needs three states: omitted means unchanged, null means clear,
// and a string means replace.
#[allow(clippy::option_option)]
fn optional_string(input: &serde_json::Map<String, Value>, field: &str) -> Option<Option<String>> {
    input
        .contains_key(field)
        .then(|| schedule_string(input, field))
}

fn trigger(input: &serde_json::Map<String, Value>) -> CoreResult<Option<Trigger>> {
    input
        .get("trigger")
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map_err(|error| {
            CoreError::Invalid(format!(
                "invalid schedule trigger: {error}. A trigger is {{\"type\":\"interval\",\"seconds\":3600}} (60 or more), {{\"type\":\"cron\",\"expression\":\"0 9 * * 1-5\"}} or {{\"type\":\"once\",\"at\":\"2030-01-31T09:00:00+00:00\"}} (an RFC3339 time with its offset)."
            ))
        })
}

fn schedule_update(input: &serde_json::Map<String, Value>) -> CoreResult<UpdateSchedule> {
    Ok(UpdateSchedule {
        name: schedule_string(input, "name"),
        prompt: schedule_string(input, "prompt"),
        request: schedule_string(input, "request"),
        workspace: schedule_string(input, "workspace").map(PathBuf::from),
        model: optional_string(input, "model"),
        agent: optional_string(input, "agent"),
        variant: optional_string(input, "variant"),
        trust_project: None,
        enabled: input.get("enabled").and_then(Value::as_bool),
        trigger: trigger(input)?,
        timezone: optional_string(input, "timezone"),
    })
}

fn schedule_error(error: anyhow::Error) -> CoreError {
    CoreError::Tool(error.to_string())
}

/// A schedule the scheduler would not make or change, in its words, and
/// what the model sends instead: the forms a request is read in, a
/// structured trigger, the model's provider/model form, a cron the
/// computer's scheduler takes.
fn schedule_change_error(error: anyhow::Error) -> CoreError {
    let message = error.to_string();
    let advice = if message.contains("schedule request")
        || message.contains("schedule interval")
        || message.contains("invalid schedule time")
        || message.contains("invalid schedule date")
        || message.contains("needs a prompt")
        || message.contains("needs a time to run")
        || message.contains("prompt must follow")
    {
        Some(
            "Send request in one of these forms: 'in 10 minutes to <prompt>', 'every 2 hours to <prompt>', \
             'every day at 8am to <prompt>', 'every Monday at 8am to <prompt>', 'on 2030-01-31T09:00:00+00:00 to <prompt>'. \
             Or leave request out and send prompt with trigger: {\"type\":\"cron\",\"expression\":\"0 9 * * 1-5\"} \
             (9:00 on weekdays), {\"type\":\"interval\",\"seconds\":3600} or {\"type\":\"once\",\"at\":\"<RFC3339 time with offset>\"}.",
        )
    } else if message.contains("provider/model form") {
        Some(
            "Write model as provider/model (the provider's id, a slash, then the model's id), or leave model out to use the default model.",
        )
    } else if message.contains("cron") && message.contains("Windows Task Scheduler") {
        Some(
            "On Windows a cron schedule runs daily or weekly: keep its day-of-month and month fields *, or send an interval trigger instead.",
        )
    } else if message.contains("cron") {
        Some(
            "A cron expression has 5 fields: minute, hour, day of month, month and day of week, such as 0 9 * * 1-5 for 9:00 on weekdays.",
        )
    } else if message.contains("at most once a minute") {
        Some("Send an interval of 60 seconds or more.")
    } else {
        None
    };
    // The scheduler's own list of forms is said once, with the rest.
    let message = if message.starts_with("could not parse schedule request") {
        "The schedule request could not be read".to_owned()
    } else {
        message
    };
    CoreError::Tool(match advice {
        Some(advice) => format!("{message}. {advice}"),
        None => message,
    })
}

fn schedule_output<T: serde::Serialize>(title: &str, value: &T) -> CoreResult<ToolOutput> {
    let value = serde_json::to_value(value).map_err(|error| CoreError::Tool(error.to_string()))?;
    Ok(ToolOutput {
        text: serde_json::to_string_pretty(&value)
            .map_err(|error| CoreError::Tool(error.to_string()))?,
        metadata: json!({"title": title, "schedule": value}),
    })
}

/// The most bytes of skill names a call naming no skill is answered with.
const UNKNOWN_SKILL_NAMES: usize = 2_048;

/// The answer to a call naming no skill: the names the model may load, those
/// sharing a word with the name it tried first, as many as fit
/// [`UNKNOWN_SKILL_NAMES`]. The skill tool's own list may name only some.
fn unknown_skill(name: &str, infos: &[SkillInfo]) -> CoreError {
    let words = name
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| word.chars().count() > 1)
        .map(str::to_lowercase)
        .collect::<Vec<_>>();
    let mut names = infos
        .iter()
        .filter(|info| !info.execution.disable_model_invocation)
        .map(|info| info.name.as_str())
        .collect::<Vec<_>>();
    // Stable: each group keeps the registry's order.
    names.sort_by_key(|candidate| {
        let candidate = candidate.to_lowercase();
        !words.iter().any(|word| candidate.contains(word.as_str()))
    });
    if names.is_empty() {
        return CoreError::NotFound(format!("skill {name}. There are no skills to load."));
    }
    CoreError::NotFound(format!(
        "skill {name}. Call the skill tool with one of these exact names: {}.",
        haarness_core::some_names(&names, UNKNOWN_SKILL_NAMES)
    ))
}

fn skill_catalog_text(infos: &[SkillInfo]) -> String {
    if infos.is_empty() {
        return String::new();
    }
    let skills = infos
        .iter()
        .filter(|s| !s.execution.disable_model_invocation)
        .map(|info| (info.name.as_str(), info.description.as_str()))
        .collect::<Vec<_>>();
    haarness_core::skill_list(&skills)
}
impl ToolRegistry for NativeToolRegistry {
    fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        if let Some(tool) = self.tools.get(name) {
            return Some(tool.clone());
        }
        if let Some(mcp) = self
            .mcp
            .as_ref()
            .filter(|mcp| !mcp.resource_servers().is_empty())
        {
            let [list, read] = crate::mcp_resources::tools(mcp);
            match name {
                crate::mcp_resources::LIST => return Some(list),
                crate::mcp_resources::READ => return Some(read),
                _ => {}
            }
        }
        let definition = self
            .mcp
            .as_ref()?
            .tool_snapshot()
            .into_iter()
            .find(|tool| tool.name == name)?;
        // The server that listed the tool, not the text before the first
        // `__` of its name: a server's own name may hold `__` (`a__b`).
        let server = self.mcp.as_ref()?.tool_server(name)?;
        Some(Arc::new(McpProjectedTool {
            definition,
            server,
            registry: self.mcp.as_ref()?.clone(),
        }))
    }
    fn resource_servers(&self) -> Vec<String> {
        self.mcp
            .as_ref()
            .map(|mcp| mcp.resource_servers())
            .unwrap_or_default()
    }
    fn tool_server(&self, name: &str) -> Option<String> {
        self.mcp.as_ref()?.tool_server(name)
    }
    fn starting(&self) -> Option<futures::future::BoxFuture<'static, ()>> {
        self.mcp.as_ref()?.starting()
    }
    fn list(&self) -> Vec<ToolDefinition> {
        self.listed(|tool| tool.offered())
    }
    fn list_for(&self, thread: ThreadId) -> Vec<ToolDefinition> {
        self.listed(|tool| tool.offered() && tool.unavailable_to(thread).is_none())
    }
}

impl NativeToolRegistry {
    /// The native tools `keep` lets through, then the MCP ones, by name.
    fn listed(&self, keep: impl Fn(&Arc<dyn Tool>) -> bool) -> Vec<ToolDefinition> {
        let mut values: Vec<_> = self
            .tools
            .values()
            .filter(|tool| keep(tool))
            .map(|tool| tool.definition())
            .collect();
        if let Some(mcp) = &self.mcp {
            values.extend(mcp.tool_snapshot());
            // Only while a connected server declares resources: most expose
            // tools only, and the two tools would cost every request for
            // nothing.
            if !mcp.resource_servers().is_empty() {
                values.extend(crate::mcp_resources::definitions());
            }
        }
        values.sort_by(|a, b| a.name.cmp(&b.name));
        values
    }
}

struct WorkflowTool {
    coordinator: Arc<WorkflowCoordinator>,
}

#[async_trait]
impl Tool for WorkflowTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "workflow".into(),
            description: [
                "Manage and run durable Haarness workflows.",
                "This model-facing tool is exposed to a primary turn only after explicit workflow wording, explicit tools.workflow=true, or Ultracode activation. A discovered whenToUse description helps select among available workflows; it does not independently activate orchestration.",
                "Do not start a workflow for ordinary conversation, a focused edit, or a short sequential task. At most one top-level workflow should normally be active for a request. Child agents and workflow agents cannot create nested workflows unless their author explicitly grants tools.workflow=true.",
                "Reusable files live under .haarness/workflows/<name>.ts; compatible legacy workflow roots are also discovered.",
                "For a one-off inline workflow, prefer the restricted portable form: export const meta = { name: 'audit', phases: ['scan'] }; phase('scan'); const results = await parallel([() => agent('inspect A'), () => agent('inspect B')], { concurrencyLimit: 2 }); return results. Portable bodies expose args, phase, status, log, agent, tool, shell, workflow, parallel, and pipeline without direct filesystem/process/network globals.",
                "Use read to list workflows or return one source; start with exactly one of name, source, or path; wait/inspect/cancel/pause/resume/delete operate on a runID. name is the invocation read lists: a plugin's workflow is plugin:name.",
                "When source or path is supplied for start, it is authoritative and name is ignored. Do not include name expecting an additional lookup.",
                "start may set workflow-wide agent, model, and variant defaults; an individual agent call and phase model/variant metadata take precedence.",
                "Use create only when the user explicitly asks to persist the inline source. Creation never overwrites an existing file.",
                "Native workflow context supports runID, setPhase, setStatus, log, shell, tool, agent, parallel, pipeline, nested workflow, and agent follow-up/close.",
            ]
            .join(" "),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["read", "start", "wait", "inspect", "create", "cancel", "pause", "resume", "delete"],
                        "description":"read lists workflows or reads one by its invocation (name); start requires exactly one of name, path, or source; wait, inspect, cancel, pause, resume, and delete require runID; create persists source."
                    },
                    "name": {"type": "string", "description":"An existing workflow's invocation, exactly as read lists it, for read or start-by-name: a plugin's workflow is plugin:name (such as shipping:audit), never its bare name. Required with source for create. Omit for start when path or source is supplied."},
                    "args": {"description":"JSON value passed to the workflow. Native workflow arguments must match its declaration."},
                    "runID": {"type": "string", "description":"Exact workflow run UUID returned by start. Required for wait, inspect, cancel, pause, resume, and delete."},
                    "source": {"type": "string", "description":"Inline workflow source for a one-off start or explicit create. For start, use source without name."},
                    "path": {"type": "string", "description":"Workflow TypeScript file path, workspace-relative or absolute, for start. Alternative to name or source."},
                    "agent": {"type": "string", "description":"Workflow-wide agent profile default for start."},
                    "model": {"type": "string", "description":"Workflow-wide provider/model default for start."},
                    "variant": {"type": "string", "description":"Workflow-wide model variant default for start."},
                    "timeout": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Wait timeout in milliseconds (action=wait only). Expiry returns the latest running snapshot; it does not fail or cancel the workflow."
                    },
                    "executionTimeout": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Optional workflow-wide execution deadline in milliseconds (action=start only). Omit for the normal 30-minute limit; use only when the user requests a deadline."
                    },
                    "overwrite": {"type": "boolean", "const": false, "description":"Workflow creation never overwrites; omit this field or pass false."}
                },
                "required": ["action"],
                "additionalProperties": false
            }),
        }
    }

    fn side_effectful(&self) -> bool {
        // Child workflow turns own any workspace snapshots they need.
        false
    }

    async fn execute(&self, arguments: Value, context: ToolContext) -> CoreResult<ToolOutput> {
        if context.cancel.is_cancelled() {
            return Err(CoreError::Cancelled);
        }
        let input = arguments
            .as_object()
            .ok_or_else(|| CoreError::Invalid("workflow input must be an object".into()))?;
        validate_workflow_tool_input(input)?;
        let action = input
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| CoreError::Invalid("workflow action is required".into()))?;
        match action {
            "read" => {
                // The chat's own folder's workflows are this chat's too.
                let catalog = self.coordinator.catalog_for(Some(context.thread_id)).await;
                if let Some(name) = input.get("name").and_then(Value::as_str) {
                    let result = catalog.read_source(name).map_err(workflow_catalog_error)?;
                    Ok(ToolOutput {
                        text: result.source,
                        metadata: json!({"title": format!("Workflow {name}"), "name": name}),
                    })
                } else {
                    workflow_json_output("Workflows", &catalog.list(), json!({}))
                }
            }
            "create" => {
                let name = input.get("name").and_then(Value::as_str).ok_or_else(|| {
                    CoreError::Invalid("name is required for workflow create".into())
                })?;
                let source = input
                    .get("source")
                    .and_then(Value::as_str)
                    .ok_or_else(|| CoreError::Invalid("workflow create needs a source".into()))?;
                if input.get("overwrite").and_then(Value::as_bool) == Some(true) {
                    return Err(CoreError::Conflict(
                        "workflow create never overwrites an existing file".into(),
                    ));
                }
                let result = create_workflow_file(
                    &context.workspace,
                    self.coordinator.catalog().as_ref(),
                    name,
                    source,
                )
                .await?;
                workflow_json_output(&format!("Created workflow {name}"), &result, result.clone())
            }
            "start" => {
                // Inline source/path is authoritative if a
                // caller redundantly includes a name.
                let source = input
                    .get("source")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let path = input
                    .get("path")
                    .and_then(Value::as_str)
                    .map(|value| workflow_path(&context.workspace, value));
                let name = (source.is_none() && path.is_none())
                    .then(|| input.get("name").and_then(Value::as_str).map(str::to_owned))
                    .flatten();
                let timeout_ms = input
                    .get("executionTimeout")
                    .map(|value| {
                        value.as_u64().filter(|value| *value > 0).ok_or_else(|| {
                            CoreError::Invalid(
                                "workflow executionTimeout must be a positive integer".into(),
                            )
                        })
                    })
                    .transpose()?;
                let request = WorkflowStartRequest {
                    name,
                    source,
                    path,
                    args: input.get("args").cloned(),
                    agent: input
                        .get("agent")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    model: input
                        .get("model")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    variant: input
                        .get("variant")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    thread_id: Some(context.thread_id),
                    wait: false,
                    timeout_ms,
                };
                let result = self.coordinator.start(request).await?;
                let guidance = format!(
                    "Started workflow \"{}\" (run {}). It runs in the background; this conversation will be notified automatically when it finishes. Do not sleep or poll it. Use at most one wait/inspect only when its current state is required for your immediate next step; otherwise continue non-overlapping work or end your response.",
                    result.workflow_name, result.id
                );
                workflow_run_output(
                    &format!("Started workflow {}", result.workflow_name),
                    &result,
                    Some(&guidance),
                )
                .await
            }
            "wait" => {
                let run_id = workflow_run_id(input, "wait")?;
                let timeout = input
                    .get("timeout")
                    .map(|value| {
                        value
                            .as_u64()
                            .filter(|value| *value > 0)
                            .map(Duration::from_millis)
                            .ok_or_else(|| {
                                CoreError::Invalid(
                                    "workflow wait timeout must be a positive integer".into(),
                                )
                            })
                    })
                    .transpose()?;
                let claimed = self
                    .coordinator
                    .begin_launch_wait(run_id, context.thread_id);
                let wait = self.coordinator.wait(run_id, timeout);
                tokio::pin!(wait);
                let result = tokio::select! {
                    () = context.cancel.cancelled() => {
                        self.coordinator.end_launch_wait(run_id, claimed, false).await;
                        return Err(CoreError::Cancelled);
                    }
                    result = &mut wait => result,
                };
                let result = match result {
                    Ok(result) => result,
                    Err(error) => {
                        self.coordinator
                            .end_launch_wait(run_id, claimed, false)
                            .await;
                        return Err(error);
                    }
                };
                let terminal = matches!(
                    result.status,
                    haarness_protocol::WorkflowRunStatus::Completed
                        | haarness_protocol::WorkflowRunStatus::Failed
                        | haarness_protocol::WorkflowRunStatus::Cancelled
                );
                self.coordinator
                    .end_launch_wait(run_id, claimed, terminal)
                    .await;
                let mut output =
                    workflow_run_output(&format!("Workflow {run_id}"), &result, None).await?;
                // This wait took the result the chat that started the run was
                // owed: no message of its end follows (see `end_launch_wait`).
                if claimed && terminal {
                    output.metadata["handedOver"] = json!(true);
                }
                Ok(output)
            }
            "inspect" => {
                let run_id = workflow_run_id(input, "inspect")?;
                let result = self.coordinator.get(run_id, None).await?;
                workflow_run_output(&format!("Workflow {run_id}"), &result, None).await
            }
            "cancel" => {
                let run_id = workflow_run_id(input, "cancel")?;
                let result = self.coordinator.cancel(run_id).await?;
                workflow_run_output(&format!("Cancelled workflow {run_id}"), &result, None).await
            }
            "pause" => {
                let run_id = workflow_run_id(input, "pause")?;
                let result = self.coordinator.pause(run_id).await?;
                workflow_run_output(&format!("Paused workflow {run_id}"), &result, None).await
            }
            "resume" => {
                let run_id = workflow_run_id(input, "resume")?;
                let result = self.coordinator.resume(run_id).await?;
                workflow_run_output(&format!("Resumed workflow {run_id}"), &result, None).await
            }
            "delete" => {
                let run_id = workflow_run_id(input, "delete")?;
                if !self.coordinator.delete(run_id).await? {
                    return Err(CoreError::NotFound(format!("workflow run {run_id}")));
                }
                workflow_json_output(
                    &format!("Deleted workflow {run_id}"),
                    &json!({"id": run_id}),
                    json!({"runID": run_id}),
                )
            }
            _ => Err(CoreError::Invalid(format!(
                "unknown workflow action: {action}"
            ))),
        }
    }
}

/// A workflow file a `start` names: relative to the folder the call works
/// in, or in the home folder for `~/…`, as for the file tools.
fn workflow_path(workspace: &Path, value: &str) -> String {
    let value = haarness_core::expand_home(value);
    let path = Path::new(value.as_ref());
    if path.is_relative() {
        workspace.join(path).display().to_string()
    } else {
        value.into_owned()
    }
}

fn validate_workflow_tool_input(input: &serde_json::Map<String, Value>) -> CoreResult<()> {
    for field in [
        "action", "name", "runID", "source", "path", "agent", "model", "variant",
    ] {
        if input.get(field).is_some_and(|value| !value.is_string()) {
            return Err(CoreError::Invalid(format!(
                "workflow {field} must be a string"
            )));
        }
    }
    if input
        .get("timeout")
        .is_some_and(|value| value.as_u64().filter(|timeout| *timeout > 0).is_none())
    {
        return Err(CoreError::Invalid(
            "workflow timeout must be a positive integer".into(),
        ));
    }
    if input
        .get("executionTimeout")
        .is_some_and(|value| value.as_u64().filter(|timeout| *timeout > 0).is_none())
    {
        return Err(CoreError::Invalid(
            "workflow executionTimeout must be a positive integer".into(),
        ));
    }
    let action = input.get("action").and_then(Value::as_str);
    if action == Some("start") && input.contains_key("timeout") {
        return Err(CoreError::Invalid(
            "workflow timeout is for action=wait; use executionTimeout for an explicit start deadline"
                .into(),
        ));
    }
    if action != Some("start") && input.contains_key("executionTimeout") {
        return Err(CoreError::Invalid(
            "workflow executionTimeout is only valid for action=start".into(),
        ));
    }
    if input
        .get("overwrite")
        .is_some_and(|value| !value.is_boolean())
    {
        return Err(CoreError::Invalid(
            "workflow overwrite must be a boolean".into(),
        ));
    }
    Ok(())
}

async fn create_workflow_file(
    workspace: &Path,
    catalog: &haarness_workflow_catalog::WorkflowCatalog,
    name: &str,
    source: &str,
) -> CoreResult<Value> {
    if !safe_workflow_slug(name) {
        return Err(CoreError::Invalid(
            "workflow name must be a lowercase slug beginning with a letter or digit and containing only letters, digits, '-' or '_'"
                .into(),
        ));
    }
    let workspace = dunce::simplified(
        &tokio::fs::canonicalize(workspace)
            .await
            .map_err(tool_error)?,
    )
    .to_path_buf();
    let directory = workspace.join(".haarness/workflows");
    tokio::fs::create_dir_all(&directory)
        .await
        .map_err(tool_error)?;
    let canonical_directory = dunce::simplified(
        &tokio::fs::canonicalize(&directory)
            .await
            .map_err(tool_error)?,
    )
    .to_path_buf();
    if !canonical_directory.starts_with(&workspace) {
        return Err(CoreError::PermissionDenied(
            "workflow directory escapes the workspace".into(),
        ));
    }
    let target = canonical_directory.join(format!("{name}.ts"));
    let definition = catalog
        .inspect_source(source, target.display().to_string())
        .map_err(workflow_catalog_error)?;
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)
        .await
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                CoreError::Conflict(format!("workflow already exists: {}", target.display()))
            } else {
                tool_error(error)
            }
        })?;
    file.write_all(source.as_bytes())
        .await
        .map_err(tool_error)?;
    file.flush().await.map_err(tool_error)?;
    Ok(json!({
        "path": target,
        "meta": definition.meta,
        "findings": definition.findings,
    }))
}

fn safe_workflow_slug(value: &str) -> bool {
    let mut characters = value.chars();
    let Some(first) = characters.next() else {
        return false;
    };
    value.len() <= 128
        && (first.is_ascii_lowercase() || first.is_ascii_digit())
        && characters.all(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || matches!(character, '-' | '_')
        })
}

fn workflow_run_id(input: &serde_json::Map<String, Value>, action: &str) -> CoreResult<WorkflowId> {
    let value = input
        .get("runID")
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::Invalid(format!("runID is required for workflow {action}")))?;
    uuid::Uuid::parse_str(value)
        .map(WorkflowId)
        .map_err(|error| CoreError::Invalid(format!("invalid workflow runID: {error}")))
}

const WORKFLOW_SUMMARY_AGENT_LIMIT: usize = 20;
const WORKFLOW_SUMMARY_LOG_LIMIT: usize = 5;

fn workflow_run_summary(run: &WorkflowRun) -> Value {
    let counts = run.agents.iter().fold([0_u64; 4], |mut counts, agent| {
        let index = match agent.status {
            WorkflowRunAgentStatus::Running => 0,
            WorkflowRunAgentStatus::Completed => 1,
            WorkflowRunAgentStatus::Failed => 2,
            WorkflowRunAgentStatus::Cancelled => 3,
        };
        counts[index] += 1;
        counts
    });
    let agents = run
        .agents
        .iter()
        .take(WORKFLOW_SUMMARY_AGENT_LIMIT)
        .map(|agent| {
            json!({
                "id": agent.id,
                "label": agent.label,
                "agent": agent.agent,
                "phase": agent.phase,
                "status": agent.status,
                "threadID": agent.thread_id,
                "model": agent.model,
                "variant": agent.variant,
                "error": agent.error.as_deref().map(|error| compact_workflow_text(error, 500)),
            })
        })
        .collect::<Vec<_>>();
    let logs = run
        .logs
        .iter()
        .rev()
        .take(WORKFLOW_SUMMARY_LOG_LIMIT)
        .rev()
        .map(|entry| {
            json!({
                "sequence": entry.sequence,
                "time": entry.time,
                "message": compact_workflow_text(&entry.message, 500),
                "phase": entry.phase,
                "source": entry.source,
            })
        })
        .collect::<Vec<_>>();
    let warnings = run
        .warnings
        .iter()
        .rev()
        .take(WORKFLOW_SUMMARY_LOG_LIMIT)
        .rev()
        .map(|warning| {
            json!({
                "time": warning.time,
                "message": compact_workflow_text(&warning.message, 500),
                "phase": warning.phase,
                "requestedModel": warning.requested_model,
                "resolvedModel": warning.resolved_model,
            })
        })
        .collect::<Vec<_>>();
    let terminal = matches!(
        run.status,
        WorkflowRunStatus::Completed
            | WorkflowRunStatus::Failed
            | WorkflowRunStatus::Cancelled
            | WorkflowRunStatus::Interrupted
    );
    json!({
        "runID": run.id,
        "threadID": run.thread_id,
        "workflowName": run.workflow_name,
        "status": run.status,
        "phase": run.phase,
        "time": run.time,
        "agentCounts": {
            "total": run.agents.len(),
            "running": counts[0],
            "completed": counts[1],
            "failed": counts[2],
            "cancelled": counts[3],
        },
        "agents": agents,
        "omittedAgents": run.agents.len().saturating_sub(WORKFLOW_SUMMARY_AGENT_LIMIT),
        "recentLogs": logs,
        "warnings": warnings,
        "omittedWarnings": run.warnings.len().saturating_sub(WORKFLOW_SUMMARY_LOG_LIMIT),
        "result": terminal.then(|| run.result.clone()).flatten(),
        "error": terminal.then(|| run.error.as_deref().map(|error| compact_workflow_text(error, 2_000))).flatten(),
    })
}

fn compact_workflow_text(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let value = chars.by_ref().take(max_chars).collect::<String>();
    if chars.next().is_some() {
        format!("{value}…")
    } else {
        value
    }
}

async fn workflow_run_output(
    title: &str,
    run: &WorkflowRun,
    guidance: Option<&str>,
) -> CoreResult<ToolOutput> {
    let summary = serde_json::to_string_pretty(&workflow_run_summary(run))
        .map_err(|error| CoreError::Storage(error.to_string()))?;
    let text = guidance.map_or(summary.clone(), |guidance| {
        format!("{guidance}\n\n{summary}")
    });
    let mut output = truncate_output(text).await?;
    let mut metadata = match output.metadata {
        Value::Object(object) => object,
        _ => serde_json::Map::new(),
    };
    metadata.insert("title".into(), title.into());
    metadata.insert("runID".into(), json!(run.id));
    metadata.insert("workflowStatus".into(), json!(run.status));
    output.metadata = Value::Object(metadata);
    Ok(output)
}

fn workflow_json_output<T: serde::Serialize>(
    title: &str,
    value: &T,
    mut metadata: Value,
) -> CoreResult<ToolOutput> {
    if let Value::Object(ref mut object) = metadata {
        object.insert("title".into(), title.into());
    }
    Ok(ToolOutput {
        text: serde_json::to_string_pretty(value)
            .map_err(|error| CoreError::Storage(error.to_string()))?,
        metadata,
    })
}

fn workflow_catalog_error(error: haarness_workflow_catalog::CatalogError) -> CoreError {
    match error {
        haarness_workflow_catalog::CatalogError::NotFound(name) => {
            CoreError::NotFound(format!("workflow {name}"))
        }
        haarness_workflow_catalog::CatalogError::Read { path, message } => {
            CoreError::Invalid(format!("workflow {path}: {message}"))
        }
    }
}

struct McpProjectedTool {
    definition: ToolDefinition,
    server: String,
    registry: Arc<dyn McpRegistry>,
}
#[async_trait]
impl Tool for McpProjectedTool {
    fn definition(&self) -> ToolDefinition {
        self.definition.clone()
    }
    fn side_effectful(&self) -> bool {
        // Projected tools may mutate their remote service, but the host cannot
        // attribute that to a local workspace checkpoint.
        false
    }
    async fn execute(&self, arguments: Value, context: ToolContext) -> CoreResult<ToolOutput> {
        // MCP calls have no time limit of their own, so Stop must be able to
        // abandon one that hangs.
        let result = tokio::select! {
            biased;
            () = context.cancel.cancelled() => Err(CoreError::Cancelled),
            result = self.registry.call(&self.server, &self.definition.name, arguments) => result,
        };
        match result {
            Ok(output) => capped_mcp_output(output, &tool_output_dir()).await,
            // A failure's text is cut too: the model reads it all the same.
            Err(CoreError::Tool(text)) => Err(CoreError::Tool(
                match cut_mcp_text(text.clone(), &tool_output_dir(), true).await {
                    Ok((cut, _)) => cut.text,
                    Err(_) => text,
                },
            )),
            Err(error) => Err(error),
        }
    }
}

/// One call of a tool a script makes (Code Mode, a workflow): an MCP result
/// it gets back is kept whole for it alone (see [`take_whole_mcp_output`]),
/// and what is kept for it goes when it does.
pub(crate) struct ScriptCall(u64);

tokio::task_local! {
    /// The script's call a tool runs for. The model's own calls run for
    /// none, so nothing is kept for them.
    static SCRIPT_CALL: u64;
}

impl ScriptCall {
    pub(crate) fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self(NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
    }

    /// Run `call`, the tool this call runs, as this call.
    pub(crate) async fn run<F: Future>(&self, call: F) -> F::Output {
        SCRIPT_CALL.scope(self.0, call).await
    }
}

impl Drop for ScriptCall {
    fn drop(&mut self) {
        WHOLE_OUTPUTS.lock().retain(|kept| kept.call != self.0);
    }
}

/// An MCP result [`capped_mcp_output`] cut for the model, or laid out,
/// kept for the script's call that made it, which is not the model and
/// gets the whole text and the server's own metadata.
struct WholeOutput {
    /// The [`ScriptCall`] it is kept for.
    call: u64,
    /// The file the cut text names, or `None` for JSON that fit once laid
    /// out, which is not cut, and for a cut whose whole could not be saved.
    file: Option<PathBuf>,
    /// The cut text the call gave, by its length and hash: what a script is
    /// handed must start with it (hooks may add to its end), so a server
    /// that names this file in its own short result gets nothing. A text
    /// that is not cut names no file, so it must be all that is handed.
    cut: (usize, [u8; 32]),
    /// The server's text when the file holds another form of it (JSON
    /// laid out a value a line) or there is no file, else `None`: the file
    /// is the text.
    text: Option<String>,
    metadata: Value,
}

/// The MCP results kept for scripts' calls still running, newest last: at
/// most [`WHOLE_OUTPUTS_KEPT`], and texts of [`WHOLE_TEXT_BYTES_KEPT`]
/// together. Each is taken once, by its own call; one let go meanwhile
/// leaves a script the text the model would read.
static WHOLE_OUTPUTS: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::VecDeque<WholeOutput>>,
> = std::sync::LazyLock::new(Default::default);
const WHOLE_OUTPUTS_KEPT: usize = 256;
const WHOLE_TEXT_BYTES_KEPT: usize = 32 * 1024 * 1024;

/// An MCP tool's output as the model takes it: its text cut as described
/// at [`cut_mcp_text`], with the whole saved in `directory` for the model to
/// read, and its metadata as the server gave it (MCP App pages read it),
/// with `truncated` and `outputPath` beside it when the text was cut.
/// Structured content that uses one of those names moves under
/// `structuredContent`, as for the names Haarness fills itself.
async fn capped_mcp_output(output: ToolOutput, directory: &Path) -> CoreResult<ToolOutput> {
    let ToolOutput { text, metadata } = output;
    let script = SCRIPT_CALL.try_with(|call| *call).ok();
    let whole = script.map(|_| text.clone());
    let (capped, saved) = cut_mcp_text(text, directory, false).await?;
    // Not cut: as it came, or its JSON laid out.
    let Value::Object(cut) = capped.metadata else {
        if let (Some(call), Some(whole)) = (script, whole)
            && capped.text != whole
        {
            keep_whole_output(WholeOutput {
                call,
                file: None,
                cut: (capped.text.len(), cut_fingerprint(capped.text.as_bytes())),
                text: Some(whole),
                metadata: metadata.clone(),
            });
        }
        return Ok(ToolOutput {
            text: capped.text,
            metadata,
        });
    };
    let mut merged = match metadata.clone() {
        Value::Null => serde_json::Map::new(),
        // Both names are Haarness's whether or not a file was saved, so a
        // server's own `outputPath` never reads as where the whole is.
        Value::Object(object) if !CUT_KEYS.iter().any(|key| object.contains_key(*key)) => object,
        Value::Object(mut object) => {
            let mut own = serde_json::Map::new();
            for key in ["attachments", "diffs", "mcp_app"] {
                if let Some(value) = object.remove(key) {
                    own.insert(key.into(), value);
                }
            }
            own.insert("structuredContent".into(), Value::Object(object));
            own
        }
        other => serde_json::Map::from_iter([("structuredContent".to_owned(), other)]),
    };
    merged.extend(cut);
    if let (Some(call), Some(whole)) = (script, whole) {
        // With no file saved (a full disk), the script gets the whole from
        // memory.
        let (file, text) = match saved {
            Some((file, reformatted)) => (Some(file), reformatted.then_some(whole)),
            None => (None, Some(whole)),
        };
        keep_whole_output(WholeOutput {
            call,
            file,
            cut: (capped.text.len(), cut_fingerprint(capped.text.as_bytes())),
            text,
            metadata,
        });
    }
    Ok(ToolOutput {
        text: capped.text,
        metadata: Value::Object(merged),
    })
}

/// The metadata a cut MCP text carries (see [`capped_mcp_output`]).
const CUT_KEYS: [&str; 2] = ["truncated", "outputPath"];

fn keep_whole_output(kept: WholeOutput) {
    keep_within(
        &mut WHOLE_OUTPUTS.lock(),
        kept,
        WHOLE_OUTPUTS_KEPT,
        WHOLE_TEXT_BYTES_KEPT,
    );
}

/// Adds `kept` to `outputs`, the oldest going first past `most` of them,
/// and past `most_bytes` of texts the oldest of those holding text, so one
/// large text never costs other calls their files. A text larger than
/// `most_bytes` on its own is not kept: its call gets what the model gets.
fn keep_within(
    outputs: &mut std::collections::VecDeque<WholeOutput>,
    kept: WholeOutput,
    most: usize,
    most_bytes: usize,
) {
    let bytes = |kept: &WholeOutput| kept.text.as_ref().map_or(0, String::len);
    if bytes(&kept) > most_bytes {
        return;
    }
    outputs.push_back(kept);
    while outputs.len() > most {
        outputs.pop_front();
    }
    while outputs.iter().map(bytes).sum::<usize>() > most_bytes {
        let Some(oldest) = outputs.iter().position(|kept| kept.text.is_some()) else {
            break;
        };
        outputs.remove(oldest);
    }
}

fn cut_fingerprint(text: &[u8]) -> [u8; 32] {
    use sha2::Digest as _;
    sha2::Sha256::digest(text).into()
}

/// What script's call `call` gets for `output`, an MCP result
/// [`capped_mcp_output`] cut, or laid out, for that very call: the whole
/// text as the server wrote it and the server's own metadata, taken once,
/// with the file that holds the whole when there is one. `None` for any
/// other output, so neither another call's result with the same text nor
/// a file a server names in its structured content reaches the script.
pub(crate) async fn take_whole_mcp_output(
    call: &ScriptCall,
    output: &ToolOutput,
) -> Option<(String, Value, Option<PathBuf>)> {
    // All that was kept for the call goes now, whatever is handed back.
    let own: std::collections::VecDeque<WholeOutput> = {
        let mut outputs = WHOLE_OUTPUTS.lock();
        let (own, others) = std::mem::take(&mut *outputs)
            .into_iter()
            .partition(|kept| kept.call == call.0);
        *outputs = others;
        own
    };
    // A cut names the file that holds the whole, unless none could be saved.
    let truncated = output.metadata.get("truncated") == Some(&Value::Bool(true));
    let named = match output.metadata.get("outputPath") {
        Some(path) if truncated => Some(Path::new(path.as_str()?)),
        _ => None,
    };
    let kept = own.into_iter().rev().find(|kept| {
        let (length, hash) = kept.cut;
        let text = output.text.as_bytes();
        let start = if truncated {
            text.get(..length)
        } else {
            (text.len() == length).then_some(text)
        };
        kept.file.as_deref() == named && start.is_some_and(|start| cut_fingerprint(start) == hash)
    })?;
    let text = match (kept.text, &kept.file) {
        (Some(text), _) => text,
        (None, Some(file)) => tokio::fs::read_to_string(file).await.ok()?,
        (None, None) => return None,
    };
    Some((text, kept.metadata, kept.file))
}

#[derive(Clone, Copy)]
enum Kind {
    Read,
    ImageGenerate,
    VideoGenerate,
    List,
    Glob,
    Grep,
    Write,
    Edit,
    MultiEdit,
    ApplyPatch,
    Bash,
    BashOutput,
    BashStop,
    WebFetch,
    Question,
    /// Legacy Haarness spelling retained for existing providers/scripts.
    Todo,
    TodoWrite,
    TodoRead,
    Skill,
    Task,
    GetGoal,
    UpdateGoal,
    ProposeGoalCriteria,
}
struct BuiltinTool {
    kind: Kind,
    client: reqwest::Client,
    skills: Option<Arc<dyn SkillRegistry>>,
    skill_catalog: Arc<str>,
    instructions: Arc<InstructionDiscovery>,
}
#[async_trait]
impl Tool for BuiltinTool {
    fn parallel_safe(&self, _arguments: &Value) -> bool {
        // A task delegation is an independent child agent whose own tools
        // are checked on the child's turn; several may run side by side,
        // bounded by execution.subagent_concurrency in the runtime.
        matches!(
            self.kind,
            Kind::Read | Kind::List | Kind::Glob | Kind::Grep | Kind::WebFetch | Kind::Task
        )
    }
    fn validation_schema(&self) -> Value {
        let mut schema = self.definition().input_schema;
        match self.kind {
            Kind::Read => {
                // The workflow host uses the same read permission path when
                // materializing file context, with richer output for media.
                schema["properties"]["_workflowFileContext"] = json!({"type":"boolean"});
            }
            Kind::Bash => {
                // Existing shell clients use this alias; the provider schema
                // continues to teach the canonical `timeout` field.
                schema["properties"]["timeout_ms"] = schema["properties"]["timeout"].clone();
            }
            Kind::Task => {
                // run_subagent already treats blank/invented strings as a new
                // child request. Real IDs still undergo existence/ownership checks.
                schema["properties"]["task_id"] = json!({"type":"string"});
                schema["properties"]["taskId"] = json!({"type":"string"});
                schema["properties"]["subagent_type"] = schema["properties"]["agent"].clone();
                schema["properties"]["model"] = json!({"type":["string","null"]});
            }
            Kind::Todo | Kind::TodoWrite => {
                let field = if matches!(self.kind, Kind::Todo) {
                    "items"
                } else {
                    "todos"
                };
                let mut entries = schema["properties"][field].clone();
                // The durable todo contract supplies a medium priority when omitted.
                entries["items"]["required"] = json!(["content", "status"]);
                schema["properties"]["items"] = entries.clone();
                schema["properties"]["todos"] = entries;
                schema["required"] = json!([]);
                schema["anyOf"] = json!([{"required":["items"]},{"required":["todos"]}]);
            }
            _ => {}
        }
        schema
    }

    /// A shell call whose command is a list of words (other agents' shells
    /// take it so) runs those words as one line of POSIX shell, where the
    /// shell reads POSIX quoting; cmd.exe does not, and there the call is
    /// refused with the field's type.
    fn aliased_arguments(&self, arguments: &Value) -> Option<Value> {
        let mut definition = self.definition();
        definition.input_schema = self.validation_schema();
        if matches!(self.kind, Kind::Bash)
            && arguments.get("command").is_some_and(Value::is_array)
            && haarness_core::agent_shell::current().posix()
        {
            return haarness_core::shell_call_from_words(&definition, arguments);
        }
        haarness_core::with_field_aliases(&definition, arguments)
    }

    fn definition(&self) -> ToolDefinition {
        if matches!(self.kind, Kind::Skill) {
            return ToolDefinition {
                name: "skill".into(),
                description: format!("{SKILL_DESCRIPTION}{}", self.skill_catalog),
                input_schema: json!({"type":"object","properties":{"name":{"type":"string","description":"Exact skill name from the available skills catalog."},"arguments":{"type":"string"}},"required":["name"],"additionalProperties":false}),
            };
        }
        let bash_text = if matches!(self.kind, Kind::Bash) {
            bash_description(&haarness_core::agent_shell::current())
        } else {
            String::new()
        };
        let (name, description, properties, required) = match self.kind {
            Kind::Read => (
                "read",
                READ_DESCRIPTION,
                json!({
                    "path":{"type":"string","description":"Workspace-relative or absolute path to the text, image, PDF, audio, or video file to read."},
                    "offset":{"type":"integer","minimum":0,"description":"Zero-based line offset. Defaults to 0."},
                    "limit":{"type":"integer","minimum":1,"maximum":20000,"description":"Maximum lines to return. Defaults to 2000; one read returns at most 2000 lines or 50 KB."}
                }),
                vec!["path"],
            ),
            Kind::ImageGenerate => (
                "image_generate",
                IMAGE_GENERATE_DESCRIPTION,
                json!({
                    "prompt":{"type":"string","minLength":1,"maxLength":20000,"description":"Visual prompt for the requested image."},
                    "model":{"type":"string","minLength":1,"maxLength":200,"description":"Optional backend model id; defaults to gpt-image-2 for the OpenAI Images endpoint."},
                    "size":{"type":"string","enum":["auto","1024x1024","1536x1024","1024x1536"],"description":"Optional image size supported by the backend."}
                }),
                vec!["prompt"],
            ),
            Kind::VideoGenerate => (
                "video_generate",
                VIDEO_GENERATE_DESCRIPTION,
                json!({
                    "prompt":{"type":"string","minLength":1,"maxLength":20000,"description":"Prompt for the requested video."},
                    "model":{"type":"string","minLength":1,"maxLength":200,"description":"Optional backend model id."},
                    "aspectRatio":{"type":"string","enum":["16:9","9:16"]},
                    "duration":{"type":"integer","minimum":1,"maximum":30}
                }),
                vec!["prompt"],
            ),
            Kind::List => (
                "list",
                LIST_DESCRIPTION,
                json!({"path":{"type":"string","description":"Workspace-relative or absolute directory path to list."}}),
                vec!["path"],
            ),
            Kind::Glob => (
                "glob",
                GLOB_DESCRIPTION,
                json!({
                    "pattern":{"type":"string","description":"Glob pattern matched beneath path, for example '*.rs' or 'src/**/*.ts'."},
                    "path":{"type":"string","description":"Directory to search. Omit this field to use the workspace; do not pass null or the string 'undefined'."}
                }),
                vec!["pattern"],
            ),
            Kind::Grep => (
                "grep",
                GREP_DESCRIPTION,
                json!({
                    "pattern":{"type":"string","description":"Rust regular expression to search for in file contents."},
                    "path":{"type":"string","description":"File or directory to search. Omit this field to use the workspace."}
                }),
                vec!["pattern"],
            ),
            Kind::Write => (
                "write",
                WRITE_DESCRIPTION,
                json!({
                    "path":{"type":"string","description":"Workspace-relative or absolute destination file path."},
                    "content":{"type":"string","description":"Complete UTF-8 contents to write."}
                }),
                vec!["path", "content"],
            ),
            Kind::Edit => (
                "edit",
                EDIT_DESCRIPTION,
                json!({
                    "path":{"type":"string","description":"Workspace-relative or absolute UTF-8 file path to modify."},
                    "old":{"type":"string","description":"Exact text to replace. It must occur exactly once."},
                    "new":{"type":"string","description":"Replacement text."}
                }),
                vec!["path", "old", "new"],
            ),
            Kind::MultiEdit => (
                "multiedit",
                MULTIEDIT_DESCRIPTION,
                json!({
                    "path":{"type":"string","description":"Workspace-relative or absolute UTF-8 file path to modify."},
                    "edits":{"type":"array","minItems":1,"maxItems":100,"items":{"type":"object","properties":{
                        "old":{"type":"string","minLength":1,"description":"Exact text to replace."},
                        "new":{"type":"string","description":"Replacement text."},
                        "replaceAll":{"type":"boolean","default":false,"description":"Replace every occurrence instead of requiring exactly one."}
                    },"required":["old","new"],"additionalProperties":false}}
                }),
                vec!["path", "edits"],
            ),
            Kind::ApplyPatch => (
                "apply_patch",
                APPLY_PATCH_DESCRIPTION,
                json!({"input":{"type":"string","description":"Complete V4A patch text describing every file operation."}}),
                vec!["input"],
            ),
            Kind::Bash => (
                "bash",
                bash_text.as_str(),
                json!({
                    "command":{"type":"string","description":"Shell command to execute."},
                    "timeout":{"type":"integer","minimum":0,"description":"Optional timeout in milliseconds; defaults to the configured deadline (normally 120000). Zero disables the deadline."},
                    "workdir":{"type":"string","description":"Workspace-relative or absolute working directory. Omit to use the workspace; prefer this over a cd prefix."},
                    "run_in_background":{"type":"boolean","default":false,"description":"Return at once with the command's id and let it run on; you are told when it ends."}
                }),
                vec!["command"],
            ),
            Kind::BashOutput => (
                "bash_output",
                BASH_OUTPUT_DESCRIPTION,
                json!({
                    "id":{"type":"string","description":"The command's id, from its bash result. Omit it to list this chat's commands."},
                    "wait_seconds":{"type":"integer","minimum":0,"default":0,"description":"Wait up to this many seconds (at most 300; a longer wait waits 300) for what until names before answering; 0 answers at once."},
                    "until":{"type":"string","enum":["exit","quiet","match"],"default":"exit","description":"What a wait waits for: the command ending (exit), no output for quiet_seconds (quiet), or a line matching pattern (match)."},
                    "pattern":{"type":"string","minLength":1,"description":"For until=match: a regular expression in Rust syntax, matched against each line (text that is no valid expression is looked for as written); begin it with (?i) to ignore case."},
                    "quiet_seconds":{"type":"integer","minimum":1,"default":5,"description":"For until=quiet: how many seconds without output count as quiet (at most 300)."},
                    "cursor":{"type":"integer","minimum":0,"description":"Read from this cursor, from an earlier result, instead of from your last read."},
                    "tail_lines":{"type":"integer","minimum":1,"description":"Keep only the last this many lines of what is returned."}
                }),
                vec![],
            ),
            Kind::BashStop => (
                "bash_stop",
                BASH_STOP_DESCRIPTION,
                json!({
                    "id":{"type":"string","minLength":1,"description":"The command's id, from its bash result or bash_output."},
                    "signal":{"type":"string","enum":["INT","TERM","KILL"],"description":"Send only this signal instead of the interrupt, terminate, kill sequence."}
                }),
                vec!["id"],
            ),
            Kind::WebFetch => (
                "webfetch",
                WEBFETCH_DESCRIPTION,
                json!({
                    "url":{"type":"string","description":"Fully formed HTTP or HTTPS URL to fetch."},
                    "format":{"type":"string","enum":["markdown","raw"],"default":"markdown","description":"Return converted markdown (default) or the raw response body."}
                }),
                vec!["url"],
            ),
            Kind::Question => (
                "question",
                QUESTION_DESCRIPTION,
                json!({
                    "prompt":{"type":"string","description":"Single concise question shown to the user."},
                    "choices":{"type":"array","items":{"type":"string"},"description":"Optional answer labels. Put a recommended choice first and suffix it with '(Recommended)'. Do not include Other when custom is enabled."},
                    "multiple":{"type":"boolean","default":false,"description":"Allow selection of more than one choice. Defaults to false."},
                    "custom":{"type":"boolean","default":true,"description":"Allow a free-form answer. Defaults to true; set false only when every valid answer is represented by a choice, so false requires at least one choice."}
                }),
                vec!["prompt"],
            ),
            Kind::Todo => (
                "todo",
                "Legacy alias of todowrite. Use todowrite for new calls. This call replaces the current task list and follows the same planning rules: use it for non-trivial multi-step work, keep normally one item in_progress, and update statuses promptly.",
                json!({"items":{"type":"array","items":{"type":"object","properties":{"content":{"type":"string"},"status":{"type":"string","enum":["pending","in_progress","completed","cancelled"]},"priority":{"type":"string","enum":["high","medium","low"]}},"required":["content","status"],"additionalProperties":false}}}),
                vec!["items"],
            ),
            Kind::TodoWrite => (
                "todowrite",
                TODO_DESCRIPTION,
                json!({"todos":{"type":"array","items":{"type":"object","properties":{"content":{"type":"string"},"status":{"type":"string","enum":["pending","in_progress","completed","cancelled"]},"priority":{"type":"string","enum":["high","medium","low"]}},"required":["content","status","priority"],"additionalProperties":false}}}),
                vec!["todos"],
            ),
            Kind::TodoRead => ("todoread", TODO_READ_DESCRIPTION, json!({}), vec![]),
            Kind::Skill => unreachable!("skill definition is built above"),
            Kind::Task => (
                "task",
                TASK_DESCRIPTION,
                json!({
                    "prompt":{"type":"string","description":"Detailed autonomous task instructions, including whether to edit or only investigate and how to verify the result. For concurrent siblings, state an exclusive file/topic boundary and require the child to report cross-scope dependencies instead of auditing a sibling's scope."},
                    "agent":{"type":"string","description":"Subagent profile; defaults to general. Built-ins are build, plan, review, explore, and general; configured custom subagent IDs are also accepted."},
                    "description":{"type":"string","description":"Short human-readable task label."},
                    "task_id":{"type":"string","minLength":1,"pattern":"^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[1-8][0-9a-fA-F]{3}-[89abAB][0-9a-fA-F]{3}-[0-9a-fA-F]{12}$","description":"Exact prior Haarness child thread UUID returned by an earlier task call. Omit this field entirely when creating a new child; never invent a label, ULID, empty string, or placeholder such as 'new'."},
                    "background":{"type":"boolean","default":false,"description":TASK_BACKGROUND_DESCRIPTION}
                }),
                vec!["prompt"],
            ),
            Kind::GetGoal => ("get_goal", GET_GOAL_DESCRIPTION, json!({}), vec![]),
            Kind::UpdateGoal => (
                "update_goal",
                UPDATE_GOAL_DESCRIPTION,
                json!({
                    "status":{"type":"string","enum":["complete","blocked"],"description":"Required. complete means the objective and all criteria are proven; blocked means the same blocker recurred for at least three consecutive goal turns. Completing requires next_step_question; blocked does not."},
                    "reason":{"type":"string","description":"One short sentence citing completion evidence or identifying the recurring blocker."},
                    "next_step_question":{
                        "type":"object",
                        "description":"Required when status is complete. Use the user's conversation language. The completion prompt must offer Edit, New, Clear, and Dismiss choices, each with a short label and one-sentence description.",
                        "properties":{
                            "title":{"type":"string","minLength":1},
                            "edit":{"type":"object","properties":{"label":{"type":"string","minLength":1},"description":{"type":"string","minLength":1}},"required":["label","description"],"additionalProperties":false},
                            "new":{"type":"object","properties":{"label":{"type":"string","minLength":1},"description":{"type":"string","minLength":1}},"required":["label","description"],"additionalProperties":false},
                            "clear":{"type":"object","properties":{"label":{"type":"string","minLength":1},"description":{"type":"string","minLength":1}},"required":["label","description"],"additionalProperties":false},
                            "dismiss":{"type":"object","properties":{"label":{"type":"string","minLength":1},"description":{"type":"string","minLength":1}},"required":["label","description"],"additionalProperties":false}
                        },
                        "required":["title","edit","new","clear","dismiss"],
                        "additionalProperties":false
                    },
                    "criteria_evidence":{
                        "type":"array",
                        "description":"Required for status=complete when criteria exist. Provide concrete evidence for every criterion returned by get_goal.",
                        "items":{
                            "type":"object",
                            "properties":{
                                "index":{"type":"integer","minimum":1},
                                "evidence":{"type":"string"}
                            },
                            "required":["index","evidence"],
                            "additionalProperties":false
                        }
                    }
                }),
                vec!["status"],
            ),
            Kind::ProposeGoalCriteria => (
                "propose_goal_criteria",
                PROPOSE_GOAL_CRITERIA_DESCRIPTION,
                json!({
                    "criteria":{"type":"array","minItems":2,"maxItems":5,"description":"Two to five atomic, verifiable criteria in the user's conversation language.","items":{"type":"string","minLength":1}},
                    "prompt":{"type":"string","minLength":1,"description":"Approval question in the user's conversation language; explain that all, a subset, or custom criteria may be chosen."},
                    "label":{"type":"string","minLength":1,"description":"Very short localized header for the approval prompt."}
                }),
                vec!["criteria", "prompt", "label"],
            ),
        };
        let input_schema = json!({
            "type":"object",
            "properties":properties,
            "required":required,
            "additionalProperties":false
        });
        ToolDefinition {
            name: name.into(),
            description: description.into(),
            input_schema,
        }
    }
    fn side_effectful(&self) -> bool {
        matches!(
            self.kind,
            Kind::Write
                | Kind::Edit
                | Kind::MultiEdit
                | Kind::ApplyPatch
                | Kind::Bash
                | Kind::ImageGenerate
                | Kind::VideoGenerate
        )
    }
    fn side_effectful_for(&self, arguments: &Value) -> bool {
        if matches!(self.kind, Kind::Bash)
            && arguments
                .get("command")
                .and_then(Value::as_str)
                .is_some_and(haarness_core::bash_is_obviously_read_only)
        {
            return false;
        }
        self.side_effectful()
    }
    async fn execute(&self, args: Value, context: ToolContext) -> CoreResult<ToolOutput> {
        if context.cancel.is_cancelled() {
            return Err(CoreError::Cancelled);
        }
        // A file change holds its files from its first read to its last write.
        let changes = match self.kind {
            Kind::Write => "write",
            Kind::Edit => "edit",
            Kind::MultiEdit => "multiedit",
            Kind::ApplyPatch => "apply_patch",
            _ => "",
        };
        let _locks = crate::file_lock::lock(
            lock_paths(changes, &args, &context.workspace),
            &context.cancel,
        )
        .await?;
        match self.kind {
            Kind::Read => {
                let path = resolve_existing(string(&args, "path")?, &context)?;
                // Workflow `ctx.agent({ files })` must use the same direct
                // read permission/hook path as every other workspace read,
                // but it also needs a race-safe canonical media path and a
                // way to distinguish directories before dispatching `list`.
                // Keep this host-only flag out of the public tool schema so a
                // model cannot turn `read` into an ambient stat primitive.
                if args.get("_workflowFileContext").and_then(Value::as_bool) == Some(true) {
                    let metadata = tokio::fs::metadata(&path).await.map_err(tool_error)?;
                    if metadata.is_dir() {
                        return Ok(ToolOutput {
                            text: String::new(),
                            metadata: json!({
                                "workflowFileContext": "directory",
                                "path": path,
                            }),
                        });
                    }
                    if !metadata.is_file() {
                        return Err(CoreError::Tool(format!(
                            "workflow file context is not a regular file: {}",
                            path.display()
                        )));
                    }
                    if let Some(mime) = workflow_media_mime(&path) {
                        return Ok(ToolOutput {
                            text: String::new(),
                            metadata: json!({
                                "workflowFileContext": "media",
                                "mime": mime,
                                "path": path,
                            }),
                        });
                    }
                }
                if tokio::fs::metadata(&path)
                    .await
                    .is_ok_and(|metadata| metadata.is_dir())
                {
                    return read_folder(string(&args, "path")?, &path, &context).await;
                }
                if haarness_core::attachments::is_image_source(&path.to_string_lossy()) {
                    return read_image(&path, context.execution.media_max_bytes).await;
                }
                if let Some(mime) = workflow_media_mime(&path) {
                    let metadata = tokio::fs::metadata(&path).await.map_err(tool_error)?;
                    if !metadata.is_file() {
                        return Err(CoreError::Tool(format!(
                            "media path is not a regular file: {}",
                            path.display()
                        )));
                    }
                    if metadata.len() > context.execution.media_max_bytes {
                        return Err(CoreError::Tool(format!(
                            "{} is larger than the configured {} byte inline media limit",
                            path.display(),
                            context.execution.media_max_bytes
                        )));
                    }
                    let kind = if mime == "application/pdf" {
                        "PDF"
                    } else if mime.starts_with("image/") {
                        "Image"
                    } else if mime.starts_with("audio/") {
                        "Audio"
                    } else {
                        "Video"
                    };
                    let source = path.display().to_string();
                    return Ok(ToolOutput {
                        text: format!("{kind} read successfully: {source}"),
                        metadata: json!({
                            "title": path.file_name().map_or_else(|| source.clone(), |name| name.to_string_lossy().into_owned()),
                            "path": source,
                            "mime": mime,
                            "size": metadata.len(),
                            "attachments": [path.display().to_string()],
                        }),
                    });
                }
                let offset = usize_value(&args, "offset").unwrap_or(0);
                let limit = usize_value(&args, "limit").map(|limit| limit.min(20_000));
                // A line at a time, off the async workers: a file of any size,
                // or one long line, holds only what is shown.
                let file = path.clone();
                let cancel = context.cancel.clone();
                let read = tokio::task::spawn_blocking(move || {
                    text::read_text(&file, offset, limit, &cancel)
                });
                let mut output = output(tokio::select! {
                    () = context.cancel.cancelled() => return Err(CoreError::Cancelled),
                    read = read => read.map_err(tool_error)??,
                });
                let in_context = context
                    .invoker
                    .as_ref()
                    .and_then(|invoker| invoker.instructions_in_context());
                self.instructions.attach(
                    &mut output,
                    &path,
                    &context.workspace,
                    context.thread_id,
                    in_context,
                    // A nested instruction file is a read nobody asked about:
                    // what the chat's `read` rules (and an active skill's)
                    // deny stays out.
                    || {
                        context
                            .invoker
                            .as_ref()
                            .and_then(|invoker| invoker.search_read_rules())
                    },
                );
                Ok(output)
            }
            Kind::ImageGenerate => {
                generate_media(
                    GeneratedMediaKind::Image,
                    &args,
                    &context.workspace,
                    media_client(),
                    &context.cancel,
                )
                .await
            }
            Kind::VideoGenerate => {
                generate_media(
                    GeneratedMediaKind::Video,
                    &args,
                    &context.workspace,
                    media_client(),
                    &context.cancel,
                )
                .await
            }
            Kind::List => list(string(&args, "path")?, &context, Path::is_dir).await,
            Kind::Glob => {
                let requested = args.get("path").and_then(Value::as_str).unwrap_or(".");
                let root = resolve_existing(requested, &context)?;
                if !root.is_dir() {
                    return Err(CoreError::Invalid(format!(
                        "glob path must be a directory: {}",
                        root.display()
                    )));
                }
                let pattern = string(&args, "pattern")?;
                // `src/**/*.{ts,tsx}` stands for a pattern for each
                // alternative: the glob crate has no braces, and read as
                // written it finds nothing.
                let alternatives =
                    haarness_core::glob_braces::alternatives(pattern).map_err(|error| {
                        CoreError::Invalid(format!(
                            "glob pattern `{pattern}` is not valid: {error}"
                        ))
                    })?;
                // A `..` would leave the folder the outside-folder check
                // judged; the folder is given as `path` instead.
                if alternatives.iter().any(|alternative| climbs(alternative)) {
                    return Err(CoreError::Invalid(
                        "a glob pattern cannot contain `..`; pass the folder to search as path"
                            .into(),
                    ));
                }
                // Checked before the folder is joined to it, so a mistake is
                // named where the model wrote it.
                for alternative in &alternatives {
                    if let Err(error) = glob::Pattern::new(alternative) {
                        return Err(invalid_glob(pattern, alternative, &error));
                    }
                }
                // The folder matches itself alone, `[slug]` and all.
                let base = crate::bounded_glob::literal(&root);
                let patterns: Vec<String> = alternatives
                    .iter()
                    .map(|alternative| {
                        let path = Path::new(alternative);
                        if path.has_root() || path.is_absolute() {
                            root.join(path)
                        } else {
                            Path::new(&base).join(path)
                        }
                        .to_string_lossy()
                        .into_owned()
                    })
                    .collect();
                let workspace = haarness_core::paths::canonicalize(&context.workspace)
                    .unwrap_or_else(|_| context.workspace.clone());
                // A file a `read` rule denies is left out like a secret one.
                let rules = context
                    .invoker
                    .as_ref()
                    .and_then(|invoker| invoker.search_read_rules());
                let secrets = SecretFilter::new(&context.workspace, requested, &root, rules);
                let named = context.workspace.clone();
                let cancel = context.cancel.clone();
                // The walk reads folders synchronously and `**` follows links
                // (one to a large folder reaches all of it), so it runs off the
                // async workers, stops on Stop, at a budget of matches looked
                // at and at one of folder entries read.
                let walk = tokio::task::spawn_blocking(move || {
                    glob_walk(
                        &patterns,
                        &GlobScope {
                            root,
                            workspace,
                            named,
                        },
                        &secrets,
                        &cancel,
                        GlobLimits {
                            matches: GLOB_LOOK_LIMIT,
                            entries: GLOB_ENTRY_LIMIT,
                        },
                    )
                });
                let found = tokio::select! {
                    () = context.cancel.cancelled() => return Err(CoreError::Cancelled),
                    found = walk => found.map_err(tool_error)??,
                };
                let mut listed = truncate_output(found.values.join("\n")).await?;
                if listed.text.is_empty() && !found.partial && found.limit.is_none() {
                    // `*.py` finds nothing in `src` when the files are in
                    // `src/app`: models write it first, then guess. Not when
                    // matches were left out: then there were some.
                    let pattern = string(&args, "pattern")?;
                    listed.text = if pattern.contains("**")
                        || pattern.contains(['/', '\\'])
                        || !found.skipped.is_empty()
                    {
                        "No files found".into()
                    } else {
                        format!(
                            "No files found. * matches inside one folder only; **/{pattern} also looks in every folder below it"
                        )
                    };
                }
                let output = with_skipped(listed, found.skipped, found.partial);
                Ok(match found.limit {
                    Some(GlobLimit::Looked) => with_stop(output, GLOB_LOOK_LIMIT),
                    Some(GlobLimit::Linked) => with_read_stop(output, GLOB_ENTRY_LIMIT),
                    Some(GlobLimit::Braces) => with_braces_stop(output, GLOB_ENTRY_LIMIT),
                    None => output,
                })
            }
            Kind::Grep => {
                let pattern = string(&args, "pattern")?;
                // A pattern that is no regular expression (`discount(`, as
                // models write a call they look for) has one meaning: the
                // text as written. Refused, Qwen3 Coder escaped it twice and
                // gave up.
                let (regex, as_written) = match regex::Regex::new(pattern) {
                    Ok(regex) => (regex, false),
                    Err(error) => (
                        regex::Regex::new(&regex::escape(pattern)).map_err(|_| {
                            CoreError::Invalid(format!(
                                "pattern is not a valid regular expression: {error}"
                            ))
                        })?,
                        true,
                    ),
                };
                let requested = args.get("path").and_then(Value::as_str).unwrap_or(".");
                let root = resolve_existing(requested, &context)?;
                // A file a `read` rule denies is left out like a secret one.
                let rules = context
                    .invoker
                    .as_ref()
                    .and_then(|invoker| invoker.search_read_rules());
                let secrets = SecretFilter::new(&context.workspace, requested, &root, rules);
                // The walker searches a file it is given whatever its filters
                // say, so a secret-named or denied one, or a link to one, is
                // left out here, before anything reads it.
                if root.is_file()
                    && let Some(hidden) = secrets.hides(&root)
                {
                    return Ok(with_skipped(
                        output(String::new()),
                        Skipped::one(hidden),
                        false,
                    ));
                }
                // The walk reads files synchronously, so it runs off the async
                // workers, as glob's does: a large tree or a slow disk holds
                // none of them, and Stop ends the call at once.
                let workspace = context.workspace.clone();
                let chat_home = context.execution.chat_home.clone();
                let cancel = context.cancel.clone();
                let walk = tokio::task::spawn_blocking(move || {
                    text::grep_walk(
                        &regex,
                        &root,
                        &workspace,
                        chat_home.as_deref(),
                        &secrets,
                        &cancel,
                    )
                });
                let found = tokio::select! {
                    () = context.cancel.cancelled() => return Err(CoreError::Cancelled),
                    found = walk => found.map_err(tool_error)??,
                };
                let mut output = with_skipped(
                    truncate_output(found.matches.join("\n")).await?,
                    found.skipped,
                    found.stopped.is_some(),
                );
                if found.stopped.is_none() {
                    output = nothing_found(output);
                }
                if as_written {
                    use std::fmt::Write as _;
                    let _ = write!(
                        output.text,
                        "\n\n({pattern} is not a regular expression, so it was searched for as written.)"
                    );
                }
                if let Some(stop) = found.stopped {
                    output.text = if output.text.is_empty() {
                        stop.note()
                    } else {
                        format!("{}\n\n{}", output.text, stop.note())
                    };
                }
                Ok(output)
            }
            Kind::Write => {
                let requested_path = string(&args, "path")?;
                let new_contents = string(&args, "content")?;
                let path = resolve_new(requested_path, &context)?;
                text::refuse_special(&path, requested_path).await?;
                let existing = existing_diff_body(&path).await;
                let made = context.execution.root_thread.map(|root| {
                    (
                        root,
                        haarness_core::made_paths::before_files(std::slice::from_ref(&path)),
                    )
                });
                if let Some(parent) = path.parent() {
                    tokio::fs::create_dir_all(parent)
                        .await
                        .map_err(|error| io_error(requested_path, parent, &error))?;
                }
                // A file replaced keeps its byte order mark and UTF-16, as
                // the editor that made it saves it; a new one is written as
                // given.
                let spelling = text::read_regular(&path)
                    .await
                    .ok()
                    .and_then(|bytes| text::decode(&bytes).map(|(_, spelling)| spelling))
                    .unwrap_or_default()
                    .for_new_text(new_contents);
                let wrote = text::write_regular(&path, spelling.encode(new_contents)).await;
                // A folder it made for the file counts even when the write
                // failed.
                if let Some((root, made)) = &made {
                    haarness_core::made_paths::note(*root, made, &context.workspace);
                }
                wrote.map_err(|error| io_error(requested_path, &path, &error))?;
                Ok(output_with_diffs(
                    format!("wrote {}", path.display()),
                    vec![replacement_diff(requested_path, existing, new_contents)],
                    false,
                ))
            }
            Kind::Edit => {
                let requested_path = string(&args, "path")?;
                // An empty old where nothing is there yet is how other
                // agents' edit tools make a file: here write does that.
                if string(&args, "old")?.is_empty()
                    && std::fs::symlink_metadata(haarness_core::resolve_permission_path(
                        &context.workspace,
                        requested_path,
                    ))
                    .is_err()
                {
                    return Err(CoreError::Invalid(format!(
                        "{requested_path} does not exist yet: to make a new file, use write with its whole contents"
                    )));
                }
                let path = resolve_existing(requested_path, &context)?;
                // A byte order mark the model copied from an older read is
                // not part of the text it means: the file keeps its own.
                let before = without_bom(string(&args, "old")?);
                let after = without_bom(string(&args, "new")?);
                let (text, spelling) = text::read_text_file(&path, requested_path, "edit").await?;
                // An empty old is found between every two characters; said
                // plainly rather than as a count of those places. An empty
                // file still takes its first text this way.
                if before.is_empty() && !text.is_empty() {
                    return Err(CoreError::Invalid(
                        "old is empty: give the exact text to replace, or use write to replace the whole file"
                            .into(),
                    ));
                }
                let (spelled_before, spelled_after) = text::crlf_edit(&text, before, after);
                let count = text.matches(spelled_before.as_ref()).count();
                let mut read_as = None;
                let updated = match count {
                    1 => text.replacen(spelled_before.as_ref(), spelled_after.as_ref(), 1),
                    // A file of mixed line ends, which no one spelling of old meets.
                    0 => match text::any_line_ends(&text, before, after).as_slice() {
                        [(range, replacement)] => {
                            let mut updated = text.clone();
                            updated.replace_range(range.clone(), replacement);
                            updated
                        }
                        [] => {
                            let (updated, reading) =
                                tolerant_edit(&text, before, after, false, requested_path, None)?;
                            read_as = Some(reading);
                            updated
                        }
                        found => {
                            return Err(CoreError::Tool(not_one_match(
                                requested_path,
                                found.len(),
                                None,
                                None,
                            )));
                        }
                    },
                    count => {
                        return Err(CoreError::Tool(not_one_match(
                            requested_path,
                            count,
                            None,
                            None,
                        )));
                    }
                };
                text::write_regular(&path, spelling.encode(&updated))
                    .await
                    .map_err(|error| io_error(requested_path, &path, &error))?;
                Ok(output_with_diffs(
                    format!("updated {}{}", path.display(), read_as_note(read_as)),
                    vec![text_file_diff(
                        requested_path,
                        FileDiffStatus::Modified,
                        Some(&text),
                        Some(&updated),
                    )],
                    false,
                ))
            }
            Kind::MultiEdit => {
                let requested_path = string(&args, "path")?;
                let path = resolve_existing(requested_path, &context)?;
                let edits = args
                    .get("edits")
                    .and_then(Value::as_array)
                    .filter(|edits| !edits.is_empty() && edits.len() <= 100)
                    .ok_or_else(|| {
                        CoreError::Invalid("edits must contain 1 to 100 entries".into())
                    })?;
                let (original, spelling) =
                    text::read_text_file(&path, requested_path, "multiedit").await?;
                let mut updated = original.clone();
                let mut read_as = None;
                for (index, edit) in edits.iter().enumerate() {
                    let before = without_bom(string(edit, "old")?);
                    let after = without_bom(string(edit, "new")?);
                    if before.is_empty() {
                        return Err(CoreError::Invalid(format!(
                            "edit {} old must not be empty",
                            index + 1
                        )));
                    }
                    let (spelled_before, spelled_after) = text::crlf_edit(&updated, before, after);
                    let (spelled_before, spelled_after) =
                        (spelled_before.as_ref(), spelled_after.as_ref());
                    let count = updated.matches(spelled_before).count();
                    let replace_all = edit
                        .get("replaceAll")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    // A file of mixed line ends, which no one spelling of old meets.
                    let mixed = if count == 0 {
                        text::any_line_ends(&updated, before, after)
                    } else {
                        Vec::new()
                    };
                    let found = if count == 0 { mixed.len() } else { count };
                    if found == 0 {
                        let (respelled, reading) = tolerant_edit(
                            &updated,
                            before,
                            after,
                            replace_all,
                            requested_path,
                            Some(index + 1),
                        )?;
                        updated = respelled;
                        read_as = read_as.or(Some(reading));
                        continue;
                    }
                    if !replace_all && found != 1 {
                        return Err(CoreError::Tool(not_one_match(
                            requested_path,
                            found,
                            Some(index + 1),
                            None,
                        )));
                    }
                    updated = if !mixed.is_empty() {
                        let mut respelled = updated.clone();
                        for (range, replacement) in mixed.iter().rev() {
                            respelled.replace_range(range.clone(), replacement);
                        }
                        respelled
                    } else if replace_all {
                        updated.replace(spelled_before, spelled_after)
                    } else {
                        updated.replacen(spelled_before, spelled_after, 1)
                    };
                }
                text::write_regular(&path, spelling.encode(&updated))
                    .await
                    .map_err(|error| io_error(requested_path, &path, &error))?;
                Ok(output_with_diffs(
                    format!(
                        "applied {} edits to {}{}",
                        edits.len(),
                        path.display(),
                        read_as_note(read_as)
                    ),
                    vec![text_file_diff(
                        requested_path,
                        FileDiffStatus::Modified,
                        Some(&original),
                        Some(&updated),
                    )],
                    false,
                ))
            }
            Kind::ApplyPatch => {
                let operations = haarness_core::patch::parse_patch(string(&args, "input")?)
                    .map_err(CoreError::Tool)?;
                // A move onto the file itself (the same path, a `./` spelling,
                // another case on a case-insensitive disk) would write the
                // file and then delete it. Refused before anything is written.
                for operation in &operations {
                    if let haarness_core::patch::FileOp::Update {
                        path,
                        move_to: Some(target),
                        ..
                    } = operation
                        && let (Ok(source), Ok(destination)) =
                            (resolve_entry(path, &context), resolve_new(target, &context))
                        && same_entry(
                            &source,
                            &destination,
                            &haarness_core::resolve_permission_entry(&context.workspace, target),
                        )
                    {
                        return Err(CoreError::Invalid(format!(
                            "{path}: *** Move to: {target} names the same file; leave out the Move to line to update it in place"
                        )));
                    }
                }
                // Every operation is worked out before anything is written,
                // so a hunk that does not match leaves every file as it was.
                let several = operations.len() > 1;
                let plan = plan_patch(operations, &context)
                    .await
                    .map_err(|error| unchanged(error, several))?;
                let report = plan
                    .steps
                    .iter()
                    .map(|(line, _)| line.clone())
                    .collect::<Vec<_>>();
                let made = context.execution.root_thread.map(|root| {
                    let files: Vec<PathBuf> = plan
                        .steps
                        .iter()
                        .filter_map(|(_, step)| match step {
                            PatchStep::Write { path, .. } => Some(path.clone()),
                            _ => None,
                        })
                        .collect();
                    (root, haarness_core::made_paths::before_files(&files))
                });
                let wrote = write_patch(plan.steps).await;
                if let Some((root, made)) = &made {
                    haarness_core::made_paths::note(*root, made, &context.workspace);
                }
                wrote?;
                Ok(output_with_diffs(
                    report.join("\n"),
                    plan.diffs,
                    plan.diffs_truncated,
                ))
            }
            Kind::Bash => {
                let command = string(&args, "command")?;
                let background =
                    args.get("run_in_background").and_then(Value::as_bool) == Some(true);
                if background && context.execution.shell_call.is_none() {
                    return Err(CoreError::Invalid(
                        "run_in_background is for an agent's commands in its turn; run this command in the foreground".into(),
                    ));
                }
                let workdir = match args.get("workdir") {
                    Some(value) => {
                        let value = value.as_str().ok_or_else(|| {
                            CoreError::Invalid("bash workdir must be a string".into())
                        })?;
                        let path = resolve_existing(value, &context)?;
                        if !path.is_dir() {
                            return Err(CoreError::Invalid(format!(
                                "bash workdir is not a directory: {value}"
                            )));
                        }
                        path
                    }
                    None => context.workspace.clone(),
                };
                let written = args
                    .get("timeout")
                    .or_else(|| args.get("timeout_ms"))
                    .and_then(Value::as_u64);
                let (given, in_seconds) = shell_timeout(written);
                let agent = (!context.execution.person_shell).then_some(context.thread_id);
                // What the chat's command makes outside the project is its
                // own to take away again (see `made_paths`); a person's own
                // command is not the chat's.
                let made = context
                    .execution
                    .root_thread
                    .filter(|_| !context.execution.person_shell)
                    .map(|root| {
                        let before = haarness_core::made_paths::before_command(
                            command,
                            &context.workspace,
                            &workdir,
                        );
                        (root, before)
                    });
                let ran = if let Some(call) = &context.execution.shell_call {
                    crate::shell::run_call(
                        call,
                        haarness_core::CommandRequest {
                            command: command.to_owned(),
                            cwd: workdir.clone(),
                            workdir: args
                                .get("workdir")
                                .and_then(Value::as_str)
                                .map(|_| workdir.display().to_string()),
                            timeout_ms: given,
                            background,
                        },
                        &context.cancel,
                        &tool_output_dir(),
                        &shell_environment(&context),
                        agent,
                        context.execution.temp_folder.as_deref().map(|path| {
                            haarness_ripgrep::TempFolder {
                                path,
                                required: context.execution.temp_folder_named,
                            }
                        }),
                    )
                    .await
                } else {
                    crate::shell::run(
                        command,
                        &workdir,
                        given.unwrap_or(context.execution.shell_timeout_ms),
                        &context.cancel,
                        &tool_output_dir(),
                        &shell_environment(&context),
                        agent,
                        context.execution.temp_folder.as_deref().map(|path| {
                            haarness_ripgrep::TempFolder {
                                path,
                                required: context.execution.temp_folder_named,
                            }
                        }),
                    )
                    .await
                };
                if let Some((root, before)) = &made {
                    haarness_core::made_paths::after_command(
                        *root,
                        command,
                        &context.workspace,
                        &workdir,
                        before,
                    );
                }
                match (ran, in_seconds) {
                    (Ok(mut output), Some(seconds)) => {
                        use std::fmt::Write as _;
                        let _ = write!(
                            output.text,
                            "\n\n(timeout {seconds} was read as {seconds} seconds: it is in milliseconds.)"
                        );
                        Ok(output)
                    }
                    (Err(CoreError::Tool(message)), in_seconds)
                        if message.starts_with("command timed out after") =>
                    {
                        Err(CoreError::Tool(format!(
                            "{message}\n{}",
                            timeout_advice(
                                written,
                                in_seconds,
                                context.execution.shell_call.is_some()
                            )
                        )))
                    }
                    (ran, _) => ran,
                }
            }
            Kind::WebFetch => {
                let written = string(&args, "url")?;
                // `docs.rs/serde` reads as https://docs.rs/serde; the
                // permission rules met that address too.
                let address = haarness_core::webfetch_address(written);
                let url = url::Url::parse(&address).map_err(|error| {
                    CoreError::Invalid(format!(
                        "webfetch needs a full web address such as https://example.com/page, \
                         and \"{written}\" is not one ({error})."
                    ))
                })?;
                if !matches!(url.scheme(), "http" | "https") {
                    let instead = if url.scheme() == "file" {
                        " For a file on this computer, use read."
                    } else {
                        ""
                    };
                    return Err(CoreError::Invalid(format!(
                        "webfetch reads only http and https addresses, not {}: ones.{instead}",
                        url.scheme()
                    )));
                }
                if url.host_str().is_none_or(str::is_empty) {
                    return Err(CoreError::Invalid(format!(
                        "webfetch needs an address with a host name, such as \
                         https://example.com/page, and \"{written}\" has none."
                    )));
                }
                let raw = args.get("format").and_then(serde_json::Value::as_str) == Some("raw");
                let rules = context
                    .invoker
                    .as_ref()
                    .and_then(|invoker| invoker.webfetch_rules())
                    .map(|rules| FetchRules {
                        rules,
                        asked: string(&args, "url").unwrap_or_default().to_owned(),
                    });
                webfetch(
                    &self.client,
                    url,
                    raw,
                    rules.as_ref(),
                    &context.cancel,
                    WEBFETCH_TIMEOUT,
                    context.execution.media_max_bytes,
                )
                .await
            }
            Kind::Todo | Kind::TodoWrite | Kind::TodoRead => Err(CoreError::Tool(
                "todo state is managed by the runtime task coordinator".into(),
            )),
            // The runtime answers them in an agent's turn, where its
            // commands are.
            Kind::BashOutput | Kind::BashStop => Err(CoreError::Invalid(
                "bash_output and bash_stop follow an agent's commands, in its turn".into(),
            )),
            Kind::Question => Err(CoreError::Tool(
                "question requires an interactive permission/question reply channel".into(),
            )),
            Kind::Skill => {
                let name = string(&args, "name")?;
                let Some(registry) = &self.skills else {
                    return Err(CoreError::Tool(
                        "no skill registry is configured for this server".into(),
                    ));
                };
                let info = match registry.describe(name).await {
                    Err(CoreError::NotFound(_)) => {
                        let infos = registry.discover().await.unwrap_or_default();
                        return Err(unknown_skill(name, &infos));
                    }
                    found => found?,
                };
                if info.execution.disable_model_invocation {
                    return Err(CoreError::PermissionDenied(
                        "This skill can only be invoked by the user.".into(),
                    ));
                }
                let body = registry.load(name).await?;
                let (_, body) = haarness_core::definitions::markdown(&body)?;
                let Some(invoker) = context.invoker.as_ref() else {
                    if info.execution.fork
                        || body.contains("!`")
                        || haarness_core::definitions::has_snippets(body)
                        || !info.execution.allowed_tools.is_empty()
                        || !info.execution.disallowed_tools.is_empty()
                    {
                        return Err(CoreError::Tool(
                            "This skill needs an active agent turn to apply its execution settings"
                                .into(),
                        ));
                    }
                    return truncate_output(body.to_owned()).await;
                };
                invoker.activate_skill_permissions(&info.execution);
                let body = haarness_core::definitions::prepare(
                    body,
                    args.get("arguments").and_then(Value::as_str).unwrap_or(""),
                    &info.execution,
                    &context.thread_id.to_string(),
                    invoker.as_ref(),
                )
                .await?;
                if info.execution.fork {
                    return invoker.invoke("task", json!({"prompt":body,"description":info.name,
                        "agent":info.execution.agent.as_deref().unwrap_or("general"),"model":info.execution.model})).await;
                }
                truncate_output(format!(
                    "Skill directory: {}\n\n{}",
                    info.execution.directory.as_deref().unwrap_or(""),
                    body
                ))
                .await
            }
            Kind::Task => Err(CoreError::Tool(
                "subagent task scheduling requires the runtime task coordinator".into(),
            )),
            Kind::GetGoal | Kind::UpdateGoal | Kind::ProposeGoalCriteria => Err(CoreError::Tool(
                "goal state is managed by the runtime task coordinator".into(),
            )),
        }
    }
}
/// What a patch leaves at a path once its earlier operations are done: the
/// new text and how the file spells it, or nothing.
enum Planned {
    Text(String, text::Spelling),
    Removed,
}

/// What a patch's earlier operations leave at each path they touch.
struct PatchFiles {
    files: HashMap<PathBuf, Planned>,
    /// Whether each folder looked at ignores letter case (macOS's and
    /// Windows' disks do by default): `Foo.txt` and `foo.txt` are one file
    /// there.
    folds: parking_lot::Mutex<HashMap<PathBuf, bool>>,
}

impl PatchFiles {
    fn new() -> Self {
        Self {
            files: HashMap::new(),
            folds: parking_lot::Mutex::new(HashMap::new()),
        }
    }

    /// Whether the folder that holds `path` ignores letter case. A new
    /// file's folder may not exist yet; the nearest one that does decides.
    fn folds(&self, path: &Path) -> bool {
        let Some(folder) = path.ancestors().skip(1).find(|folder| folder.is_dir()) else {
            return false;
        };
        *self
            .folds
            .lock()
            .entry(folder.to_path_buf())
            .or_insert_with(|| folds_case(folder))
    }

    /// The path an earlier operation gave the file `path` names, and what it
    /// left there.
    fn find(&self, path: &Path) -> Option<(&PathBuf, &Planned)> {
        self.files.get_key_value(path).or_else(|| {
            if !self.folds(path) {
                return None;
            }
            let folded = fold(path);
            self.files.iter().find(|(key, _)| fold(key) == folded)
        })
    }

    fn get(&self, path: &Path) -> Option<&Planned> {
        self.find(path).map(|(_, planned)| planned)
    }

    /// Whether two paths name one file.
    fn same(&self, left: &Path, right: &Path) -> bool {
        left == right || (fold(left) == fold(right) && self.folds(left))
    }

    fn insert(&mut self, path: PathBuf, planned: Planned) {
        if self.folds(&path) {
            let folded = fold(&path);
            self.files.retain(|key, _| fold(key) != folded);
        }
        self.files.insert(path, planned);
    }
}

fn fold(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

/// Whether `folder` ignores letter case: another letter case of a name in
/// it leads to that entry. Each folder is asked, so a case-sensitive disk
/// mounted inside one that is not counts as what it is; a folder with no
/// name to try asks the folder holding it, on the same disk. When it cannot
/// tell, it says no, and a patch takes names exactly as written, as it
/// always did.
fn folds_case(folder: &Path) -> bool {
    let mut folder = folder.to_path_buf();
    loop {
        if let Some(folds) = names_fold_case(&folder) {
            return folds;
        }
        let Some(parent) = folder.parent().map(Path::to_path_buf) else {
            return false;
        };
        if !same_disk(&folder, &parent) {
            return false;
        }
        folder = parent;
    }
}

/// What the first name with a letter in `folder` says, if it has one.
fn names_fold_case(folder: &Path) -> Option<bool> {
    let entries = std::fs::read_dir(folder).ok()?;
    for entry in entries.flatten().take(64) {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let swapped: String = name
            .chars()
            .map(|letter| {
                if letter.is_ascii_lowercase() {
                    letter.to_ascii_uppercase()
                } else {
                    letter.to_ascii_lowercase()
                }
            })
            .collect();
        if swapped == name {
            continue;
        }
        let (named, other) = (folder.join(name), folder.join(swapped));
        #[cfg(unix)]
        return Some(same_link(&named, &other));
        #[cfg(not(unix))]
        return Some(same_file(&named, &other));
    }
    None
}

/// Whether two folders are on one disk (a mount point is not on its
/// parent's).
fn same_disk(left: &Path, right: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        matches!(
            (std::fs::metadata(left), std::fs::metadata(right)),
            (Ok(left), Ok(right)) if left.dev() == right.dev()
        )
    }
    #[cfg(not(unix))]
    {
        left.components().next() == right.components().next()
    }
}

/// The one write a patch operation makes.
enum PatchStep {
    Write {
        file: String,
        path: PathBuf,
        content: Vec<u8>,
    },
    Remove {
        file: String,
        entry: PathBuf,
    },
    /// Checked again just before it writes: a file the patch adds earlier
    /// is on disk only then.
    Move {
        file: String,
        target: String,
        entry: PathBuf,
        destination: PathBuf,
        target_entry: PathBuf,
        content: Vec<u8>,
    },
}

struct PatchPlan {
    /// Each operation's report line and its write, in patch order.
    steps: Vec<(String, PatchStep)>,
    diffs: Vec<FileDiff>,
    diffs_truncated: bool,
}

/// Work out every operation of a patch without writing: each reads a file
/// as the operations before it leave it.
async fn plan_patch(
    operations: Vec<haarness_core::patch::FileOp>,
    context: &ToolContext,
) -> CoreResult<PatchPlan> {
    let mut planned = PatchFiles::new();
    let mut plan = PatchPlan {
        steps: Vec::new(),
        diffs: Vec::new(),
        diffs_truncated: false,
    };
    for operation in operations {
        match operation {
            haarness_core::patch::FileOp::Add { path, content } => {
                let resolved = planned_target(&path, &planned, context)?;
                if planned.get(&resolved).is_none() {
                    text::refuse_special(&resolved, &path).await?;
                }
                let existing = planned_body(&planned, &resolved).await;
                push_tool_diff(
                    &mut plan.diffs,
                    replacement_diff(&path, existing, &content),
                    &mut plan.diffs_truncated,
                );
                let spelling = text::Spelling::Utf8.for_new_text(&content);
                planned.insert(resolved.clone(), Planned::Text(content.clone(), spelling));
                plan.steps.push((
                    format!("added {path}"),
                    PatchStep::Write {
                        file: path,
                        path: resolved,
                        content: spelling.encode(&content),
                    },
                ));
            }
            haarness_core::patch::FileOp::Update {
                path,
                move_to,
                hunks,
            } => {
                let gone = || CoreError::Tool(format!("{path}: an earlier operation removes it"));
                if removed_entry(&path, &planned, context) {
                    return Err(gone());
                }
                // A file an earlier operation writes is read as it leaves it.
                let earlier = match resolve_new(&path, context) {
                    Ok(key) => match planned.find(&key) {
                        Some((key, Planned::Text(text, spelling))) => {
                            Some((key.clone(), text.clone(), *spelling))
                        }
                        Some((_, Planned::Removed)) => return Err(gone()),
                        None => None,
                    },
                    Err(_) => None,
                };
                let (resolved, text, spelling) = match earlier {
                    Some(earlier) => earlier,
                    None => {
                        let resolved = resolve_existing(&path, context)?;
                        let (text, spelling) =
                            text::read_text_file(&resolved, &path, "apply_patch").await?;
                        (resolved, text, spelling)
                    }
                };
                let updated = haarness_core::patch::apply_hunks(&text, &hunks)
                    .map_err(|error| CoreError::Tool(format!("{path}: {error}")))?;
                if let Some(target) = move_to {
                    // The move takes the source's entry away: a link goes,
                    // not the file it leads to. A file the patch adds earlier
                    // is its own entry.
                    let entry = match resolve_entry(&path, context) {
                        Ok(entry) => entry,
                        Err(_) if planned.get(&resolved).is_some() => resolved.clone(),
                        Err(error) => return Err(error),
                    };
                    let removed = match planned.get(&entry) {
                        Some(Planned::Text(text, _)) => ExistingDiffBody::Text(text.clone()),
                        _ => entry_diff_body(&entry).await,
                    };
                    let destination = planned_target(&target, &planned, context)?;
                    if planned.get(&destination).is_none() {
                        text::refuse_special(&destination, &target).await?;
                    }
                    let target_entry =
                        haarness_core::resolve_permission_entry(&context.workspace, &target);
                    // A file the patch adds earlier is checked here.
                    if planned.same(&destination, &entry)
                        || same_entry(&entry, &destination, &target_entry)
                    {
                        return Err(CoreError::Invalid(format!(
                            "{path}: *** Move to: {target} names the same file; leave out the Move to line to update it in place"
                        )));
                    }
                    let destination_before = planned_body(&planned, &destination).await;
                    push_tool_diff(
                        &mut plan.diffs,
                        deletion_diff(&path, removed),
                        &mut plan.diffs_truncated,
                    );
                    push_tool_diff(
                        &mut plan.diffs,
                        replacement_diff(&target, destination_before, &updated),
                        &mut plan.diffs_truncated,
                    );
                    planned.insert(entry.clone(), Planned::Removed);
                    planned.insert(
                        destination.clone(),
                        Planned::Text(updated.clone(), spelling),
                    );
                    plan.steps.push((
                        format!("moved {path} → {target}"),
                        PatchStep::Move {
                            file: path,
                            target,
                            entry,
                            destination,
                            target_entry,
                            content: spelling.encode(&updated),
                        },
                    ));
                } else {
                    push_tool_diff(
                        &mut plan.diffs,
                        text_file_diff(
                            &path,
                            FileDiffStatus::Modified,
                            Some(&text),
                            Some(&updated),
                        ),
                        &mut plan.diffs_truncated,
                    );
                    planned.insert(resolved.clone(), Planned::Text(updated.clone(), spelling));
                    plan.steps.push((
                        format!("updated {path}"),
                        PatchStep::Write {
                            file: path,
                            path: resolved,
                            content: spelling.encode(&updated),
                        },
                    ));
                }
            }
            haarness_core::patch::FileOp::Delete { path } => {
                if removed_entry(&path, &planned, context) {
                    return Err(CoreError::Tool(format!(
                        "{path}: an earlier operation removes it"
                    )));
                }
                // A link is deleted itself, not the file it leads to. A file
                // the patch adds earlier is its own entry.
                let resolved = match resolve_entry(&path, context) {
                    Ok(resolved) => resolved,
                    Err(error) => match resolve_new(&path, context)
                        .ok()
                        .and_then(|key| planned.find(&key))
                    {
                        Some((key, Planned::Text(..))) => key.clone(),
                        _ => return Err(error),
                    },
                };
                let existing = match planned.get(&resolved) {
                    Some(Planned::Text(text, _)) => ExistingDiffBody::Text(text.clone()),
                    _ => entry_diff_body(&resolved).await,
                };
                push_tool_diff(
                    &mut plan.diffs,
                    deletion_diff(&path, existing),
                    &mut plan.diffs_truncated,
                );
                planned.insert(resolved.clone(), Planned::Removed);
                plan.steps.push((
                    format!("deleted {path}"),
                    PatchStep::Remove {
                        file: path,
                        entry: resolved,
                    },
                ));
            }
        }
    }
    Ok(plan)
}

/// Whether an earlier operation of the patch removes the entry `path` names.
fn removed_entry(path: &str, planned: &PatchFiles, context: &ToolContext) -> bool {
    let entry = haarness_core::resolve_permission_entry(&context.workspace, path);
    matches!(planned.get(&entry), Some(Planned::Removed))
}

/// Where a patch writes `path`: the entry itself when an earlier operation
/// removes it (a link it deletes no longer leads anywhere), else the file
/// the path leads to.
fn planned_target(path: &str, planned: &PatchFiles, context: &ToolContext) -> CoreResult<PathBuf> {
    let entry = haarness_core::resolve_permission_entry(&context.workspace, path);
    if matches!(planned.get(&entry), Some(Planned::Removed)) {
        return ensure_within(entry, context);
    }
    let resolved = resolve_new(path, context)?;
    // Another spelling of a file an earlier operation removes (`README.md`
    // deleted, then `readme.md` added on a disk that ignores letter case) is
    // written as the patch spells it, not under the name it had. A link
    // still leads where it leads.
    let link =
        std::fs::symlink_metadata(&entry).is_ok_and(|metadata| metadata.file_type().is_symlink());
    if !link && matches!(planned.get(&resolved), Some(Planned::Removed)) {
        return ensure_within(entry, context);
    }
    Ok(resolved)
}

/// What `path` holds before an operation, as the earlier ones leave it.
async fn planned_body(planned: &PatchFiles, path: &Path) -> ExistingDiffBody {
    match planned.get(path) {
        Some(Planned::Text(text, _)) => ExistingDiffBody::Text(text.clone()),
        Some(Planned::Removed) => ExistingDiffBody::Missing,
        None => existing_diff_body(path).await,
    }
}

/// Write a planned patch in order. A write that fails says which operations
/// were already applied.
async fn write_patch(steps: Vec<(String, PatchStep)>) -> CoreResult<()> {
    let mut applied: Vec<String> = Vec::new();
    for (line, step) in steps {
        let note = |message: String| {
            if applied.is_empty() {
                message
            } else {
                format!("{message}; already applied: {}", applied.join(", "))
            }
        };
        let failed = |message: String| CoreError::Tool(note(message));
        match step {
            PatchStep::Write {
                file,
                path,
                content,
            } => write_file(&path, content)
                .await
                .map_err(|error| failed(format!("could not write {file}: {error}")))?,
            PatchStep::Remove { file, entry } => tokio::fs::remove_file(&entry)
                .await
                .map_err(|error| failed(format!("could not delete {file}: {error}")))?,
            PatchStep::Move {
                file,
                target,
                entry,
                destination,
                target_entry,
                content,
            } => {
                if same_entry(&entry, &destination, &target_entry) {
                    return Err(CoreError::Invalid(note(format!(
                        "{file}: *** Move to: {target} names the same file; leave out the Move to line to update it in place"
                    ))));
                }
                write_file(&destination, content)
                    .await
                    .map_err(|error| failed(format!("could not write {target}: {error}")))?;
                tokio::fs::remove_file(&entry).await.map_err(|error| {
                    failed(format!(
                        "wrote {target} but could not remove {file}: {error}"
                    ))
                })?;
            }
        }
        applied.push(line);
    }
    Ok(())
}

/// Write `content` to `path`, creating the folders it needs.
async fn write_file(path: &Path, content: Vec<u8>) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    text::write_regular(path, content).await
}

/// A patch that failed before writing, saying so when it had other
/// operations.
fn unchanged(error: CoreError, several: bool) -> CoreError {
    const NOTE: &str = "; no file was changed";
    match error {
        CoreError::Tool(message) if several => CoreError::Tool(format!("{message}{NOTE}")),
        CoreError::Invalid(message) if several => CoreError::Invalid(format!("{message}{NOTE}")),
        CoreError::PermissionDenied(message) if several => {
            CoreError::PermissionDenied(format!("{message}{NOTE}"))
        }
        error => error,
    }
}

/// A file system failure on `path`, which the call named `named`, in words
/// that say what to do: a path that is not there names its missing folder
/// or, when only the file is missing, names like it in its folder.
pub(crate) fn io_error(named: &str, path: &Path, error: &std::io::Error) -> CoreError {
    if matches!(error.get_ref(), Some(inner) if inner.is::<text::NotRegular>()) {
        return text::not_regular(named);
    }
    match error.kind() {
        std::io::ErrorKind::NotFound => CoreError::Tool(missing_path(named, path)),
        std::io::ErrorKind::PermissionDenied => CoreError::Tool(format!(
            "{named}: the system refused access ({error}); another program may hold it open, or it is read-only"
        )),
        std::io::ErrorKind::InvalidFilename => CoreError::Tool(format!(
            "{named} is not a path this system can open ({error}); give the path without quotes, wildcards or < > | characters"
        )),
        _ => CoreError::Tool(format!("{named}: {error}")),
    }
}

/// `text` without the byte order mark a model may copy from a read.
fn without_bom(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

/// `old` replaced by `new` in `text` where it is not as written, at the
/// one place a tolerant reading finds it (every place with `replace_all`),
/// and the reading; refused with [`not_one_match`]'s words otherwise.
fn tolerant_edit(
    text: &str,
    old: &str,
    new: &str,
    replace_all: bool,
    named: &str,
    number: Option<usize>,
) -> CoreResult<(String, tolerant::Reading)> {
    let Some(found) = tolerant::find(text, old, new) else {
        return Err(CoreError::Tool(not_one_match(named, 0, number, None)));
    };
    if !replace_all && found.places.len() != 1 {
        return Err(CoreError::Tool(not_one_match(
            named,
            found.places.len(),
            number,
            Some(found.reading),
        )));
    }
    let mut updated = text.to_owned();
    for (range, replacement) in found.places.iter().rev() {
        updated.replace_range(range.clone(), replacement);
    }
    Ok((updated, found.reading))
}

/// What a result adds when an `old` was found only by a tolerant reading,
/// so the model knows the file differs from what it quoted.
fn read_as_note(reading: Option<tolerant::Reading>) -> String {
    reading.map_or_else(String::new, |reading| {
        format!(
            " (old was not in the file as written; it was found {})",
            reading.words()
        )
    })
}

/// Why an `edit` (or edit `number` of a `multiedit`) of `named` changed
/// nothing: `old` is found `count` times, not once, and how to retry.
/// `read_as`: old was not there as written, and that reading found it
/// `count` times.
fn not_one_match(
    named: &str,
    count: usize,
    number: Option<usize>,
    read_as: Option<tolerant::Reading>,
) -> String {
    let which = number.map_or_else(|| "old".to_owned(), |number| format!("edit {number}'s old"));
    let unchanged = "nothing was changed";
    if let Some(reading) = read_as {
        return format!(
            "{which} is not in {named} as written, and {} it occurs {count} times; {unchanged}. Read the file again and copy the text of the one place to change exactly, with enough lines around it to name one",
            reading.words()
        );
    }
    if count == 0 {
        format!(
            "{which} was not found in {named}; {unchanged}. Read the file again and copy the text exactly as it is now, with its indentation and line breaks"
        )
    } else if let Some(number) = number {
        // Said of this edit: Qwen2.5 Coder, told to "set replaceAll", set it
        // on another edit and sent the same call three times.
        format!(
            "{which} occurs {count} times in {named}; {unchanged}. Add the lines around the place to change so old names one, or give edit {number} \"replaceAll\": true to change every one"
        )
    } else {
        format!(
            "{which} occurs {count} times in {named}; {unchanged}. Add the lines around the place to change so old names one, or use multiedit with replaceAll to change every one"
        )
    }
}

/// Why `path` (named `named`) is not there, and where to look instead.
fn missing_path(named: &str, path: &Path) -> String {
    const FIND: &str = "use glob or list to find the right path";
    let mut gone = path;
    let mut folder = path.parent();
    while let Some(parent) = folder.filter(|parent| !parent.is_dir()) {
        gone = parent;
        folder = parent.parent();
    }
    let Some(folder) = folder else {
        return format!("{named} does not exist; {FIND}");
    };
    let name = |path: &Path| {
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
    };
    if gone != path {
        let missing = name(gone).unwrap_or_default();
        return format!(
            "{named} does not exist: there is no folder {missing} in {}; {FIND}",
            folder.display()
        );
    }
    // Names in the folder that hold the wanted one or are held in it, letter
    // case aside (`readme.md` for `README.md`, `core.py` for `core.pyi`), or
    // share its stem (`core.ts` for `core.js`).
    let wanted = name(path).unwrap_or_default().to_lowercase();
    let stem = wanted.split('.').next().unwrap_or(&wanted).to_owned();
    let mut alike: Vec<String> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .take(10_000)
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|entry| {
            let entry = entry.to_lowercase();
            !wanted.is_empty()
                && (entry.contains(&wanted)
                    || wanted.contains(&entry)
                    || (!stem.is_empty() && entry.split('.').next() == Some(stem.as_str())))
        })
        .collect();
    alike.sort();
    alike.truncate(3);
    if alike.is_empty() {
        return format!("{named} does not exist; {FIND}");
    }
    let prefix = named.rfind(['/', '\\']).map_or("", |end| &named[..=end]);
    let alike: Vec<String> = alike
        .iter()
        .map(|entry| format!("{prefix}{entry}"))
        .collect();
    format!("{named} does not exist. Did you mean {}?", alike.join(", "))
}

// Paths resolve where the call works (`ToolContext::workspace`): a chat's own
// folder, or the project folder.
fn resolve_existing(value: &str, context: &ToolContext) -> CoreResult<PathBuf> {
    let joined = haarness_core::resolve_permission_path(&context.workspace, value);
    let path = haarness_core::paths::canonicalize(&joined)
        .map_err(|error| io_error(value, &joined, &error))?;
    ensure_within(path, context)
}
/// A file the tool removes (a delete, the old name of a move): a link
/// there is the entry itself, so only the folder holding it is followed.
fn resolve_entry(value: &str, context: &ToolContext) -> CoreResult<PathBuf> {
    let path = haarness_core::resolve_permission_entry(&context.workspace, value);
    std::fs::symlink_metadata(&path).map_err(|error| io_error(value, &path, &error))?;
    ensure_within(path, context)
}
fn resolve_new(value: &str, context: &ToolContext) -> CoreResult<PathBuf> {
    if value.is_empty() {
        return Err(CoreError::Invalid("path cannot be empty".into()));
    }
    let joined = haarness_core::resolve_permission_path(&context.workspace, value);
    if joined.exists() {
        return ensure_within(
            haarness_core::paths::canonicalize(&joined).map_err(tool_error)?,
            context,
        );
    }
    if std::fs::symlink_metadata(&joined).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        return Err(CoreError::PermissionDenied(format!(
            "refusing to write through a dangling symlink: {}",
            joined.display()
        )));
    }
    // `resolve_permission_path` already canonicalized the nearest existing
    // ancestor and rebuilt the missing suffix. Authorize the exact new
    // target (the capability carried by this call), not its parent.
    ensure_within(joined, context)
}
fn ensure_within(path: PathBuf, context: &ToolContext) -> CoreResult<PathBuf> {
    let root = haarness_core::paths::canonicalize(&context.workspace).map_err(tool_error)?;
    let output_root = tool_output_dir();
    let is_tool_output = haarness_core::paths::canonicalize(&output_root)
        .is_ok_and(|output_root| path.starts_with(output_root));
    let is_authorized_external = context.authorized_external_paths.contains(&path);
    if !path.starts_with(&root)
        && !is_tool_output
        && !is_authorized_external
        && !in_temp_folder(&path, context)
    {
        return Err(CoreError::PermissionDenied(format!(
            "external directory: {}",
            path.display()
        )));
    }
    Ok(path)
}

/// Whether `path`, resolved as the system resolves it, is in the calling
/// chat's own temp folder (see `haarness_core::chat_temp`), which its tools
/// reach as they reach the project.
fn in_temp_folder(path: &Path, context: &ToolContext) -> bool {
    context
        .execution
        .temp_folder
        .as_deref()
        .is_some_and(|folder| path.starts_with(folder))
}

/// The variables a shell command of the chat gets: the `shell.env` hooks',
/// with the chat's own temp folder as `TMPDIR`, `TMP` and `TEMP` over
/// theirs, since its permission was checked with the folder there (on
/// Windows a name is the same in any case).
fn shell_environment(
    context: &ToolContext,
) -> std::borrow::Cow<'_, std::collections::BTreeMap<String, String>> {
    let Some(folder) = &context.execution.temp_folder else {
        return std::borrow::Cow::Borrowed(&context.execution.shell_env);
    };
    let mut env = context.execution.shell_env.clone();
    env.retain(|name, _| {
        !haarness_core::chat_temp::VARIABLES.iter().any(|own| {
            if cfg!(windows) {
                own.eq_ignore_ascii_case(name)
            } else {
                own == name
            }
        })
    });
    for name in haarness_core::chat_temp::VARIABLES {
        env.insert(name.to_owned(), folder.to_string_lossy().into_owned());
    }
    std::borrow::Cow::Owned(env)
}

/// `list`: the entries of one folder, sorted. Each entry's type comes from
/// the listing itself; only a link is looked at, through `follow` (whether
/// it leads to a folder), and following one into an offline network volume
/// can take minutes. So the listing runs off the async workers and Stop ends
/// the call at once, as glob's and grep's walks do.
async fn list(
    requested: &str,
    context: &ToolContext,
    follow: fn(&Path) -> bool,
) -> CoreResult<ToolOutput> {
    let (entries, skipped) = listed_entries(requested, context, follow).await?;
    let names: Vec<_> = entries.into_iter().map(|(name, _)| name).collect();
    Ok(with_skipped(
        truncate_output(names.join("\n")).await?,
        skipped,
        false,
    ))
}

/// What `read` shows of a folder: what `list` does, each folder's name
/// ending in `/`, under a line that says it is a folder. Small models read
/// a folder to see what is in it as often as they list it, and refused,
/// they try again.
async fn read_folder(
    requested: &str,
    path: &Path,
    context: &ToolContext,
) -> CoreResult<ToolOutput> {
    let (entries, skipped) = listed_entries(requested, context, Path::is_dir).await?;
    let names: Vec<_> = entries
        .into_iter()
        .map(|(name, folder)| if folder { format!("{name}/") } else { name })
        .collect();
    let heading = if names.is_empty() {
        format!("{} is an empty folder.", path.display())
    } else {
        format!(
            "{} is a folder. It holds (folders end in /):",
            path.display()
        )
    };
    Ok(with_skipped(
        truncate_output(
            format!("{heading}\n{}", names.join("\n"))
                .trim_end()
                .to_owned(),
        )
        .await?,
        skipped,
        false,
    ))
}

/// [`list_folder`] off the async workers, ended by Stop.
async fn listed_entries(
    requested: &str,
    context: &ToolContext,
    follow: fn(&Path) -> bool,
) -> CoreResult<(Vec<(String, bool)>, Skipped)> {
    let requested = requested.to_owned();
    let call = context.clone();
    let listing = tokio::task::spawn_blocking(move || list_folder(&requested, &call, follow));
    tokio::select! {
        () = context.cancel.cancelled() => Err(CoreError::Cancelled),
        listed = listing => listed.map_err(tool_error)?,
    }
}

/// [`list`]'s listing, run synchronously: each entry's name, and whether it
/// is a folder.
fn list_folder(
    requested: &str,
    context: &ToolContext,
    follow: fn(&Path) -> bool,
) -> CoreResult<(Vec<(String, bool)>, Skipped)> {
    let path = resolve_existing(requested, context)?;
    // A file's path, which reading a folder fails on with the system's
    // own words (`Not a directory (os error 20)`, or on Windows `The
    // directory name is invalid. (os error 267)`).
    if std::fs::metadata(&path).is_ok_and(|metadata| !metadata.is_dir()) {
        return Err(CoreError::Tool(format!(
            "{} is a file, not a folder; read shows what it holds",
            path.display()
        )));
    }
    let secrets = SecretFilter::new(&context.workspace, requested, &path, None);
    let mut names = Vec::new();
    let mut skipped = Skipped::default();
    for entry in std::fs::read_dir(&path).map_err(tool_error)? {
        if context.cancel.is_cancelled() {
            return Err(CoreError::Cancelled);
        }
        let entry = entry.map_err(tool_error)?;
        let full = entry.path();
        let folder = match entry.file_type() {
            Ok(kind) if !kind.is_symlink() => kind.is_dir(),
            _ => follow(&full),
        };
        // Folders stay listed; a secret-named file, or a link to one, is
        // left out and only counted.
        if !folder && let Some(hidden) = secrets.hides(&full) {
            skipped.count(hidden);
            continue;
        }
        names.push((entry.file_name().to_string_lossy().into_owned(), folder));
    }
    names.sort();
    Ok((names, skipped))
}

/// Which files `grep`, `glob` and `list` leave out: those the built-in read
/// rules ask about (`*.env` and `*.env.*`, except templates such as
/// `*.env.example` and files inside a `node_modules` folder). An explicit
/// read of one still asks.
struct SecretFilter {
    /// The canonical and the configured workspace. A path inside it is judged
    /// workspace-relative, as search output and a follow-up read write it.
    workspaces: [PathBuf; 2],
    /// The canonical root the tool searches, and the same root as the model
    /// named it, which may run through a link.
    root: PathBuf,
    named_root: PathBuf,
    /// The calling agent's rules, when the search also leaves out files a
    /// `read` rule denies (grep and glob).
    rules: Option<haarness_core::PermissionEngine>,
}

/// Why a search leaves a file out.
#[derive(Clone, Copy)]
enum Hidden {
    /// The built-in read rules ask about it (`.env`).
    Secret,
    /// A configured, agent or inherited `read` rule denies it.
    Denied,
    /// Haarness keeps sign-ins in it (`haarness_core::is_credential_store_path`).
    SignIns,
}

/// How many files a search left out, by why.
#[derive(Default, Clone, Copy)]
struct Skipped {
    secret: usize,
    denied: usize,
    sign_ins: usize,
    /// Glob matches in a linked folder that leads out of the project.
    outside: usize,
}

impl Skipped {
    /// Whether nothing was left out.
    fn is_empty(self) -> bool {
        self.secret == 0 && self.denied == 0 && self.sign_ins == 0 && self.outside == 0
    }

    fn one(hidden: Hidden) -> Self {
        let mut skipped = Self::default();
        skipped.count(hidden);
        skipped
    }

    fn count(&mut self, hidden: Hidden) {
        match hidden {
            Hidden::Secret => self.secret += 1,
            Hidden::Denied => self.denied += 1,
            Hidden::SignIns => self.sign_ins += 1,
        }
    }
}

impl SecretFilter {
    fn new(
        workspace: &Path,
        requested: &str,
        root: &Path,
        rules: Option<haarness_core::PermissionEngine>,
    ) -> Self {
        Self {
            workspaces: [
                haarness_core::paths::canonicalize(workspace)
                    .unwrap_or_else(|_| workspace.to_path_buf()),
                workspace.to_path_buf(),
            ],
            root: root.to_path_buf(),
            // `~/notes` names the home folder, as the tools read it.
            named_root: workspace.join(haarness_core::expand_home(requested).as_ref()),
            rules,
        }
    }

    /// `path` workspace-relative when it is inside the workspace.
    fn relative<'a>(&self, path: &'a Path) -> &'a Path {
        self.workspaces
            .iter()
            .find_map(|workspace| path.strip_prefix(workspace).ok())
            .unwrap_or(path)
    }

    fn judge(&self, path: &Path) -> Option<Hidden> {
        let relative = self.relative(path);
        if haarness_core::is_secret_path(relative) {
            return Some(Hidden::Secret);
        }
        if haarness_core::is_credential_store_path(path) {
            return Some(Hidden::SignIns);
        }
        self.rules
            .as_ref()
            .is_some_and(|rules| {
                rules.evaluate(&format!("read:{}", relative.display()))
                    == haarness_core::PermissionDecision::Deny
            })
            .then_some(Hidden::Denied)
    }

    /// Whether `path`, beneath the searched root, is left out by its own
    /// path or by the path the model named, such as a linked package under
    /// `node_modules` whose real folder holds a `.env`.
    fn names_hidden(&self, path: &Path) -> Option<Hidden> {
        self.judge(path).or_else(|| {
            let rest = path.strip_prefix(&self.root).ok()?;
            self.judge(&if rest.as_os_str().is_empty() {
                self.named_root.clone()
            } else {
                self.named_root.join(rest)
            })
        })
    }

    /// [`Self::names_hidden`], or a link that leads to a file left out.
    fn hides(&self, path: &Path) -> Option<Hidden> {
        self.names_hidden(path).or_else(|| {
            haarness_core::paths::canonicalize(path)
                .ok()
                .filter(|target| target != path)
                .and_then(|target| self.judge(&target))
        })
    }
}

/// How many matches a glob looks at, those it leaves out included, before it
/// stops: `**` through a link to `/` or the home folder would otherwise walk
/// everything there.
const GLOB_LOOK_LIMIT: usize = 100_000;

/// How many folder entries a glob reads through links before it stops,
/// whatever it matches: a backstop for a link to a very large folder. Every
/// folder reached without a link is read whatever its size, as before, and a
/// `**` never goes round a link back up the tree (see
/// [`crate::bounded_glob`]).
const GLOB_ENTRY_LIMIT: usize = 1_000_000;

/// Where a glob stops: after looking at `matches` matches, or after reading
/// `entries` folder entries through links.
struct GlobLimits {
    matches: usize,
    entries: usize,
}

/// What a glob found: its matches, what it left out, and the limit it
/// stopped at, when it did.
#[derive(Default)]
struct GlobFound {
    values: Vec<String>,
    skipped: Skipped,
    partial: bool,
    limit: Option<GlobLimit>,
}

/// The limit a glob stopped at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GlobLimit {
    /// [`GLOB_LOOK_LIMIT`] matches looked at.
    Looked,
    /// [`GLOB_ENTRY_LIMIT`] folder entries read through links.
    Linked,
    /// The same budget, shared by the walks for further brace alternatives.
    Braces,
}

/// Where a glob looks: the canonical folder it searches, the canonical
/// workspace, and the workspace as configured, which its output is written
/// relative to.
struct GlobScope {
    root: PathBuf,
    workspace: PathBuf,
    named: PathBuf,
}

/// Walk `patterns` (the alternatives of one pattern, each already joined to
/// the scope's root) within `limits`, which they share: as few walks as
/// [`crate::bounded_glob::walks`] needs, one for `**/*.{ts,tsx}`. The first
/// reads as one pattern's would; the walks after it share one budget of
/// folder entries with it, all of them counted (`braces_large` when they
/// reach it), since each would otherwise read the tree again. A path two
/// walks match is listed once, and the paths of several come in the order
/// one walk lists them. Runs synchronously; the caller keeps it off the
/// async workers.
fn glob_walk(
    patterns: &[String],
    scope: &GlobScope,
    secrets: &SecretFilter,
    cancel: &tokio_util::sync::CancellationToken,
    limits: GlobLimits,
) -> CoreResult<GlobFound> {
    let mut folders = HashMap::<PathBuf, bool>::new();
    let mut found = GlobFound::default();
    // Each path listed, with what the output says of it.
    let mut listed = Vec::<(PathBuf, String)>::new();
    let walks = crate::bounded_glob::walks(patterns).map_err(tool_error)?;
    let mut seen = (walks.len() > 1).then(std::collections::HashSet::<PathBuf>::new);
    let mut looked = 0;
    // Folder entries the walks have read, against the budget of those after
    // the first.
    let mut spent = 0;
    for (index, walk) in walks.into_iter().enumerate() {
        let stop = cancel.clone();
        let walk = if index == 0 {
            walk.linked_entries(limits.entries)
        } else {
            walk.entries(limits.entries.saturating_sub(spent))
        };
        let mut walk = walk.stop_when(move || stop.is_cancelled());
        for path in walk.by_ref() {
            if cancel.is_cancelled() {
                return Err(CoreError::Cancelled);
            }
            if listed.len() == 10_000 {
                found.partial = true;
                break;
            }
            if looked == limits.matches {
                found.partial = true;
                found.limit = Some(GlobLimit::Looked);
                break;
            }
            if let Some(seen) = seen.as_mut()
                && !seen.insert(path.clone())
            {
                continue;
            }
            looked += 1;
            // A part starting with `.`, such as `.*`, also matches `.` and `..`.
            if !path.strip_prefix(&scope.root).is_ok_and(|relative| {
                !relative
                    .components()
                    .any(|part| part == std::path::Component::ParentDir)
            }) {
                continue;
            }
            // `**` follows linked folders (never one back up the tree): a match
            // in a folder a link takes out of the project and the searched folder
            // is left out, as a list of that folder would ask first.
            let parent = path.parent().unwrap_or(&scope.root).to_path_buf();
            let inside = *folders.entry(parent).or_insert_with_key(|parent| {
                haarness_core::paths::canonicalize(parent).is_ok_and(|real| {
                    real.starts_with(&scope.root) || real.starts_with(&scope.workspace)
                })
            });
            if !inside {
                found.skipped.outside += 1;
                continue;
            }
            // `*` matches dotfiles and `**` follows linked folders, so each file
            // is checked by where it really leads as well.
            if !path.is_dir()
                && let Some(hidden) = secrets.hides(&path)
            {
                found.skipped.count(hidden);
                continue;
            }
            // Relative with `/`, as grep and the file listing write it (Windows
            // writes `\\`); a path outside the folder as the system does.
            let value = match path.strip_prefix(&scope.named) {
                Ok(relative) if cfg!(windows) => relative.to_string_lossy().replace('\\', "/"),
                Ok(relative) => relative.display().to_string(),
                Err(_) => path.display().to_string(),
            };
            listed.push((path, value));
        }
        spent += walk.entries_listed();
        match walk.cut() {
            Some(crate::bounded_glob::Cut::Stopped) => return Err(CoreError::Cancelled),
            Some(crate::bounded_glob::Cut::Large) => {
                found.partial = true;
                // The look limit, when it was met too, says more.
                found.limit.get_or_insert(if index == 0 {
                    GlobLimit::Linked
                } else {
                    GlobLimit::Braces
                });
            }
            None => {}
        }
        if found.partial {
            break;
        }
    }
    if seen.is_some() {
        listed.sort_by(|(first, _), (second, _)| first.cmp(second));
    }
    found.values = listed.into_iter().map(|(_, value)| value).collect();
    Ok(found)
}

/// A pattern the glob crate cannot read, named as the model wrote it: the
/// alternative of its braces at fault too, when it has several.
fn invalid_glob(pattern: &str, alternative: &str, error: &glob::PatternError) -> CoreError {
    let within = if alternative == pattern {
        String::new()
    } else {
        format!(" (its alternative `{alternative}`)")
    };
    CoreError::Invalid(format!(
        "glob pattern `{pattern}` is not valid{within}: {} at character {}",
        error.msg,
        error.pos + 1
    ))
}

/// Ends a glob's output saying it stopped at its budget, so an empty or short
/// list is not read as everything there is.
fn with_stop(output: ToolOutput, limit: usize) -> ToolOutput {
    with_note(
        output,
        &format!("(stopped after looking at {limit} matches; narrow the pattern or the path)"),
    )
}

/// Ends a glob's output saying its walks for further brace alternatives
/// stopped at the budget of folder entries they share.
fn with_braces_stop(output: ToolOutput, entries: usize) -> ToolOutput {
    with_note(
        output,
        &format!(
            "(stopped after reading {entries} folder entries for the alternatives in its braces; \
             narrow the pattern or the path)"
        ),
    )
}

/// Ends a glob's output saying it stopped at its budget of folder entries
/// read through links.
fn with_read_stop(output: ToolOutput, entries: usize) -> ToolOutput {
    with_note(
        output,
        &format!(
            "(stopped after reading {entries} folder entries through links; narrow the pattern \
             or the path)"
        ),
    )
}

/// Ends `output` with `note`, after a blank line when there is text.
fn with_note(mut output: ToolOutput, note: &str) -> ToolOutput {
    output.text = if output.text.is_empty() {
        note.to_owned()
    } else {
        format!("{}\n\n{note}", output.text)
    };
    output
}

/// Whether a glob pattern has a `..` part.
fn climbs(pattern: &str) -> bool {
    pattern.split(['/', '\\']).any(|part| part == "..")
}

/// Whether the entry a move removes is the file it writes. A link is its
/// own entry: moving it onto the file it leads to writes that file and
/// removes only the link.
fn same_entry(entry: &Path, destination: &Path, target_entry: &Path) -> bool {
    if std::fs::symlink_metadata(entry).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        // The move would write the file the link leads to and then remove
        // the link: refused when it names the link itself (`L`, `./L`,
        // another case on a case-insensitive disk).
        return same_link(entry, target_entry);
    }
    same_file(entry, destination)
}

/// Whether two entries are the same, without following a link at either.
fn same_link(left: &Path, right: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if let (Ok(left), Ok(right)) = (
            std::fs::symlink_metadata(left),
            std::fs::symlink_metadata(right),
        ) {
            return left.dev() == right.dev() && left.ino() == right.ino();
        }
        false
    }
    #[cfg(not(unix))]
    {
        left == right
            || left
                .to_string_lossy()
                .eq_ignore_ascii_case(&right.to_string_lossy())
    }
}

/// Whether two paths name one existing file: the same device and inode on
/// Unix, the same canonical path elsewhere (Windows canonicalizes case too).
fn same_file(left: &Path, right: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if let (Ok(left), Ok(right)) = (std::fs::metadata(left), std::fs::metadata(right)) {
            return left.dev() == right.dev() && left.ino() == right.ino();
        }
        false
    }
    #[cfg(not(unix))]
    {
        matches!(
            (haarness_core::paths::canonicalize(left), haarness_core::paths::canonicalize(right)),
            (Ok(left), Ok(right)) if left == right
        )
    }
}

/// Ends a search's output with how many files it left out and why, and
/// records the counts as `skipped` (secret-named) and `denied` (a `read` rule
/// refuses them). The note follows any truncation so the model always sees
/// it; `partial` means the search stopped at its result limit, so files it
/// never reached went uncounted.
/// The deadline in milliseconds a shell call's `timeout` gives, and the
/// seconds it was read as when the model wrote seconds: under one second no
/// command a model runs can finish (Git Bash alone takes longer to start on
/// Windows), and Llama 3.1, meaning two and five minutes, sent `120` and
/// `300`, every command then ending at once. Zero keeps its meaning (no
/// deadline).
fn shell_timeout(written: Option<u64>) -> (Option<u64>, Option<u64>) {
    match written {
        Some(seconds @ 1..1_000) => (Some(seconds * 1_000), Some(seconds)),
        written => (written, None),
    }
}

/// What a command that ran out of time is told to send instead: the unit
/// its timeout was read in, the timeout that gives the time it most likely
/// meant (a model that writes 1200 or 3600 meaning seconds gets 1.2 or 3.6
/// seconds), and how a longer command runs.
fn timeout_advice(written: Option<u64>, in_seconds: Option<u64>, agent: bool) -> String {
    let mut advice = match (written, in_seconds) {
        (_, Some(seconds)) => format!("Its timeout {seconds} was read as {seconds} seconds. "),
        (Some(given @ 1_000..60_000), None) => {
            let seconds = given / 1_000;
            let tenths = given % 1_000 / 100;
            format!(
                "The timeout is in milliseconds: {given} is {seconds}.{tenths} seconds. To give the command {given} seconds, send timeout {}. ",
                given.saturating_mul(1_000)
            )
        }
        _ => String::new(),
    };
    advice.push_str(if agent {
        "For a command that runs longer, send a larger timeout in milliseconds, or run_in_background true and follow it with bash_output."
    } else {
        "For a command that runs longer, send a larger timeout in milliseconds."
    });
    advice
}

/// A search that found nothing says so: an empty result reads to a small
/// model as nothing to go on, and it makes up what the files hold.
fn nothing_found(mut output: ToolOutput) -> ToolOutput {
    if output.text.is_empty() {
        output.text = "No files found".into();
    }
    output
}

fn with_skipped(mut output: ToolOutput, skipped: Skipped, partial: bool) -> ToolOutput {
    let at_least = if partial { "at least " } else { "" };
    let plural = |count: usize| if count == 1 { "" } else { "s" };
    let mut reasons = Vec::new();
    if skipped.secret > 0 {
        reasons.push(format!(
            "{at_least}{} file{} with a secret's name",
            skipped.secret,
            plural(skipped.secret)
        ));
    }
    if skipped.denied > 0 {
        reasons.push(format!(
            "{at_least}{} file{} a read rule denies",
            skipped.denied,
            plural(skipped.denied)
        ));
    }
    if skipped.sign_ins > 0 {
        reasons.push(format!(
            "{at_least}{} file{} where Haarness keeps sign-ins",
            skipped.sign_ins,
            plural(skipped.sign_ins)
        ));
    }
    // Said so the model does not take those files for absent.
    if skipped.outside > 0 {
        reasons.push(format!(
            "{at_least}{} match{} inside links that lead outside the project",
            skipped.outside,
            if skipped.outside == 1 { "" } else { "es" }
        ));
    }
    if reasons.is_empty() {
        return output;
    }
    let note = format!("(skipped {})", reasons.join(" and "));
    output.text = if output.text.is_empty() {
        format!("No files found\n\n{note}")
    } else {
        format!("{}\n\n{note}", output.text)
    };
    if !output.metadata.is_object() {
        output.metadata = json!({});
    }
    if let Value::Object(metadata) = &mut output.metadata {
        if skipped.secret > 0 {
            metadata.insert("skipped".into(), json!(skipped.secret));
        }
        if skipped.denied > 0 {
            metadata.insert("denied".into(), json!(skipped.denied));
        }
        if skipped.sign_ins > 0 {
            metadata.insert("signIns".into(), json!(skipped.sign_ins));
        }
        if skipped.outside > 0 {
            metadata.insert("outside".into(), json!(skipped.outside));
        }
    }
    output
}

fn string<'a>(value: &'a Value, key: &str) -> CoreResult<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::Invalid(format!("missing string {key}")))
}
fn usize_value(value: &Value, key: &str) -> Option<usize> {
    value
        .get(key)
        .and_then(Value::as_u64)
        .and_then(|value| usize::try_from(value).ok())
}

/// An image file as the model sees it. One every provider reads stays a path
/// to the file; a converted or shrunk one travels inline, since the file
/// itself is not what the provider would accept. Bytes that are no image fail
/// the call with the reason, so nothing unreadable reaches the transcript.
async fn read_image(path: &Path, media_max_bytes: u64) -> CoreResult<ToolOutput> {
    let metadata = tokio::fs::metadata(path).await.map_err(tool_error)?;
    if !metadata.is_file() {
        return Err(CoreError::Tool(format!(
            "media path is not a regular file: {}",
            path.display()
        )));
    }
    if metadata.len() > media_max_bytes {
        return Err(CoreError::Tool(format!(
            "{} is larger than the configured {} byte inline media limit",
            path.display(),
            media_max_bytes
        )));
    }
    let bytes = tokio::fs::read(path).await.map_err(tool_error)?;
    let source = path.display().to_string();
    let name = path.file_name().map_or_else(
        || source.clone(),
        |name| name.to_string_lossy().into_owned(),
    );
    let label = name.clone();
    let prepared = tokio::task::spawn_blocking(move || haarness_core::images::prepare(bytes))
        .await
        .map_err(tool_error)?
        .map_err(|refusal| CoreError::Tool(refusal.message(&label)))?;
    let (text, attachment) = if prepared.changed {
        (
            format!(
                "Image read successfully: {source} (shown to you as a {}×{} {})",
                prepared.width,
                prepared.height,
                prepared.extension().to_ascii_uppercase()
            ),
            format!(
                "data:{};name={};base64,{}",
                prepared.mime_type,
                url::form_urlencoded::byte_serialize(name.as_bytes()).collect::<String>(),
                STANDARD.encode(&prepared.bytes)
            ),
        )
    } else {
        (format!("Image read successfully: {source}"), source.clone())
    };
    Ok(ToolOutput {
        text,
        metadata: json!({
            "title": name,
            "path": source,
            "mime": prepared.mime_type,
            "size": metadata.len(),
            "attachments": [attachment],
        }),
    })
}

/// Media formats accepted by Haarness's native provider adapters. Keep this
/// conservative and extension-based: the provider still performs size and
/// content loading checks immediately before its wire request.
fn workflow_media_mime(path: &Path) -> Option<&'static str> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "gif" => Some("image/gif"),
        "heic" => Some("image/heic"),
        "heif" => Some("image/heif"),
        "pdf" => Some("application/pdf"),
        "mp3" => Some("audio/mpeg"),
        "wav" => Some("audio/wav"),
        "flac" => Some("audio/flac"),
        "m4a" => Some("audio/mp4"),
        "aac" => Some("audio/aac"),
        "ogg" | "oga" | "opus" => Some("audio/ogg"),
        "mp4" | "m4v" => Some("video/mp4"),
        "mpeg" => Some("video/mpeg"),
        "mov" => Some("video/mov"),
        "avi" => Some("video/avi"),
        "flv" => Some("video/x-flv"),
        "mpg" => Some("video/mpg"),
        "webm" => Some("video/webm"),
        "wmv" => Some("video/wmv"),
        "3gp" | "3gpp" => Some("video/3gpp"),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GeneratedMediaKind {
    Image,
    Video,
}

impl GeneratedMediaKind {
    fn label(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Video => "video",
        }
    }

    fn default_mime(self) -> &'static str {
        match self {
            Self::Image => "image/png",
            Self::Video => "video/mp4",
        }
    }
}

struct MediaEndpoint {
    url: String,
    api_key: Option<String>,
}

async fn generate_media(
    kind: GeneratedMediaKind,
    args: &Value,
    workspace: &Path,
    client: &reqwest::Client,
    cancel: &tokio_util::sync::CancellationToken,
) -> CoreResult<ToolOutput> {
    let endpoint = media_endpoint(kind)?;
    generate_media_from_endpoint(kind, args, workspace, client, cancel, endpoint).await
}

fn media_endpoint(kind: GeneratedMediaKind) -> CoreResult<MediaEndpoint> {
    let configured = match kind {
        GeneratedMediaKind::Image => std::env::var("HAARNESS_IMAGE_GENERATE_URL").ok(),
        GeneratedMediaKind::Video => std::env::var("HAARNESS_VIDEO_GENERATE_URL").ok(),
    };
    let (url, implicit_openai) = match (kind, configured) {
        (_, Some(url)) => (url, false),
        (GeneratedMediaKind::Image, None) if std::env::var_os("OPENAI_API_KEY").is_some() => {
            let base = std::env::var("OPENAI_BASE_URL")
                .unwrap_or_else(|_| "https://api.openai.com/v1".into());
            (
                format!(
                    "{}/images/generations",
                    base.trim_end_matches('/').trim_end_matches("/responses")
                ),
                true,
            )
        }
        (GeneratedMediaKind::Image, None) => {
            return Err(CoreError::Tool(
                "image generation is not configured; set HAARNESS_IMAGE_GENERATE_URL or OPENAI_API_KEY"
                    .into(),
            ));
        }
        (GeneratedMediaKind::Video, None) => {
            return Err(CoreError::Tool(
                "video generation is not configured; set HAARNESS_VIDEO_GENERATE_URL".into(),
            ));
        }
    };
    let parsed = reqwest::Url::parse(&url)
        .map_err(|error| CoreError::Invalid(format!("invalid media generation URL: {error}")))?;
    let safe_http = parsed.scheme() == "http"
        && parsed
            .host_str()
            .is_some_and(|host| matches!(host, "127.0.0.1" | "::1" | "localhost"));
    if parsed.scheme() != "https" && !safe_http {
        return Err(CoreError::Invalid(
            "media generation URL must use HTTPS, or HTTP on an exact loopback host".into(),
        ));
    }
    Ok(MediaEndpoint {
        url,
        api_key: select_media_api_key(
            implicit_openai,
            std::env::var("HAARNESS_MEDIA_API_KEY").ok(),
            std::env::var("OPENAI_API_KEY").ok(),
        ),
    })
}

fn select_media_api_key(
    implicit_openai: bool,
    media_key: Option<String>,
    openai_key: Option<String>,
) -> Option<String> {
    media_key.or_else(|| implicit_openai.then_some(openai_key).flatten())
}

async fn generate_media_from_endpoint(
    kind: GeneratedMediaKind,
    args: &Value,
    workspace: &Path,
    client: &reqwest::Client,
    cancel: &tokio_util::sync::CancellationToken,
    endpoint: MediaEndpoint,
) -> CoreResult<ToolOutput> {
    let prompt = string(args, "prompt")?.trim();
    if prompt.is_empty() || prompt.len() > 20_000 {
        return Err(CoreError::Invalid(
            "prompt must contain 1 to 20000 characters".into(),
        ));
    }
    let default_model = if kind == GeneratedMediaKind::Image {
        "gpt-image-2"
    } else {
        "default"
    };
    let model = args
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or(default_model);
    let mut body = json!({"model":model,"prompt":prompt});
    match kind {
        GeneratedMediaKind::Image => {
            body["output_format"] = json!("png");
            if let Some(size) = args.get("size").and_then(Value::as_str) {
                body["size"] = json!(size);
            }
        }
        GeneratedMediaKind::Video => {
            if let Some(ratio) = args.get("aspectRatio").and_then(Value::as_str) {
                body["aspect_ratio"] = json!(ratio);
            }
            if let Some(duration) = args.get("duration").and_then(Value::as_u64) {
                body["duration"] = json!(duration);
            }
        }
    }
    let mut request = client.post(&endpoint.url).json(&body);
    if let Some(api_key) = endpoint.api_key {
        request = request.bearer_auth(api_key);
    }
    let response = tokio::select! {
        () = cancel.cancelled() => return Err(CoreError::Cancelled),
        response = request.send() => response.map_err(tool_error)?,
    };
    let status = response.status();
    let bytes = tokio::select! {
        () = cancel.cancelled() => return Err(CoreError::Cancelled),
        bytes = read_limited(response, MAX_GENERATION_RESPONSE_BYTES) => bytes?,
    };
    let Some(bytes) = bytes else {
        return Err(CoreError::Tool(
            "media generation response exceeds the 72 MiB transport limit".into(),
        ));
    };
    if !status.is_success() {
        let detail = String::from_utf8_lossy(&bytes);
        return Err(CoreError::Tool(format!(
            "{} generation backend returned {status}: {}",
            kind.label(),
            detail.chars().take(1000).collect::<String>()
        )));
    }
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|error| CoreError::Tool(format!("invalid media generation JSON: {error}")))?;
    let candidate = value
        .get("data")
        .and_then(Value::as_array)
        .and_then(|items| items.first())
        .unwrap_or(&value);
    let encoded = candidate
        .get("b64_json")
        .or_else(|| candidate.get("base64"))
        .or_else(|| candidate.get("data"))
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::Tool(
                "media generation response must contain b64_json, base64, or data".into(),
            )
        })?;
    let (declared_mime, encoded) = encoded
        .strip_prefix("data:")
        .and_then(|data| data.split_once(','))
        .map_or((None, encoded), |(metadata, payload)| {
            (metadata.split(';').next(), payload)
        });
    let mime = candidate
        .get("mime")
        .or_else(|| candidate.get("mime_type"))
        .or_else(|| candidate.get("mimeType"))
        .or_else(|| value.get("mime"))
        .or_else(|| value.get("mime_type"))
        .or_else(|| value.get("mimeType"))
        .and_then(Value::as_str)
        .or(declared_mime)
        .unwrap_or_else(|| kind.default_mime());
    let extension = generated_media_extension(kind, mime)?;
    if encoded.len() > MAX_GENERATION_RESPONSE_BYTES {
        return Err(CoreError::Tool(
            "encoded generated media exceeds the transport limit".into(),
        ));
    }
    let decoded = STANDARD
        .decode(encoded)
        .map_err(|error| CoreError::Tool(format!("invalid generated media base64: {error}")))?;
    if decoded.is_empty() || decoded.len() > MAX_GENERATED_MEDIA_BYTES {
        return Err(CoreError::Tool(format!(
            "generated {} must contain 1 byte to 50 MiB",
            kind.label()
        )));
    }
    validate_generated_media(kind, mime, &decoded)?;
    let directory = workspace.join(".haarness-chat-attachments");
    tokio::fs::create_dir_all(&directory)
        .await
        .map_err(tool_error)?;
    let ignore = directory.join(".gitignore");
    if !ignore.exists() {
        let mut options = tokio::fs::OpenOptions::new();
        options.write(true).create_new(true);
        if let Ok(mut file) = options.open(&ignore).await {
            file.write_all(b"*\n").await.map_err(tool_error)?;
        }
    }
    let stem = media_slug(prompt, kind.label());
    let path = directory.join(format!(
        "{stem}-{}.{}",
        uuid::Uuid::now_v7().simple(),
        extension
    ));
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    let mut file = options.open(&path).await.map_err(tool_error)?;
    file.write_all(&decoded).await.map_err(tool_error)?;
    file.flush().await.map_err(tool_error)?;
    let source = path.display().to_string();
    Ok(ToolOutput {
        text: format!("Generated {source}"),
        metadata: json!({
            "title": format!("{} generated", kind.label()),
            "path": source,
            "mime": mime,
            "size": decoded.len(),
            "model": model,
            "attachments": [path.display().to_string()],
        }),
    })
}

fn generated_media_extension(kind: GeneratedMediaKind, mime: &str) -> CoreResult<&'static str> {
    let extension = match (kind, mime) {
        (GeneratedMediaKind::Image, "image/png") => "png",
        (GeneratedMediaKind::Image, "image/jpeg") => "jpg",
        (GeneratedMediaKind::Image, "image/webp") => "webp",
        (GeneratedMediaKind::Image, "image/gif") => "gif",
        (GeneratedMediaKind::Video, "video/mp4") => "mp4",
        (GeneratedMediaKind::Video, "video/webm") => "webm",
        _ => {
            return Err(CoreError::Tool(format!(
                "generation backend returned unsupported {} MIME type {mime}",
                kind.label()
            )));
        }
    };
    Ok(extension)
}

fn validate_generated_media(kind: GeneratedMediaKind, mime: &str, bytes: &[u8]) -> CoreResult<()> {
    let valid = match mime {
        "image/png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/jpeg" => bytes.starts_with(b"\xff\xd8\xff"),
        "image/gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
        "image/webp" => bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP",
        "video/mp4" => bytes.len() >= 8 && &bytes[4..8] == b"ftyp",
        "video/webm" => bytes.starts_with(b"\x1a\x45\xdf\xa3"),
        _ => false,
    };
    if !valid {
        return Err(CoreError::Tool(format!(
            "generation backend returned bytes that do not match declared {} MIME type {mime}",
            kind.label()
        )));
    }
    Ok(())
}

fn media_slug(prompt: &str, fallback: &str) -> String {
    let mut slug = String::new();
    let mut separator = false;
    for character in prompt.chars() {
        if character.is_ascii_alphanumeric() {
            if separator && !slug.is_empty() && slug.len() < 48 {
                slug.push('-');
            }
            separator = false;
            if slug.len() < 48 {
                slug.push(character.to_ascii_lowercase());
            }
        } else {
            separator = true;
        }
        if slug.len() >= 48 {
            break;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        fallback.into()
    } else {
        slug
    }
}

fn output(text: String) -> ToolOutput {
    ToolOutput {
        text,
        metadata: Value::Null,
    }
}

/// Tool result metadata is persisted in the transcript, so cap both the
/// number of files and each before/after body. The full workspace state lives
/// in snapshots; this payload exists only to render an immediate review.
const TOOL_DIFF_MAX_FILES: usize = 64;
const TOOL_DIFF_BODY_MAX_BYTES: usize = 32 * 1_024;
/// A file with a body over that limit keeps a unified diff of its change
/// instead, in the room its two bodies would have had.
const TOOL_DIFF_PATCH_MAX_BYTES: usize = 2 * TOOL_DIFF_BODY_MAX_BYTES;
/// Unchanged lines kept on each side of a change in that diff, as Git keeps.
const TOOL_DIFF_PATCH_CONTEXT: usize = 3;
const TOOL_DIFF_LINE_BUDGET: Duration = Duration::from_millis(500);

enum ExistingDiffBody {
    Missing,
    Text(String),
    /// The previous contents were binary or could not be read without
    /// changing the mutation tool's established success/failure behavior.
    Opaque {
        binary: bool,
    },
}

async fn existing_diff_body(path: &Path) -> ExistingDiffBody {
    // A pipe or a device is never opened for its diff: the open of a pipe
    // waits for the other end, and a device may never end. A folder reads
    // as opaque too, as its failed read always did.
    if tokio::fs::metadata(path)
        .await
        .is_ok_and(|metadata| !metadata.is_file())
    {
        return ExistingDiffBody::Opaque { binary: false };
    }
    match text::read_regular(path).await {
        // As the text tools read it: no byte order mark, UTF-16 as its text.
        Ok(bytes) => text::decode(&bytes)
            .map_or(ExistingDiffBody::Opaque { binary: true }, |(text, _)| {
                ExistingDiffBody::Text(text.into_owned())
            }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => ExistingDiffBody::Missing,
        Err(_) => ExistingDiffBody::Opaque { binary: false },
    }
}

/// What a removed entry held: a link's target path (as Git shows a link),
/// otherwise the file's contents.
async fn entry_diff_body(path: &Path) -> ExistingDiffBody {
    match tokio::fs::symlink_metadata(path).await {
        Ok(metadata) if metadata.file_type().is_symlink() => tokio::fs::read_link(path)
            .await
            .map_or(ExistingDiffBody::Opaque { binary: false }, |target| {
                ExistingDiffBody::Text(target.to_string_lossy().into_owned())
            }),
        _ => existing_diff_body(path).await,
    }
}

fn replacement_diff(file: &str, before: ExistingDiffBody, after: &str) -> FileDiff {
    match before {
        ExistingDiffBody::Missing => text_file_diff(file, FileDiffStatus::Added, None, Some(after)),
        ExistingDiffBody::Text(before) => {
            text_file_diff(file, FileDiffStatus::Modified, Some(&before), Some(after))
        }
        ExistingDiffBody::Opaque { binary } => {
            opaque_file_diff(file, FileDiffStatus::Modified, None, Some(after), binary)
        }
    }
}

fn deletion_diff(file: &str, before: ExistingDiffBody) -> FileDiff {
    match before {
        ExistingDiffBody::Text(before) => {
            text_file_diff(file, FileDiffStatus::Deleted, Some(&before), None)
        }
        ExistingDiffBody::Missing => {
            opaque_file_diff(file, FileDiffStatus::Deleted, None, None, false)
        }
        ExistingDiffBody::Opaque { binary } => {
            opaque_file_diff(file, FileDiffStatus::Deleted, None, None, binary)
        }
    }
}

fn opaque_file_diff(
    file: &str,
    status: FileDiffStatus,
    before: Option<&str>,
    after: Option<&str>,
    binary: bool,
) -> FileDiff {
    // With one side unknown there is no change to diff, so the side that is
    // known stays as its (possibly cut) text.
    let mut diff = body_file_diff(file, status, before, after);
    diff.binary = binary;
    // A body is necessarily missing when the old bytes cannot be represented
    // as UTF-8 or could not be read. Keep that limitation explicit on the wire.
    diff.truncated = true;
    diff
}

/// A text file's change: its bodies when they fit the limit, otherwise a
/// bounded unified diff of the change itself. A cut body would show only the
/// start of a large file, where an edit further down looks like no change,
/// and a cut in the middle of the file like one.
fn text_file_diff(
    file: &str,
    status: FileDiffStatus,
    before: Option<&str>,
    after: Option<&str>,
) -> FileDiff {
    if [before, after]
        .into_iter()
        .flatten()
        .all(|body| body.len() <= TOOL_DIFF_BODY_MAX_BYTES)
    {
        return body_file_diff(file, status, before, after);
    }
    let (before, after) = (before.unwrap_or_default(), after.unwrap_or_default());
    let (additions, deletions, (patch, truncated)) = match status {
        // A file added or removed whole is all one side: its lines are the
        // diff, read only as far as the bound, with nothing to compare.
        FileDiffStatus::Added => {
            let lines = line_count(after);
            (
                lines,
                0,
                whole_file_patch(after, similar::ChangeTag::Insert, lines),
            )
        }
        FileDiffStatus::Deleted => {
            let lines = line_count(before);
            (
                0,
                lines,
                whole_file_patch(before, similar::ChangeTag::Delete, lines),
            )
        }
        FileDiffStatus::Modified => {
            let (old, new) = (text_lines(before), text_lines(after));
            let diff = line_diff(&old, &new);
            let (additions, deletions) = changed_lines(&diff);
            (additions, deletions, bounded_patch(&diff))
        }
    };
    FileDiff {
        file: file.to_owned(),
        status,
        additions,
        deletions,
        patch,
        before: None,
        after: None,
        binary: false,
        truncated,
    }
}

fn body_file_diff(
    file: &str,
    status: FileDiffStatus,
    before: Option<&str>,
    after: Option<&str>,
) -> FileDiff {
    let (additions, deletions) = line_changes(status, before, after);
    let (before, before_truncated) = before.map_or((None, false), |body| {
        let (body, truncated) = bounded_diff_body(body);
        (Some(body), truncated)
    });
    let (after, after_truncated) = after.map_or((None, false), |body| {
        let (body, truncated) = bounded_diff_body(body);
        (Some(body), truncated)
    });
    FileDiff {
        file: file.to_owned(),
        status,
        additions,
        deletions,
        patch: None,
        before,
        after,
        binary: false,
        truncated: before_truncated || after_truncated,
    }
}

fn bounded_diff_body(body: &str) -> (String, bool) {
    if body.len() <= TOOL_DIFF_BODY_MAX_BYTES {
        return (body.to_owned(), false);
    }
    let mut end = TOOL_DIFF_BODY_MAX_BYTES;
    while !body.is_char_boundary(end) {
        end -= 1;
    }
    (body[..end].to_owned(), true)
}

/// What Git writes after a last line that has no line end.
const NO_LINE_END: &str = "\\ No newline at end of file\n";
/// Bytes of a cut long line kept before the point where it starts to differ
/// from the line it replaces: enough to read what the change follows, and in
/// a terminal row, the change itself.
const CUT_LINE_LEAD: usize = 40;
/// The least room left in which a hunk too long to keep whole is still kept
/// in part: enough for a line or two on each side of its change.
const CUT_HUNK_MIN_ROOM: usize = 1_024;

/// `diff` as the hunks of a unified diff, numbered as the files are, with no
/// file headers (the entry names its file), in at most
/// [`TOOL_DIFF_PATCH_MAX_BYTES`]. Hunks are kept whole while they fit; of the
/// first hunk too long for the room left, the lines from its first change
/// that fit, when there is room for some. Hunks are made one at a time and no line is copied before it is known to
/// fit, so a huge change costs no more than the bound. Says whether any of
/// the change was left out.
fn bounded_patch(diff: &similar::TextDiff<'_, '_, '_, str>) -> (Option<String>, bool) {
    let mut patch = String::new();
    for group in hunk_groups(diff.ops(), TOOL_DIFF_PATCH_CONTEXT) {
        let room = TOOL_DIFF_PATCH_MAX_BYTES - patch.len();
        if let Some(hunk) = PatchHunk::whole(diff, &group, room) {
            patch.push_str(&hunk);
            continue;
        }
        if patch.is_empty() || room >= CUT_HUNK_MIN_ROOM {
            patch.push_str(&PatchHunk::cut(diff, &group, room));
        }
        return (Some(patch), true);
    }
    (Some(patch).filter(|patch| !patch.is_empty()), false)
}

/// The diff of a file added or removed whole, `lines` long: one hunk of its
/// lines from the first, as many as fit the bound, and of a first line too
/// long on its own, its start. The text is read no further than that.
fn whole_file_patch(text: &str, tag: similar::ChangeTag, lines: u64) -> (Option<String>, bool) {
    if text.is_empty() {
        return (None, false);
    }
    let lines = usize::try_from(lines).unwrap_or(usize::MAX);
    let (old_most, new_most) = if tag == similar::ChangeTag::Insert {
        (0, lines)
    } else {
        (lines, 0)
    };
    let mut hunk = PatchHunk::new(0, old_most, 0, new_most, TOOL_DIFF_PATCH_MAX_BYTES);
    for line in text.split_inclusive('\n') {
        if hunk.push(tag, line) {
            continue;
        }
        if hunk.body.is_empty() {
            let limit = hunk.limit;
            hunk.cut_line(tag, line, 0, limit);
        }
        return (Some(hunk.finish()), true);
    }
    (Some(hunk.finish()), false)
}

/// The ops of each hunk, with `context` unchanged lines around its changes,
/// as `TextDiff::grouped_ops` groups them, made one hunk at a time: a diff of
/// many changes has far more hunks than the bounded diff keeps.
fn hunk_groups(
    ops: &[similar::DiffOp],
    context: usize,
) -> impl Iterator<Item = Vec<similar::DiffOp>> + '_ {
    let last = ops.len().saturating_sub(1);
    let mut next = 0;
    let mut pending = Vec::new();
    std::iter::from_fn(move || {
        while let Some(&op) = ops.get(next) {
            let at = next;
            next += 1;
            let similar::DiffOp::Equal {
                mut old_index,
                mut new_index,
                mut len,
            } = op
            else {
                pending.push(op);
                continue;
            };
            // The unchanged lines before the first change and after the
            // last keep only their context.
            if at == 0 {
                let skipped = len.saturating_sub(context);
                old_index += skipped;
                new_index += skipped;
                len -= skipped;
            }
            if at == last {
                len = len.min(context);
            }
            // A longer unchanged run between two changes ends one hunk and
            // starts the next.
            if len > context * 2 {
                pending.push(similar::DiffOp::Equal {
                    old_index,
                    new_index,
                    len: context,
                });
                let skipped = len - context;
                let next_hunk = vec![similar::DiffOp::Equal {
                    old_index: old_index + skipped,
                    new_index: new_index + skipped,
                    len: context,
                }];
                return Some(std::mem::replace(&mut pending, next_hunk));
            }
            pending.push(similar::DiffOp::Equal {
                old_index,
                new_index,
                len,
            });
        }
        let hunk = std::mem::take(&mut pending);
        hunk.iter()
            .any(|op| op.tag() != similar::DiffTag::Equal)
            .then_some(hunk)
    })
}

/// One hunk of a [`bounded_patch`] as it is written.
struct PatchHunk {
    old_start: usize,
    new_start: usize,
    old_lines: usize,
    new_lines: usize,
    body: String,
    /// Bytes the body may take: the room left less the longest header the
    /// hunk could have.
    limit: usize,
}

impl PatchHunk {
    /// A hunk from these zero-based first lines, of at most these lengths,
    /// in `room` bytes.
    fn new(
        old_start: usize,
        old_most: usize,
        new_start: usize,
        new_most: usize,
        room: usize,
    ) -> Self {
        let longest = Self::header(old_start, old_most, new_start, new_most);
        Self {
            old_start,
            new_start,
            old_lines: 0,
            new_lines: 0,
            body: String::new(),
            limit: room.saturating_sub(longest.len()),
        }
    }

    fn of(ops: &[similar::DiffOp], room: usize) -> Self {
        let (old_start, new_start) = ops
            .first()
            .map_or((0, 0), |op| (op.old_range().start, op.new_range().start));
        let (old_end, new_end) = ops
            .last()
            .map_or((0, 0), |op| (op.old_range().end, op.new_range().end));
        Self::new(
            old_start,
            old_end - old_start,
            new_start,
            new_end - new_start,
            room,
        )
    }

    /// The hunk with all its lines, or `None` when they do not fit `room`.
    fn whole(
        diff: &similar::TextDiff<'_, '_, '_, str>,
        ops: &[similar::DiffOp],
        room: usize,
    ) -> Option<String> {
        let mut hunk = Self::of(ops, room);
        for op in ops {
            for change in diff.iter_changes(op) {
                if !hunk.push(change.tag(), change.value()) {
                    return None;
                }
            }
        }
        Some(hunk.finish())
    }

    /// The start of a hunk too long for `room`, from its first change, so
    /// the lines kept always show one: as many lines as fit. Of a replacement
    /// too long for what is left, the first lines of both sides, so what was
    /// replaced and what replaced it both show.
    fn cut(
        diff: &similar::TextDiff<'_, '_, '_, str>,
        ops: &[similar::DiffOp],
        room: usize,
    ) -> String {
        let ops = match ops.first() {
            Some(op) if op.tag() == similar::DiffTag::Equal => &ops[1..],
            _ => ops,
        };
        let mut hunk = Self::of(ops, room);
        for op in ops {
            if let similar::DiffOp::Replace {
                old_index,
                old_len,
                new_index,
                new_len,
            } = *op
            {
                let old = &diff.old_slices()[old_index..old_index + old_len];
                let new = &diff.new_slices()[new_index..new_index + new_len];
                let room = hunk.limit - hunk.body.len();
                if Self::size_within(old.iter().chain(new), room).is_none() {
                    hunk.split(old, new);
                    break;
                }
            }
            for change in diff.iter_changes(op) {
                if hunk.push(change.tag(), change.value()) {
                    continue;
                }
                if hunk.body.is_empty() {
                    let limit = hunk.limit;
                    hunk.cut_line(change.tag(), change.value(), 0, limit);
                }
                return hunk.finish();
            }
        }
        hunk.finish()
    }

    /// Of a replacement too long for the room left: the first lines of each
    /// side in half of it (or in what the other side leaves). A first line
    /// too long for its half is cut a little before where the two first
    /// lines start to differ, so the change itself shows on both sides.
    fn split(&mut self, old: &[&str], new: &[&str]) {
        let room = self.limit - self.body.len();
        let old_room = match (
            Self::size_within(old.iter(), room / 2),
            Self::size_within(new.iter(), room / 2),
        ) {
            (Some(size), _) => size,
            (None, Some(size)) => room - size,
            (None, None) => room / 2,
        };
        let start = match (old.first(), new.first()) {
            (Some(old), Some(new)) => {
                let differs = old
                    .bytes()
                    .zip(new.bytes())
                    .take_while(|(old, new)| old == new)
                    .count();
                let mut start = differs.saturating_sub(CUT_LINE_LEAD);
                // Bytes before `differs` are the same in both lines, so a
                // boundary in one is a boundary in the other.
                while !old.is_char_boundary(start) {
                    start -= 1;
                }
                start
            }
            _ => 0,
        };
        let middle = self.body.len() + old_room;
        self.side(similar::ChangeTag::Delete, old, start, middle);
        let limit = self.limit;
        self.side(similar::ChangeTag::Insert, new, start, limit);
    }

    /// The lines of one side of a replacement while they end within `end`
    /// bytes of body; of a first one too long, the stretch from `start`.
    fn side(&mut self, tag: similar::ChangeTag, lines: &[&str], start: usize, end: usize) {
        for (index, line) in lines.iter().enumerate() {
            if self.body.len() + Self::size(line) <= end {
                self.line(tag, line);
                continue;
            }
            if index == 0 {
                let room = end.saturating_sub(self.body.len());
                self.cut_line(tag, line, start, room);
            }
            break;
        }
    }

    /// Bytes `value` takes as a line of the hunk.
    fn size(value: &str) -> usize {
        // A last line without its line feed gets one, and Git's note.
        1 + value.len()
            + if value.ends_with('\n') {
                0
            } else {
                1 + NO_LINE_END.len()
            }
    }

    /// Bytes `lines` take together, when that is at most `room`.
    fn size_within<'a>(mut lines: impl Iterator<Item = &'a &'a str>, room: usize) -> Option<usize> {
        lines.try_fold(0, |total: usize, line| {
            Some(total + Self::size(line)).filter(|total| *total <= room)
        })
    }

    /// Adds one line when it fits, and says whether it did.
    fn push(&mut self, tag: similar::ChangeTag, value: &str) -> bool {
        if self.body.len() + Self::size(value) > self.limit {
            return false;
        }
        self.line(tag, value);
        true
    }

    fn line(&mut self, tag: similar::ChangeTag, value: &str) {
        self.write(tag, value);
        if !value.ends_with('\n') {
            self.body.push('\n');
            self.body.push_str(NO_LINE_END);
        }
    }

    /// A line too long for `room` bytes: as much of it from byte `start` as
    /// fits.
    fn cut_line(&mut self, tag: similar::ChangeTag, value: &str, start: usize, room: usize) {
        let text = value.strip_suffix('\n').unwrap_or(value);
        let start = start.min(text.len());
        let mut end = text.len().min(start + room.saturating_sub(2));
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        self.write(tag, &text[start..end]);
        self.body.push('\n');
    }

    fn write(&mut self, tag: similar::ChangeTag, text: &str) {
        let sign = match tag {
            similar::ChangeTag::Equal => ' ',
            similar::ChangeTag::Delete => '-',
            similar::ChangeTag::Insert => '+',
        };
        self.body.push(sign);
        self.body.push_str(text);
        if tag != similar::ChangeTag::Insert {
            self.old_lines += 1;
        }
        if tag != similar::ChangeTag::Delete {
            self.new_lines += 1;
        }
    }

    fn finish(self) -> String {
        let mut hunk = Self::header(
            self.old_start,
            self.old_lines,
            self.new_start,
            self.new_lines,
        );
        hunk.push_str(&self.body);
        hunk
    }

    /// `@@ -1,3 +1,4 @@`: one-based first lines, where an empty side names
    /// the line before it.
    fn header(old_start: usize, old_lines: usize, new_start: usize, new_lines: usize) -> String {
        let first = |start: usize, lines: usize| if lines == 0 { start } else { start + 1 };
        format!(
            "@@ -{},{old_lines} +{},{new_lines} @@\n",
            first(old_start, old_lines),
            first(new_start, new_lines)
        )
    }
}

/// Lines added and removed by a line diff, the same count `git diff` and the
/// Review panel give. Unchanged lines inside an edited region are not
/// changes: a replacement that keeps four of its lines adds and removes the
/// lines around them, not those four. The deadline keeps a pathological
/// rewrite from holding the tool host; past it the diff is still correct,
/// only possibly not minimal.
fn line_changes(status: FileDiffStatus, before: Option<&str>, after: Option<&str>) -> (u64, u64) {
    let before = before.unwrap_or_default();
    let after = after.unwrap_or_default();
    match status {
        FileDiffStatus::Added => (line_count(after), 0),
        FileDiffStatus::Deleted => (0, line_count(before)),
        FileDiffStatus::Modified => {
            if before == after {
                return (0, 0);
            }
            changed_lines(&line_diff(&text_lines(before), &text_lines(after)))
        }
    }
}

/// A text's lines with their line ends. Only a line feed ends a line, as Git
/// and editors count them: a carriage return alone stays inside its line, so
/// line numbers match the file's.
fn text_lines(text: &str) -> Vec<&str> {
    text.split_inclusive('\n').collect()
}

/// Lines keep their terminators here, so a changed final newline still
/// counts as the one-line mutation it is.
fn line_diff<'lines, 'text>(
    before: &'lines [&'text str],
    after: &'lines [&'text str],
) -> similar::TextDiff<'text, 'text, 'lines, str> {
    similar::TextDiff::configure()
        .timeout(TOOL_DIFF_LINE_BUDGET)
        .diff_slices(before, after)
}

fn changed_lines(diff: &similar::TextDiff<'_, '_, '_, str>) -> (u64, u64) {
    diff.ops()
        .iter()
        .fold((0, 0), |(additions, deletions), op| match op.tag() {
            similar::DiffTag::Equal => (additions, deletions),
            _ => (
                additions + u64::try_from(op.new_range().len()).unwrap_or(u64::MAX),
                deletions + u64::try_from(op.old_range().len()).unwrap_or(u64::MAX),
            ),
        })
}

fn line_count(body: &str) -> u64 {
    u64::try_from(body.lines().count()).unwrap_or(u64::MAX)
}

fn push_tool_diff(diffs: &mut Vec<FileDiff>, diff: FileDiff, truncated: &mut bool) {
    if diffs.len() < TOOL_DIFF_MAX_FILES {
        diffs.push(diff);
    } else {
        *truncated = true;
    }
}

fn output_with_diffs(text: String, diffs: Vec<FileDiff>, diffs_truncated: bool) -> ToolOutput {
    ToolOutput {
        text,
        metadata: json!({
            "diffs": diffs,
            "diffsTruncated": diffs_truncated,
        }),
    }
}

const TOOL_OUTPUT_MAX_LINES: usize = 2_000;
const TOOL_OUTPUT_MAX_BYTES: usize = 50 * 1_024;

pub(crate) async fn truncate_output(text: String) -> CoreResult<ToolOutput> {
    truncate_output_at(text, &tool_output_dir()).await
}

pub(crate) async fn truncate_output_at(text: String, directory: &Path) -> CoreResult<ToolOutput> {
    let total_lines = text.lines().count();
    if total_lines <= TOOL_OUTPUT_MAX_LINES && text.len() <= TOOL_OUTPUT_MAX_BYTES {
        return Ok(output(text));
    }
    let preview = output_preview(&text);
    let saved = save_whole(text.as_bytes(), directory, "tool").await;
    let removed = text.len().saturating_sub(preview.len());
    let notice = cut_notice(&saved, removed, false);
    Ok(ToolOutput {
        text: format!("{preview}\n\n{notice}"),
        metadata: cut_metadata(&saved),
    })
}

/// Saves the whole of a cut text in a new file of `directory`, for the cut
/// to name. A save that fails (a full disk, a folder that cannot be
/// written) costs only the file: it is logged, what it left is removed, and
/// the system's words for it come back for the note, since the cut text is
/// still worth having.
pub(crate) async fn save_whole(
    bytes: &[u8],
    directory: &Path,
    prefix: &str,
) -> Result<PathBuf, String> {
    let (path, mut file) = crate::data_folder::new_private_file(directory, prefix)
        .await
        .map_err(|error| unsaved(directory, &error))?;
    let written = async {
        file.write_all(bytes).await?;
        file.flush().await
    };
    if let Err(error) = written.await {
        drop(file);
        let _ = tokio::fs::remove_file(&path).await;
        return Err(unsaved(directory, &error));
    }
    Ok(path)
}

/// Why a save in `directory` failed, as a cut's note says it, logged.
fn unsaved(directory: &Path, error: &std::io::Error) -> String {
    tracing::warn!(
        %error,
        folder = %directory.display(),
        "the whole of a cut tool output could not be saved; the cut is returned without it"
    );
    format!(
        "Saving all of it in {} failed ({error})",
        directory.display()
    )
}

/// A cut output's metadata: cut, and where the whole is when it was saved.
fn cut_metadata(saved: &Result<PathBuf, String>) -> Value {
    match saved {
        Ok(path) => json!({"truncated": true, "outputPath": path}),
        Err(_) => json!({"truncated": true}),
    }
}

/// What follows the start of a cut output: where the whole of it is and
/// how to read it, or why it could not be saved, and how much is left out.
fn cut_notice(saved: &Result<PathBuf, String>, removed: usize, failed: bool) -> String {
    let lead = if failed {
        "The tool call failed and its output was truncated."
    } else {
        "The tool call succeeded but its output was truncated."
    };
    let whole = match saved {
        Ok(path) => format!(
            "Full output saved to: {}\n\
             Use grep on that path or read it with offset/limit.",
            path.display()
        ),
        Err(why) => format!("{why}, so only the part above can be read."),
    };
    format!("{lead} {whole}\n\n...{removed} bytes truncated...")
}

/// An MCP server's text as it is cut for the model (a tool's result or
/// error, a resource read, Code Mode's answer): as a native tool's output
/// is, with two differences for text that often comes as a single line.
/// JSON on one line (the whole text, or a long line of it, such as an
/// embedded resource's) is saved, and shown, indented one value a line, so
/// the file can be read by line, and a line longer than what is left of the
/// 50 KiB is cut inside it rather than left out. JSON that fits once
/// indented (written with wider indents than two spaces, say) is not cut.
/// Gives the output (the text, or its JSON indented; cut, its metadata says
/// so) and, when it was cut and the whole could be saved, the file holding
/// the whole and whether it holds it indented rather than as it came.
pub(crate) async fn cut_mcp_text(
    text: String,
    directory: &Path,
    failed: bool,
) -> CoreResult<(ToolOutput, Option<(PathBuf, bool)>)> {
    if within_tool_output_limits(&text) {
        return Ok((output(text), None));
    }
    let indented = indented_json(&text);
    let reformatted = indented.is_some();
    let readable = indented.unwrap_or(text);
    if reformatted && within_tool_output_limits(&readable) {
        return Ok((output(readable), None));
    }
    let (cut, path) = cut_laid_out(&readable, directory, failed).await;
    Ok((cut, path.map(|path| (path, reformatted))))
}

/// `readable`, text past the limits as [`cut_mcp_text`] lays it out, cut:
/// its start, then where the whole was saved in `directory` (the file too),
/// or why it could not be.
async fn cut_laid_out(
    readable: &str,
    directory: &Path,
    failed: bool,
) -> (ToolOutput, Option<PathBuf>) {
    let preview = filled_preview(readable);
    let saved = save_whole(readable.as_bytes(), directory, "tool").await;
    let removed = readable.len().saturating_sub(preview.len());
    let notice = cut_notice(&saved, removed, failed);
    (
        ToolOutput {
            text: format!("{preview}\n\n{notice}"),
            metadata: cut_metadata(&saved),
        },
        saved.ok(),
    )
}

/// A line longer than this is taken for data written on one line (JSON,
/// minified code) rather than prose: it is indented when it is JSON, and a
/// mentioned resource's cut goes inside it rather than before it.
pub(crate) const LONG_LINE_BYTES: usize = 2_000;

fn within_tool_output_limits(text: &str) -> bool {
    text.len() <= TOOL_OUTPUT_MAX_BYTES && text.lines().count() <= TOOL_OUTPUT_MAX_LINES
}

/// `text` with its JSON indented, or `None` when it holds none to indent:
/// the whole of it when it is one JSON object or array, else each line of
/// it longer than [`LONG_LINE_BYTES`] that is one. Only whitespace outside strings is
/// added, so every value stays as the server wrote it, its digits and
/// repeated keys included, where parsing and writing it again would round
/// a long number and keep one of two same keys; [`indent_json`] says how
/// far it is indented. The lines of a text share one budget, that of the
/// whole text, and are indented alike, so a text of many such lines grows
/// no more than one of its length would.
pub(crate) fn indented_json(text: &str) -> Option<String> {
    if let Some(whole) = json_container(text) {
        return Some(indent_json(whole));
    }
    // The JSON of each long line, in order, for the two passes below: one
    // entry per 2,000 bytes at most, where one a line could take more room
    // than the text.
    let found: Vec<Option<&str>> = text
        .split_inclusive('\n')
        .filter(|line| line.len() > LONG_LINE_BYTES)
        .map(json_container)
        .collect();
    if found.iter().all(Option::is_none) {
        return None;
    }
    // Each line, with its JSON when it is a long line of JSON.
    let lines = || {
        let mut jsons = found.iter().copied();
        text.split_inclusive('\n').map(move |line| {
            let json = (line.len() > LONG_LINE_BYTES).then(|| jsons.next().flatten());
            (line, json.flatten())
        })
    };
    let mut layout = JsonLayout::new();
    for (line, json) in lines() {
        match json {
            Some(json) => {
                layout.count(json);
                layout.length += usize::from(line.ends_with('\n'));
            }
            None => layout.length += line.len(),
        }
    }
    let (indent, length) = layout.deepest_indent(json_budget(text.len()));
    let mut readable = String::with_capacity(length);
    for (line, json) in lines() {
        match json {
            Some(json) => {
                write_json(json, indent, &mut readable);
                if line.ends_with('\n') {
                    readable.push('\n');
                }
            }
            None => readable.push_str(line),
        }
    }
    debug_assert_eq!(readable.len(), length);
    Some(readable)
}

/// `text` trimmed, when it is one JSON object or array.
fn json_container(text: &str) -> Option<&str> {
    let json = text.trim();
    (json.starts_with(['{', '[']) && serde_json::from_str::<serde::de::IgnoredAny>(json).is_ok())
        .then_some(json)
}

/// How deep JSON is laid out: what a container nested deeper holds stays
/// on its line, so a line starts with at most 64 spaces.
const JSON_INDENT_DEPTH: usize = 32;
/// How many times longer than written laying JSON out may make it (or
/// [`TOOL_OUTPUT_MAX_BYTES`], for short JSON), a text of many JSON lines
/// counted as a whole. Short values nested deep gain the most, and a
/// hostile text (`[[[…1…]]]`) gains space with the square of its length,
/// so past this lines are indented less.
const JSON_INDENT_GROWTH: usize = 4;

/// How long JSON laid out from `written` bytes may come to: see
/// [`JSON_INDENT_GROWTH`].
fn json_budget(written: usize) -> usize {
    written
        .saturating_mul(JSON_INDENT_GROWTH)
        .max(TOOL_OUTPUT_MAX_BYTES)
}

/// What [`walk_json`] hands on: JSON's tokens as written, and where laying
/// it out adds whitespace.
enum JsonPiece<'a> {
    /// A string, number or literal, a bracket, a comma or a colon.
    Token(&'a str),
    /// A line break before the next token, in a container `level` deep
    /// (1 for the outermost one's values), the next line indented `indent`
    /// levels.
    Line { level: usize, indent: usize },
    /// The space after a colon, `level` deep.
    Space { level: usize },
}

/// Hand `piece` each token of valid JSON `json` in order, without the
/// whitespace between them, and each place laying it out one value a line
/// breaks a line or adds a space. An empty container is one token pair
/// with nothing between.
fn walk_json<'a>(json: &'a str, mut piece: impl FnMut(JsonPiece<'a>)) {
    let bytes = json.as_bytes();
    let blank = |byte: u8| matches!(byte, b' ' | b'\t' | b'\n' | b'\r');
    // How many containers the next token is in.
    let mut depth = 0usize;
    let mut at = 0;
    // Every index stops after an ASCII byte or at the end, so each slice is
    // on character boundaries.
    while let Some(&byte) = bytes.get(at) {
        let start = at;
        at += 1;
        match byte {
            b'"' => {
                while let Some(&byte) = bytes.get(at) {
                    at += 1;
                    match byte {
                        b'\\' => at += json[at..].chars().next().map_or(0, char::len_utf8),
                        b'"' => break,
                        _ => {}
                    }
                }
                piece(JsonPiece::Token(&json[start..at]));
            }
            b'{' | b'[' => {
                piece(JsonPiece::Token(&json[start..at]));
                let mut next = at;
                while bytes.get(next).copied().is_some_and(blank) {
                    next += 1;
                }
                if matches!(bytes.get(next), Some(b'}' | b']')) {
                    at = next + 1;
                    piece(JsonPiece::Token(&json[next..at]));
                } else {
                    depth += 1;
                    piece(JsonPiece::Line {
                        level: depth,
                        indent: depth,
                    });
                }
            }
            b'}' | b']' => {
                piece(JsonPiece::Line {
                    level: depth,
                    indent: depth.saturating_sub(1),
                });
                depth = depth.saturating_sub(1);
                piece(JsonPiece::Token(&json[start..at]));
            }
            b',' => {
                piece(JsonPiece::Token(","));
                piece(JsonPiece::Line {
                    level: depth,
                    indent: depth,
                });
            }
            b':' => {
                piece(JsonPiece::Token(":"));
                piece(JsonPiece::Space { level: depth });
            }
            byte if blank(byte) => {}
            _ => {
                while bytes.get(at).is_some_and(|&byte| {
                    !blank(byte) && !matches!(byte, b',' | b':' | b'[' | b']' | b'{' | b'}' | b'"')
                }) {
                    at += 1;
                }
                piece(JsonPiece::Token(&json[start..at]));
            }
        }
    }
}

/// Valid JSON `json` laid out one value a line, two spaces an indent, as
/// `serde_json::to_string_pretty` lays it out, with every token as written,
/// down to [`JSON_INDENT_DEPTH`] levels. When that would make it more than
/// [`JSON_INDENT_GROWTH`] times as long (and longer than
/// [`TOOL_OUTPUT_MAX_BYTES`]), lines deeper than the most levels that keep
/// it within that are indented only as far as those levels, so each value
/// is still on its own line.
fn indent_json(json: &str) -> String {
    let mut layout = JsonLayout::new();
    layout.count(json);
    let (indent, length) = layout.deepest_indent(json_budget(json.len()));
    let mut out = String::with_capacity(length);
    write_json(json, indent, &mut out);
    debug_assert_eq!(out.len(), length);
    out
}

/// How long laying out JSON comes to, counted without writing it, so that
/// how deep to indent it can be chosen first.
struct JsonLayout {
    /// Its length with no line indented: the tokens, a byte for each break
    /// and space, and whatever else the text it is in keeps as it is.
    length: usize,
    /// How many lines would be indented each number of levels.
    lines: [usize; JSON_INDENT_DEPTH + 1],
}

impl JsonLayout {
    fn new() -> Self {
        Self {
            length: 0,
            lines: [0; JSON_INDENT_DEPTH + 1],
        }
    }

    /// Counts valid JSON `json` in.
    fn count(&mut self, json: &str) {
        walk_json(json, |piece| match piece {
            JsonPiece::Token(token) => self.length += token.len(),
            JsonPiece::Line { level, indent } if level <= JSON_INDENT_DEPTH => {
                self.length += 1;
                self.lines[indent] += 1;
            }
            JsonPiece::Space { level } if level <= JSON_INDENT_DEPTH => self.length += 1,
            JsonPiece::Line { .. } | JsonPiece::Space { .. } => {}
        });
    }

    /// The most levels lines may be indented (two bytes a level) for all
    /// that was counted to come to at most `most` bytes (0 when not even
    /// one level fits), and how long it then comes to.
    fn deepest_indent(&self, most: usize) -> (usize, usize) {
        let mut length = self.length;
        let mut indented = self.lines.iter().sum::<usize>();
        let mut indent = 0;
        for level in 1..=JSON_INDENT_DEPTH {
            // Lines indented this many levels or more.
            indented -= self.lines[level - 1];
            if length + 2 * indented > most {
                break;
            }
            length += 2 * indented;
            indent = level;
        }
        (indent, length)
    }
}

/// Valid JSON `json` laid out one value a line onto `out`, each line
/// indented as far as it would be, but at most `indent` levels.
fn write_json(json: &str, indent: usize, out: &mut String) {
    walk_json(json, |piece| match piece {
        JsonPiece::Token(token) => out.push_str(token),
        JsonPiece::Line {
            level,
            indent: wanted,
        } if level <= JSON_INDENT_DEPTH => {
            out.push('\n');
            for _ in 0..wanted.min(indent) {
                out.push_str("  ");
            }
        }
        JsonPiece::Space { level } if level <= JSON_INDENT_DEPTH => out.push(' '),
        JsonPiece::Line { .. } | JsonPiece::Space { .. } => {}
    });
}

/// The first 50 KiB (and at most 2,000 lines) of `text`, the line that
/// passes the limit cut where it does, keeping its characters whole (see
/// [`whole_cut`]).
fn filled_preview(text: &str) -> &str {
    let mut end = 0;
    for (index, line) in text.split_inclusive('\n').enumerate() {
        if index == TOOL_OUTPUT_MAX_LINES {
            break;
        }
        if end + line.len() > TOOL_OUTPUT_MAX_BYTES {
            end = whole_cut(text, TOOL_OUTPUT_MAX_BYTES);
            break;
        }
        end += line.len();
    }
    text[..end].trim_end_matches(['\n', '\r'])
}

/// The most a cut keeps of a cluster of characters shown as one (an emoji
/// with its skin tone and joiners, a flag, a letter with its marks) by
/// leaving it out whole; a longer one (marks stacked without end) is cut
/// between two of its characters instead.
const CLUSTER_BYTES: usize = 64;

/// Where text cut at byte `end` of `text` ends: there, when no character or
/// cluster of them spans it, else before the character or cluster `end`
/// falls in (see [`CLUSTER_BYTES`]), so an emoji, a flag or a CJK character
/// is never shown in part.
pub(crate) fn whole_cut(text: &str, end: usize) -> usize {
    let mut end = end.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut cursor = unicode_segmentation::GraphemeCursor::new(end, text.len(), true);
    if cursor.is_boundary(text, 0).unwrap_or(true) {
        return end;
    }
    match cursor.prev_boundary(text, 0) {
        Ok(Some(start)) if end - start <= CLUSTER_BYTES => start,
        _ => end,
    }
}

/// The least room the head of a long line after others is shown in: less
/// would show a fragment (a path cut short) rather than a start worth
/// reading.
const LONG_LINE_HEAD_MIN: usize = 256;

/// The start of `text` a native tool's cut output shows: whole lines, up to
/// 2,000 of them and 50 KiB. A line too long to show whole (minified code, a
/// JSON dump) shows its head, ending in a cut mark, when it is the first,
/// so the preview is never empty, or when it is data on one line (over
/// [`LONG_LINE_BYTES`]) after shorter ones and at least
/// [`LONG_LINE_HEAD_MIN`] bytes are left for it (a head cut shorter than
/// 2,000 characters says only that the line goes on); any other line that
/// does not fit is left out whole, so no path or match is shown in part.
fn output_preview(text: &str) -> String {
    let mut preview = Vec::new();
    let mut bytes = 0;
    for line in text.lines().take(TOOL_OUTPUT_MAX_LINES) {
        let size = line.len() + usize::from(!preview.is_empty());
        if bytes + size > TOOL_OUTPUT_MAX_BYTES {
            if preview.is_empty() {
                return text::shown(line, true).into_owned();
            }
            if line.len() > LONG_LINE_BYTES {
                let room = TOOL_OUTPUT_MAX_BYTES.saturating_sub(bytes + 1);
                // Its first 2,000 characters, when they fit; the line whole
                // never does.
                let head = text::shown(line, false);
                if head.len() <= room {
                    preview.push(head);
                } else if room >= LONG_LINE_HEAD_MIN + text::LINE_PART_CUT.len() {
                    let end = whole_cut(line, room - text::LINE_PART_CUT.len());
                    preview.push(std::borrow::Cow::Owned(format!(
                        "{}{}",
                        &line[..end],
                        text::LINE_PART_CUT
                    )));
                }
            }
            break;
        }
        preview.push(std::borrow::Cow::Borrowed(line));
        bytes += size;
    }
    preview.join("\n")
}

/// Whether `path` lies in the chat home `chat_home` (see
/// [`haarness_core::ExecutionSettings::chat_home`]), whose searches read no
/// ignore file from the folders above it.
pub(crate) fn within_chat_home(path: &Path, chat_home: Option<&Path>) -> bool {
    chat_home.is_some_and(|home| {
        path.starts_with(home)
            || haarness_core::paths::canonicalize(path).is_ok_and(|path| {
                haarness_core::paths::canonicalize(home).is_ok_and(|home| path.starts_with(home))
            })
    })
}

pub(crate) fn tool_output_dir() -> PathBuf {
    crate::data_folder().map_or_else(
        || crate::data_folder::private_temp_folder().join("tool-output"),
        |folder| folder.join("tool-output"),
    )
}
fn tool_error(error: impl std::fmt::Display) -> CoreError {
    CoreError::Tool(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, extract::State, http::HeaderMap, routing::post};
    use haarness_core::ToolContext;
    use haarness_protocol::{ThreadId, TurnId};
    use haarness_workflow_catalog::WorkflowCatalog;
    use tokio_util::sync::CancellationToken;

    /// The Python fixtures run with: Windows has no `python3` command.
    const PYTHON: &str = if cfg!(windows) { "python" } else { "python3" };

    type MediaRequests = Arc<parking_lot::Mutex<Vec<(HeaderMap, Value)>>>;

    struct StubManagement;

    fn language_fixture(name: &str) -> String {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../haarness-language/tests/fixtures")
            .join(name)
            .display()
            .to_string()
    }

    fn language_test_service(workspace: &Path) -> Arc<LanguageService> {
        Arc::new(LanguageService::new(
            workspace.to_path_buf(),
            haarness_language::LspConfig {
                builtins: false,
                diagnostic_timeout_ms: 2_000,
                request_timeout_ms: 2_000,
                servers: std::collections::BTreeMap::from([(
                    "mock".into(),
                    haarness_language::LspServerConfig {
                        command: vec![PYTHON.into(), language_fixture("mock_lsp.py")],
                        extensions: vec![".mock".into()],
                        ..haarness_language::LspServerConfig::default()
                    },
                )]),
                ..haarness_language::LspConfig::default()
            },
            haarness_language::FormatterConfig {
                enabled: true,
                builtins: false,
                formatters: std::collections::BTreeMap::from([(
                    "mockfmt".into(),
                    haarness_language::FormatterDefinition {
                        command: vec![
                            PYTHON.into(),
                            language_fixture("mock_formatter.py"),
                            "$FILE".into(),
                        ],
                        extensions: vec![".mock".into()],
                        ..haarness_language::FormatterDefinition::default()
                    },
                )]),
            },
        ))
    }

    fn tool_context(workspace: &Path) -> ToolContext {
        ToolContext {
            execution: haarness_core::ExecutionSettings::default(),
            thread_id: ThreadId::new(),
            turn_id: TurnId::new(),
            workspace: workspace.to_path_buf(),
            authorized_external_paths: Vec::new(),
            cancel: CancellationToken::new(),
            invoker: None,
        }
    }

    #[tokio::test]
    async fn read_attaches_nested_instruction_files_once_per_thread() {
        let root =
            std::env::temp_dir().join(format!("haarness-read-nested-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(root.join("crates/api/src")).unwrap();
        std::fs::write(root.join("AGENTS.md"), "ROOT_RULES").unwrap();
        std::fs::write(root.join("crates/AGENTS.md"), "CRATE_RULES").unwrap();
        std::fs::write(root.join("crates/api/CLAUDE.md"), "CLAUDE_RULES").unwrap();
        std::fs::write(root.join("crates/api/src/lib.rs"), "fn api() {}").unwrap();
        let workspace = haarness_core::paths::canonicalize(&root).unwrap();

        let registry = NativeToolRegistry::new(workspace.clone());
        let read = registry.get("read").unwrap();
        let context = tool_context(&workspace);
        let first = read
            .execute(json!({"path":"crates/api/src/lib.rs"}), context.clone())
            .await
            .unwrap();
        assert!(first.text.starts_with("fn api() {}"), "{}", first.text);
        assert!(first.text.contains("CRATE_RULES"));
        assert!(
            !first.text.contains("CLAUDE_RULES"),
            "Claude files are opt-in"
        );
        assert!(
            !first.text.contains("ROOT_RULES"),
            "the root file is already in the system prompt"
        );
        assert_eq!(first.metadata["loaded"].as_array().unwrap().len(), 1);

        let second = read
            .execute(json!({"path":"crates/api/src/lib.rs"}), context.clone())
            .await
            .unwrap();
        assert!(
            !second.text.contains("CRATE_RULES"),
            "attached once per thread"
        );
        assert!(second.metadata.get("loaded").is_none());
        let other_thread = read
            .execute(
                json!({"path":"crates/api/src/lib.rs"}),
                tool_context(&workspace),
            )
            .await
            .unwrap();
        assert!(other_thread.text.contains("CRATE_RULES"));

        let compat = NativeToolRegistry::new(workspace.clone()).with_claude_instructions(true);
        let with_claude = compat
            .get("read")
            .unwrap()
            .execute(
                json!({"path":"crates/api/src/lib.rs"}),
                tool_context(&workspace),
            )
            .await
            .unwrap();
        assert!(with_claude.text.contains("CLAUDE_RULES"));
        assert!(with_claude.text.contains("CRATE_RULES"));
        let loaded = with_claude.metadata["loaded"].as_array().unwrap();
        assert_eq!(loaded.len(), 2);
        assert!(
            Path::new(loaded[0].as_str().unwrap()).ends_with("crates/api/CLAUDE.md"),
            "nearest first"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    /// The turn's view of its context, as the runtime hands it to a tool.
    struct InView(haarness_core::instructions::InContext);

    #[async_trait]
    impl haarness_core::ToolInvoker for InView {
        fn instructions_in_context(&self) -> Option<haarness_core::instructions::InContext> {
            Some(Arc::clone(&self.0))
        }
        async fn invoke(&self, name: &str, _arguments: Value) -> CoreResult<ToolOutput> {
            panic!("read invoked {name}");
        }
        fn side_effectful_for(&self, _name: &str, _arguments: &Value) -> CoreResult<bool> {
            Ok(false)
        }
    }

    #[tokio::test]
    async fn read_attaches_a_nested_instruction_file_again_once_it_is_out_of_view() {
        let root =
            std::env::temp_dir().join(format!("haarness-read-in-view-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(root.join("crates/api/src")).unwrap();
        std::fs::write(root.join("crates/AGENTS.md"), "CRATE_RULES").unwrap();
        std::fs::write(root.join("crates/api/src/lib.rs"), "fn api() {}").unwrap();
        std::fs::write(root.join("crates/api/src/main.rs"), "fn main() {}").unwrap();
        let workspace = haarness_core::paths::canonicalize(&root).unwrap();
        let registry = NativeToolRegistry::new(workspace.clone());
        let read = registry.get("read").unwrap();
        let view = haarness_core::instructions::InContext::default();
        let mut context = tool_context(&workspace);
        context.invoker = Some(Arc::new(InView(Arc::clone(&view))));

        let first = read
            .execute(json!({"path":"crates/api/src/lib.rs"}), context.clone())
            .await
            .unwrap();
        assert!(first.text.contains("CRATE_RULES"), "{}", first.text);
        assert_eq!(view.lock().len(), 1, "the turn sees what was attached");
        // Still in view: another read in that folder does not repeat it.
        let second = read
            .execute(json!({"path":"crates/api/src/main.rs"}), context.clone())
            .await
            .unwrap();
        assert!(!second.text.contains("CRATE_RULES"), "{}", second.text);
        // Compaction took the first result out of the conversation: the
        // next round's view no longer holds it, and a read brings it back.
        view.lock().clear();
        let third = read
            .execute(json!({"path":"crates/api/src/main.rs"}), context.clone())
            .await
            .unwrap();
        assert!(third.text.contains("CRATE_RULES"), "{}", third.text);
        assert_eq!(third.metadata["loaded"].as_array().unwrap().len(), 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A turn whose `read` rules deny `denied/AGENTS.md`.
    struct DenyNested(PathBuf);

    #[async_trait]
    impl haarness_core::ToolInvoker for DenyNested {
        async fn invoke(&self, name: &str, _arguments: Value) -> CoreResult<ToolOutput> {
            panic!("read invoked {name}");
        }
        fn side_effectful_for(&self, _name: &str, _arguments: &Value) -> CoreResult<bool> {
            Ok(false)
        }
        fn read_rules(&self) -> Option<haarness_core::PermissionEngine> {
            let mut rules = haarness_core::PermissionEngine::build_defaults();
            rules.add_rule(haarness_core::PermissionRule {
                pattern: "read:denied/AGENTS.md".into(),
                decision: haarness_core::PermissionDecision::Deny,
            });
            rules.set_workspace(&self.0);
            Some(rules)
        }
    }

    #[tokio::test]
    async fn read_leaves_out_nested_instruction_files_no_prompt_may_carry() {
        let root =
            std::env::temp_dir().join(format!("haarness-read-nested-out-{}", uuid::Uuid::now_v7()));
        let project = root.join("project");
        for folder in [
            "kept", "note", "linked", "secret", "denied", "huge", "large",
        ] {
            std::fs::create_dir_all(project.join(folder)).unwrap();
            std::fs::write(project.join(folder).join("a.rs"), "fn a() {}").unwrap();
        }
        std::fs::write(root.join("notes.md"), "NOTE_RULES").unwrap();
        std::fs::write(root.join(".zsh_history"), "HISTORY_LINES").unwrap();
        std::fs::write(project.join(".env"), "ENV_SECRET").unwrap();
        std::fs::write(project.join("kept/AGENTS.md"), "KEPT_RULES").unwrap();
        std::fs::write(project.join("denied/AGENTS.md"), "DENIED_RULES").unwrap();
        std::fs::write(project.join("large/AGENTS.md"), "LARGE_RULES ".repeat(3500)).unwrap();
        // A sparse 2 GiB file: judged by its size, never read.
        std::fs::File::create(project.join("huge/AGENTS.md"))
            .unwrap()
            .set_len(2 << 30)
            .unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("../../notes.md", project.join("note/AGENTS.md")).unwrap();
            std::os::unix::fs::symlink("../../.zsh_history", project.join("linked/AGENTS.md"))
                .unwrap();
            std::os::unix::fs::symlink("../.env", project.join("secret/AGENTS.md")).unwrap();
        }
        let workspace = haarness_core::paths::canonicalize(&project).unwrap();
        let registry = NativeToolRegistry::new(workspace.clone());
        let read = registry.get("read").unwrap();
        let mut context = tool_context(&workspace);
        context.invoker = Some(Arc::new(DenyNested(workspace.clone())));

        let kept = read
            .execute(json!({"path":"kept/a.rs"}), context.clone())
            .await
            .unwrap();
        assert!(kept.text.contains("KEPT_RULES"), "{}", kept.text);
        assert_eq!(kept.metadata["loaded"].as_array().unwrap().len(), 1);
        // A personal note a link leads to outside the project still attaches.
        #[cfg(unix)]
        {
            let note = read
                .execute(json!({"path":"note/a.rs"}), context.clone())
                .await
                .unwrap();
            assert!(note.text.contains("NOTE_RULES"), "{}", note.text);
        }
        for (folder, hidden) in [
            ("linked", "HISTORY_LINES"),
            ("secret", "ENV_SECRET"),
            ("denied", "DENIED_RULES"),
            ("large", "LARGE_RULES"),
            ("huge", "\0"),
        ] {
            let output = read
                .execute(json!({"path": format!("{folder}/a.rs")}), context.clone())
                .await
                .unwrap();
            assert!(output.text.starts_with("fn a() {}"), "{}", output.text);
            assert!(!output.text.contains(hidden), "{folder}: {}", output.text);
            assert!(
                !output.text.contains("<instructions"),
                "{folder}: {}",
                output.text
            );
            assert!(output.metadata.get("loaded").is_none(), "{folder}");
        }
        // Without the rule (a read outside a turn), the same file attaches.
        let plain = read
            .execute(json!({"path":"denied/a.rs"}), tool_context(&workspace))
            .await
            .unwrap();
        assert!(plain.text.contains("DENIED_RULES"), "{}", plain.text);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A repository opened at a subfolder: a folder's AGENTS.md that links to
    /// a file elsewhere in the repository attaches as before.
    #[cfg(unix)]
    #[tokio::test]
    async fn read_attaches_a_nested_file_linked_elsewhere_in_the_repository() {
        let root = std::env::temp_dir().join(format!(
            "haarness-read-nested-repo-{}",
            uuid::Uuid::now_v7()
        ));
        let repository = root.join("mono");
        std::fs::create_dir_all(repository.join(".git")).unwrap();
        std::fs::create_dir_all(repository.join("shared")).unwrap();
        std::fs::create_dir_all(repository.join("app/pkg")).unwrap();
        std::fs::write(repository.join("shared/pkg-rules.md"), "SHARED_RULES").unwrap();
        std::fs::write(repository.join("app/pkg/a.rs"), "fn a() {}").unwrap();
        std::os::unix::fs::symlink(
            "../../shared/pkg-rules.md",
            repository.join("app/pkg/AGENTS.md"),
        )
        .unwrap();
        let workspace = haarness_core::paths::canonicalize(repository.join("app")).unwrap();
        let read = NativeToolRegistry::new(workspace.clone())
            .get("read")
            .unwrap();
        let output = read
            .execute(json!({"path":"pkg/a.rs"}), tool_context(&workspace))
            .await
            .unwrap();
        assert!(output.text.contains("SHARED_RULES"), "{}", output.text);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn read_returns_pdf_and_audio_as_provider_visible_attachments() {
        let root =
            std::env::temp_dir().join(format!("haarness-read-media-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&root).unwrap();
        let pdf = root.join("notes.pdf");
        let audio = root.join("meeting.mp3");
        std::fs::write(&pdf, b"%PDF-1.4\n1 0 obj<<>>endobj\n%%EOF\n").unwrap();
        std::fs::write(&audio, b"ID3").unwrap();
        let registry = NativeToolRegistry::new(root.clone());

        let pdf_output = registry
            .get("read")
            .unwrap()
            .execute(json!({"path":"notes.pdf"}), tool_context(&root))
            .await
            .unwrap();
        assert!(pdf_output.text.starts_with("PDF read successfully:"));
        assert_eq!(pdf_output.metadata["mime"], "application/pdf");
        assert_eq!(
            pdf_output.metadata["attachments"][0],
            haarness_core::paths::canonicalize(&pdf)
                .unwrap()
                .display()
                .to_string()
        );

        let audio_output = registry
            .get("read")
            .unwrap()
            .execute(json!({"path":"meeting.mp3"}), tool_context(&root))
            .await
            .unwrap();
        assert!(audio_output.text.starts_with("Audio read successfully:"));
        assert_eq!(audio_output.metadata["mime"], "audio/mpeg");
        assert_eq!(
            audio_output.metadata["attachments"][0],
            haarness_core::paths::canonicalize(&audio)
                .unwrap()
                .display()
                .to_string()
        );

        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn read_shows_images_as_providers_take_them() {
        let root =
            std::env::temp_dir().join(format!("haarness-read-image-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&root).unwrap();
        // A valid 1×1 PNG, the same pixels saved as BMP, and text named .png.
        let png = STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC")
            .unwrap();
        std::fs::write(root.join("dot.png"), &png).unwrap();
        let mut bmp = b"BM".to_vec();
        for value in [58_u32, 0, 54, 40, 1, 1] {
            bmp.extend(value.to_le_bytes());
        }
        bmp.extend([1, 0, 24, 0]);
        bmp.extend([0_u8; 24]);
        bmp.extend([0, 0, 255, 0]);
        std::fs::write(root.join("dot.bmp"), &bmp).unwrap();
        std::fs::write(root.join("notes.png"), b"just text").unwrap();
        let registry = NativeToolRegistry::new(root.clone());
        let read = |path: &'static str| {
            let registry = &registry;
            let root = &root;
            async move {
                registry
                    .get("read")
                    .unwrap()
                    .execute(json!({ "path": path }), tool_context(root))
                    .await
            }
        };

        let kept = read("dot.png").await.unwrap();
        assert_eq!(kept.metadata["mime"], "image/png");
        assert_eq!(
            kept.metadata["attachments"][0],
            haarness_core::paths::canonicalize(root.join("dot.png"))
                .unwrap()
                .display()
                .to_string()
        );
        let converted = read("dot.bmp").await.unwrap();
        assert!(
            converted.text.contains("shown to you as a 1×1 PNG"),
            "{}",
            converted.text
        );
        assert_eq!(converted.metadata["mime"], "image/png");
        assert!(
            converted.metadata["attachments"][0]
                .as_str()
                .unwrap()
                .starts_with("data:image/png;name=dot.bmp;base64,iVBORw0KGgo")
        );
        let refused = read("notes.png").await.unwrap_err().to_string();
        assert!(refused.contains("notes.png is not an image"), "{refused}");

        let _ = std::fs::remove_dir_all(root);
    }

    async fn media_fixture(
        State(requests): State<MediaRequests>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> Json<Value> {
        let video = body["model"] == "video-fixture";
        requests.lock().push((headers, body));
        if video {
            Json(json!({
                "data":"AAAAIGZ0eXA=",
                "mime":"video/mp4"
            }))
        } else {
            Json(json!({
                "data":[{"b64_json":"iVBORw0KGgo="}],
                "mime_type":"image/png"
            }))
        }
    }

    #[tokio::test]
    async fn optional_generation_backends_write_bounded_provider_visible_files() {
        let requests = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let router = Router::new()
            .route("/generate", post(media_fixture))
            .with_state(requests.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let endpoint = || MediaEndpoint {
            url: format!("http://{address}/generate"),
            api_key: Some("fixture-secret".into()),
        };
        let root = std::env::temp_dir().join(format!("haarness-generate-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&root).unwrap();
        let client = reqwest::Client::new();
        let cancel = tokio_util::sync::CancellationToken::new();

        let image = generate_media_from_endpoint(
            GeneratedMediaKind::Image,
            &json!({"prompt":"Quiet red fox", "model":"image-fixture", "size":"1024x1024"}),
            &root,
            &client,
            &cancel,
            endpoint(),
        )
        .await
        .unwrap();
        let image_path = PathBuf::from(image.metadata["path"].as_str().unwrap());
        assert!(image_path.starts_with(&root));
        assert_eq!(
            image_path.extension().and_then(|value| value.to_str()),
            Some("png")
        );
        assert_eq!(std::fs::read(&image_path).unwrap(), b"\x89PNG\r\n\x1a\n");
        assert_eq!(image.metadata["attachments"][0], image.metadata["path"]);

        let video = generate_media_from_endpoint(
            GeneratedMediaKind::Video,
            &json!({"prompt":"Slow orbit", "model":"video-fixture", "aspectRatio":"16:9", "duration":4}),
            &root,
            &client,
            &cancel,
            endpoint(),
        )
        .await
        .unwrap();
        let video_path = PathBuf::from(video.metadata["path"].as_str().unwrap());
        assert_eq!(
            video_path.extension().and_then(|value| value.to_str()),
            Some("mp4")
        );
        assert_eq!(std::fs::read(&video_path).unwrap(), b"\0\0\0 ftyp");

        let recorded = requests.lock();
        assert_eq!(recorded.len(), 2);
        assert_eq!(recorded[0].1["output_format"], "png");
        assert_eq!(recorded[1].1["aspect_ratio"], "16:9");
        assert_eq!(recorded[1].1["duration"], 4);
        assert_eq!(
            recorded[0].0.get("authorization").unwrap(),
            "Bearer fixture-secret"
        );
        drop(recorded);

        server.abort();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn generated_media_rejects_mime_spoofing() {
        let error =
            validate_generated_media(GeneratedMediaKind::Image, "image/png", b"this is not a png")
                .unwrap_err();
        assert!(error.to_string().contains("do not match"));
        assert!(
            validate_generated_media(
                GeneratedMediaKind::Video,
                "video/webm",
                b"\x1a\x45\xdf\xa3fixture"
            )
            .is_ok()
        );
    }

    #[test]
    fn custom_media_backends_never_inherit_the_openai_key() {
        assert_eq!(
            select_media_api_key(false, None, Some("openai-secret".into())),
            None
        );
        assert_eq!(
            select_media_api_key(
                false,
                Some("dedicated-secret".into()),
                Some("openai-secret".into())
            )
            .as_deref(),
            Some("dedicated-secret")
        );
        assert_eq!(
            select_media_api_key(true, None, Some("openai-secret".into())).as_deref(),
            Some("openai-secret")
        );
    }

    #[tokio::test]
    async fn native_file_tools_format_refresh_diffs_report_diagnostics_and_query_lsp() {
        let workspace =
            std::env::temp_dir().join(format!("haarness-language-tools-{}", uuid::Uuid::now_v7()));
        tokio::fs::create_dir_all(&workspace).await.unwrap();
        let language = language_test_service(&workspace);
        let registry = NativeToolRegistry::new(workspace.clone()).with_language(language.clone());

        let write = registry.get("write").unwrap();
        let written = write
            .execute(
                json!({"path":"sample.mock", "content":"BADFMT BROKEN\n"}),
                tool_context(&workspace),
            )
            .await
            .unwrap();
        assert!(
            written.text.contains("Formatted sample.mock with mockfmt"),
            "{}",
            written.text
        );
        assert!(written.text.contains("mock syntax error"));
        assert_eq!(written.metadata["diffs"][0]["after"], "GOODFMT BROKEN\n");

        let read = registry.get("read").unwrap();
        let read = read
            .execute(json!({"path":"sample.mock"}), tool_context(&workspace))
            .await
            .unwrap();
        assert_eq!(read.text, "GOODFMT BROKEN");

        let edit = registry.get("edit").unwrap();
        let edited = edit
            .execute(
                json!({"path":"sample.mock", "old":"BROKEN", "new":"FIXED BADFMT"}),
                tool_context(&workspace),
            )
            .await
            .unwrap();
        assert_eq!(
            edited.metadata["diffs"][0]["after"],
            "GOODFMT FIXED GOODFMT\n"
        );

        let patch = registry.get("apply_patch").unwrap();
        let patched = patch
            .execute(
                json!({"input":"*** Begin Patch\n*** Update File: sample.mock\n@@\n-GOODFMT FIXED GOODFMT\n+BADFMT BROKEN\n*** End Patch"}),
                tool_context(&workspace),
            )
            .await
            .unwrap();
        assert_eq!(patched.metadata["diffs"][0]["after"], "GOODFMT BROKEN\n");
        assert!(patched.text.contains("mock syntax error"));

        let lsp = registry.get("lsp").unwrap();
        let result = lsp
            .execute(
                json!({"operation":"hover", "filePath":"sample.mock", "line":1, "character":1}),
                tool_context(&workspace),
            )
            .await
            .unwrap();
        assert_eq!(result.metadata["result"]["results"][0]["server"], "mock");
        assert!(result.text.contains("mock hover"));

        language.shutdown().await;
        tokio::fs::remove_dir_all(workspace).await.unwrap();
    }

    #[async_trait]
    impl ManagementRegistry for StubManagement {
        async fn execute(
            &self,
            resource: &str,
            arguments: Value,
            _context: ToolContext,
        ) -> CoreResult<ToolOutput> {
            Ok(ToolOutput {
                text: format!("{resource}:{}", arguments["action"]),
                metadata: json!({}),
            })
        }
    }

    #[test]
    fn cloud_tools_are_discoverable_validated_and_honor_read_parallelism() {
        let registry = NativeToolRegistry::new(PathBuf::from("/workspace"))
            .with_management(Arc::new(StubManagement));
        for (name, read, mutation) in [
            ("cloud_agent_manage", "models", "create"),
            ("cloud_workspace", "messages", "ask"),
        ] {
            let tool = registry.get(name).expect("Cloud tool registered");
            assert!(tool.parallel_safe(&json!({"action":read})));
            assert!(!tool.parallel_safe(&json!({"action":mutation})));
            let validator = jsonschema::validator_for(&tool.definition().input_schema).unwrap();
            assert!(validator.is_valid(&json!({"action":read})));
            assert!(!validator.is_valid(&json!({"action":read,"token":"untrusted"})));
            assert!(!validator.is_valid(&json!({"action":"invented"})));
            if name == "cloud_agent_manage" {
                assert!(validator.is_valid(&json!({"action":"create","name":"test","configuration":{"resourceClass":"performance-4cpu-8gb","diskGb":500}})));
                assert!(!validator.is_valid(&json!({"action":"create","name":"test","configuration":{"environment":{"KEY":"secret"}}})));
            } else {
                for action in ["create", "ask"] {
                    assert!(validator.is_valid(&json!({"action":action,"message":"freestyle","configuration":{"instructions":"Review the repository","model":"openai/gpt-5-nano"}})));
                    assert!(validator.is_valid(&json!({"action":action,"message":"use template","cloudAgentId":"00000000-0000-4000-8000-000000000001","configuration":{"instructions":"Override template defaults"}})));
                }
            }
        }
    }

    #[test]
    fn management_tools_expose_only_non_marketplace_actions() {
        let registry: Arc<dyn ManagementRegistry> = Arc::new(StubManagement);
        let expectations = [
            (
                ManagementKind::Skill,
                "skill_manage",
                vec!["create", "edit", "delete", "get", "list", "import"],
            ),
            (
                ManagementKind::Plugin,
                "plugin_manage",
                vec![
                    "create", "edit", "delete", "get", "list", "enable", "disable", "import",
                ],
            ),
            (
                ManagementKind::Mcp,
                "mcp_manage",
                vec![
                    "add", "edit", "remove", "get", "list", "auth", "logout", "enable", "disable",
                ],
            ),
            (
                ManagementKind::Agent,
                "agent_manage",
                vec!["create", "edit", "delete", "get", "list"],
            ),
            (
                ManagementKind::Command,
                "command_manage",
                vec!["create", "edit", "delete", "get", "list"],
            ),
            (ManagementKind::MemoryList, "memory_list", vec![]),
            (ManagementKind::MemoryRead, "memory_read", vec![]),
            (ManagementKind::MemorySearch, "memory_search", vec![]),
            (ManagementKind::MemorySave, "memory_save", vec![]),
            (ManagementKind::MemoryDelete, "memory_delete", vec![]),
            (ManagementKind::TaskAbort, "task_abort", vec!["abort"]),
            (
                ManagementKind::SessionManage,
                "session_manage",
                vec!["list", "search", "read", "digest"],
            ),
            (
                ManagementKind::SessionRename,
                "session_rename",
                vec!["rename"],
            ),
            (
                ManagementKind::SessionMessage,
                "session_message",
                vec!["send"],
            ),
            (ManagementKind::SessionWait, "session_wait", vec!["wait"]),
            (ManagementKind::AgentSwitch, "agent_switch", vec!["switch"]),
        ];
        for (kind, name, actions) in expectations {
            let tool = ManagementTool {
                kind,
                registry: registry.clone(),
            };
            let definition = tool.definition();
            assert_eq!(definition.name, name);
            if matches!(
                kind,
                ManagementKind::Skill
                    | ManagementKind::Plugin
                    | ManagementKind::Mcp
                    | ManagementKind::Agent
                    | ManagementKind::Command
                    | ManagementKind::SessionManage
            ) {
                assert_eq!(
                    definition.input_schema["properties"]["action"]["enum"],
                    json!(actions)
                );
            } else {
                assert!(
                    definition.input_schema["properties"]
                        .get("action")
                        .is_none()
                );
            }
            let encoded = definition.input_schema.to_string();
            for forbidden in [
                "install",
                "uninstall",
                "push",
                "publish",
                "versions",
                "activate",
                "restore",
                "marketplace",
                "dockerHostingEnabled",
            ] {
                assert!(
                    !encoded.contains(forbidden),
                    "{name} leaked {forbidden}: {encoded}"
                );
            }
            assert!(!tool.side_effectful_for(&json!({"action":"list"})));
            assert!(!tool.side_effectful_for(&json!({"action":"get"})));
            let mutation = actions.first().copied().unwrap_or("manage");
            if matches!(
                kind,
                ManagementKind::Skill
                    | ManagementKind::Plugin
                    | ManagementKind::Mcp
                    | ManagementKind::Agent
                    | ManagementKind::Command
            ) {
                assert!(tool.side_effectful_for(&json!({"action":mutation})));
            } else {
                assert!(!tool.side_effectful_for(&json!({"action":mutation})));
            }
        }
    }

    #[tokio::test]
    async fn schedule_tool_manages_disabled_native_jobs_without_a_server_round_trip() {
        let root =
            std::env::temp_dir().join(format!("haarness-schedule-tool-{}", uuid::Uuid::now_v7()));
        let workspace = root.join("workspace");
        tokio::fs::create_dir_all(&workspace).await.unwrap();
        let tool = ScheduleTool {
            workspace: workspace.clone(),
            scheduler: Scheduler::with_paths(
                haarness_scheduler::SchedulerPaths {
                    config: root.join("config"),
                    state: root.join("state"),
                    launchd: root.join("launchd"),
                    systemd: root.join("systemd"),
                    windows: root.join("windows"),
                },
                PathBuf::from("/opt/bin/haarness"),
                None,
                haarness_scheduler::Backend::Launchd,
                false,
            ),
            trust_project: true,
        };
        assert!(
            !tool.side_effectful(),
            "external scheduler state must not create workspace snapshots"
        );
        // Setting a schedule up, changing it, switching it on and starting a run are a person's to answer, or Yolo's.
        for action in ["create", "update", "enable", "run"] {
            let arguments = json!({"action": action});
            assert!(tool.explicit_approval(&arguments, "schedule"), "{action}");
            assert!(tool.yolo_answers(&arguments, "schedule"), "{action}");
        }
        for action in ["list", "history", "disable", "delete"] {
            assert!(
                !tool.explicit_approval(&json!({"action": action}), "schedule"),
                "{action}"
            );
        }
        let context = ToolContext {
            execution: haarness_core::ExecutionSettings::default(),
            thread_id: ThreadId::new(),
            turn_id: TurnId::new(),
            workspace: workspace.clone(),
            authorized_external_paths: Vec::new(),
            cancel: CancellationToken::new(),
            invoker: None,
        };
        let created = tool
            .execute(
                json!({
                    "action":"create",
                    "name":"daily",
                    "prompt":"summarize",
                    "enabled":false,
                    "trigger":{"type":"cron","expression":"0 8 * * *"}
                }),
                context.clone(),
            )
            .await
            .unwrap();
        assert_eq!(created.metadata["schedule"]["trustProject"], true);
        assert_eq!(created.metadata["schedule"]["enabled"], false);
        let listed = tool
            .execute(json!({"action":"list"}), context.clone())
            .await
            .unwrap();
        assert!(listed.text.contains("daily"), "{}", listed.text);
        let updated = tool
            .execute(
                json!({"action":"update","name":"daily","prompt":"summarize changes"}),
                context.clone(),
            )
            .await
            .unwrap();
        assert!(
            updated.text.contains("summarize changes"),
            "{}",
            updated.text
        );
        tool.execute(json!({"action":"delete","name":"daily"}), context.clone())
            .await
            .unwrap();
        assert!(tool.scheduler.list().unwrap().is_empty());
        // What the scheduler refuses says what to send instead.
        let refused = |arguments: Value| {
            let tool = &tool;
            let context = context.clone();
            async move {
                tool.execute(arguments, context)
                    .await
                    .unwrap_err()
                    .to_string()
            }
        };
        let words =
            refused(json!({"action":"create","request":"every weekday at 9am to run the tests"}))
                .await;
        assert!(
            words.contains("'every day at 8am to <prompt>'")
                && words.contains("{\"type\":\"cron\",\"expression\":\"0 9 * * 1-5\"}"),
            "{words}"
        );
        let words = refused(json!({"action":"create","request":"daily at 9am run tests"})).await;
        assert!(
            words.starts_with("tool error: The schedule request could not be read. Send request in one of these forms"),
            "{words}"
        );
        let words = refused(
            json!({"action":"create","request":"every day at 8am to x","model":"qwen3-coder"}),
        )
        .await;
        assert!(
            words.contains("or leave model out to use the default model"),
            "{words}"
        );
        let words = refused(json!({"action":"create","prompt":"x","trigger":{"type":"cron","expression":"0 0 9 * * *"}})).await;
        assert!(
            words.contains("minute, hour, day of month, month and day of week"),
            "{words}"
        );
        let words = refused(json!({"action":"create","prompt":"x","trigger":{"type":"once","at":"2030-01-01T09:00:00"}})).await;
        assert!(words.contains("an RFC3339 time with its offset"), "{words}");
        // A field the tool does not take is refused, not left out.
        assert_eq!(
            tool.without_unknown_fields(
                &json!({"action":"create","prompt":"x","cron":"0 9 * * *"})
            ),
            None
        );
        assert!(tool.scheduler.list().unwrap().is_empty());
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn a_schedule_made_in_a_chat_folder_runs_there() {
        let root =
            std::env::temp_dir().join(format!("haarness-schedule-folder-{}", uuid::Uuid::now_v7()));
        let workspace = root.join("home");
        let folder = workspace.join("2026-10-24/chat-ab12");
        tokio::fs::create_dir_all(&folder).await.unwrap();
        let tool = ScheduleTool {
            workspace: workspace.clone(),
            scheduler: Scheduler::with_paths(
                haarness_scheduler::SchedulerPaths {
                    config: root.join("config"),
                    state: root.join("state"),
                    launchd: root.join("launchd"),
                    systemd: root.join("systemd"),
                    windows: root.join("windows"),
                },
                PathBuf::from("/opt/bin/haarness"),
                None,
                haarness_scheduler::Backend::Launchd,
                false,
            ),
            trust_project: false,
        };
        let context = |workspace: &Path| ToolContext {
            execution: haarness_core::ExecutionSettings::default(),
            thread_id: ThreadId::new(),
            turn_id: TurnId::new(),
            workspace: workspace.to_path_buf(),
            authorized_external_paths: Vec::new(),
            cancel: CancellationToken::new(),
            invoker: None,
        };
        let create = |name: &str| {
            json!({
                "action": "create",
                "name": name,
                "prompt": "summarize",
                "enabled": false,
                "trigger": {"type": "cron", "expression": "0 8 * * *"}
            })
        };
        let canonical = haarness_core::paths::canonicalize(&folder).unwrap();
        let in_folder = tool
            .execute(create("from-chat"), context(&folder))
            .await
            .unwrap();
        assert_eq!(
            in_folder.metadata["schedule"]["directory"],
            canonical.display().to_string()
        );
        assert_eq!(
            in_folder.metadata["schedule"]["workspace"],
            haarness_core::paths::canonicalize(&workspace)
                .unwrap()
                .display()
                .to_string()
        );
        let in_project = tool
            .execute(create("from-project"), context(&workspace))
            .await
            .unwrap();
        assert!(in_project.metadata["schedule"].get("directory").is_none());
        // A chat folder schedules only into itself: any workspace is refused.
        for named in [root.join("home"), folder.clone()] {
            let mut named_create = create("elsewhere");
            named_create["workspace"] = json!(named.display().to_string());
            let refused = tool
                .execute(named_create, context(&folder))
                .await
                .unwrap_err();
            assert!(
                matches!(&refused, CoreError::Invalid(message) if message.contains("own folder")),
                "{refused}"
            );
        }
        // Another chat's folder neither sees nor touches it.
        let other = workspace.join("2026-10-24/chat-cd34");
        tokio::fs::create_dir_all(&other).await.unwrap();
        let listed = tool
            .execute(json!({"action": "list"}), context(&other))
            .await
            .unwrap();
        assert_eq!(listed.metadata["schedule"], json!([]), "{}", listed.text);
        for action in [
            json!({"action": "history", "name": "from-chat"}),
            json!({"action": "run", "name": "from-chat"}),
            json!({"action": "delete", "name": "from-chat"}),
            json!({"action": "enable", "name": "from-chat"}),
            json!({"action": "disable", "name": "from-chat"}),
            json!({"action": "update", "name": "from-chat", "prompt": "changed"}),
            json!({"action": "update", "name": "from-project", "prompt": "changed"}),
        ] {
            let refused = tool
                .execute(action.clone(), context(&other))
                .await
                .unwrap_err();
            assert!(
                refused.to_string().contains("schedule not found"),
                "{action}: {refused}"
            );
        }
        let mut moved = json!({"action": "update", "name": "from-chat", "prompt": "x"});
        moved["workspace"] = json!(workspace.display().to_string());
        assert!(tool.execute(moved, context(&folder)).await.is_err());
        // Its own chat sees and changes only its own.
        let own = tool
            .execute(json!({"action": "list"}), context(&folder))
            .await
            .unwrap();
        let names = own.metadata["schedule"]
            .as_array()
            .unwrap()
            .iter()
            .map(|schedule| schedule["name"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        assert_eq!(names, ["from-chat"]);
        let updated = tool
            .execute(
                json!({"action": "update", "name": "from-chat", "prompt": "summarize again"}),
                context(&folder),
            )
            .await
            .unwrap();
        assert_eq!(updated.metadata["schedule"]["prompt"], "summarize again");
        tool.execute(
            json!({"action": "disable", "name": "from-chat"}),
            context(&folder),
        )
        .await
        .unwrap();
        tool.execute(
            json!({"action": "history", "name": "from-chat"}),
            context(&folder),
        )
        .await
        .unwrap();
        // A chat without a folder of its own sees only schedules without one,
        // and can act on no chat's.
        let projects = tool
            .execute(json!({"action": "list"}), context(&workspace))
            .await
            .unwrap();
        let names = projects.metadata["schedule"]
            .as_array()
            .unwrap()
            .iter()
            .map(|schedule| schedule["name"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        assert_eq!(names, ["from-project"]);
        for action in [
            json!({"action": "history", "name": "from-chat"}),
            json!({"action": "run", "name": "from-chat"}),
            json!({"action": "delete", "name": "from-chat"}),
            json!({"action": "enable", "name": "from-chat"}),
            json!({"action": "disable", "name": "from-chat"}),
            json!({"action": "update", "name": "from-chat", "prompt": "changed"}),
        ] {
            let refused = tool
                .execute(action.clone(), context(&workspace))
                .await
                .unwrap_err();
            assert!(
                refused.to_string().contains("schedule not found"),
                "{action}: {refused}"
            );
        }
        tool.execute(
            json!({"action": "update", "name": "from-project", "prompt": "still mine"}),
            context(&workspace),
        )
        .await
        .unwrap();
        tool.execute(
            json!({"action": "delete", "name": "from-chat"}),
            context(&folder),
        )
        .await
        .unwrap();
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[test]
    fn workflow_tool_rejects_fabricated_wrong_typed_options() {
        for (input, expected) in [
            (json!({"action": 1}), "action"),
            (json!({"action":"read", "name": false}), "name"),
            (json!({"action":"start", "model": false}), "model"),
            (json!({"action":"wait", "timeout": 0}), "timeout"),
            (
                json!({"action":"start", "timeout": 5_000}),
                "executionTimeout",
            ),
            (
                json!({"action":"wait", "executionTimeout": 5_000}),
                "only valid",
            ),
            (json!({"action":"create", "overwrite":"yes"}), "overwrite"),
        ] {
            let error = validate_workflow_tool_input(input.as_object().unwrap()).unwrap_err();
            assert!(error.to_string().contains(expected), "{error}");
        }
    }

    #[test]
    fn workflow_model_summary_omits_source_and_agent_transcript_payloads() {
        let run: WorkflowRun = serde_json::from_value(json!({
            "id": WorkflowId::new(),
            "threadId": ThreadId::new(),
            "directory": "/private/workspace",
            "workflowName": "audit",
            "sourceHash": "secret-source-hash",
            "status": "running",
            "logs": [{
                "sequence": 1,
                "time": "2026-08-24T00:00:00Z",
                "message": "started",
                "source": "platform"
            }],
            "agents": [{
                "id": "agent-1",
                "label": "inspect auth",
                "status": "running",
                "threadId": ThreadId::new(),
                "output": "large child transcript that must not be repeated",
                "startedAt": "2026-08-24T00:00:00Z"
            }],
            "definition": {
                "name": "audit",
                "invocation": "audit",
                "dialect": "claude-portable",
                "meta": {"name": "audit"},
                "source": "return await agent('inspect')"
            },
            "time": {
                "created": "2026-08-24T00:00:00Z",
                "updated": "2026-08-24T00:00:01Z",
                "started": "2026-08-24T00:00:00Z"
            }
        }))
        .expect("workflow fixture");
        let summary = workflow_run_summary(&run);
        let text = serde_json::to_string(&summary).expect("summary serializes");
        assert_eq!(summary["runID"], json!(run.id));
        assert_eq!(summary["agentCounts"]["running"], 1);
        assert!(!text.contains("secret-source-hash"), "{text}");
        assert!(!text.contains("private/workspace"), "{text}");
        assert!(!text.contains("large child transcript"), "{text}");
        assert!(!text.contains("return await agent"), "{text}");
    }

    /// The launching chat's `wait` that takes a workflow's result says so:
    /// that chat gets no message of the run's end. A wait on a run whose
    /// result was already sent to the chat, or from another chat, takes
    /// nothing.
    #[tokio::test]
    async fn a_workflow_wait_says_when_it_took_the_result() {
        let executor = WorkflowExecutor::new(ExecutorConfig::default());
        if !executor.capability().executable {
            eprintln!("skipping a workflow fixture: Bun is unavailable");
            return;
        }
        let workspace =
            std::env::temp_dir().join(format!("haarness-workflow-wait-{}", uuid::Uuid::now_v7()));
        tokio::fs::create_dir_all(&workspace).await.unwrap();
        let store = Arc::new(haarness_store::SqliteStore::in_memory().unwrap());
        let events = haarness_core::EventBus::new(32);
        let runtime = Arc::new(haarness_core::AgentRuntime::new(
            store.clone(),
            Arc::new(haarness_core::StaticProviderRegistry::new(Vec::new())),
            Arc::new(haarness_core::EmptyToolRegistry),
            events.clone(),
        ));
        let host = crate::WorkflowRuntimeAdapter::new();
        host.attach(&runtime);
        let tool = &WorkflowTool {
            coordinator: Arc::new(WorkflowCoordinator::new(
                store,
                Arc::new(WorkflowCatalog::for_workspace(&workspace)),
                executor,
                host,
                events,
                workspace.clone(),
                true,
            )),
        };
        let chat = runtime
            .create_thread(haarness_protocol::CreateThreadRequest::default())
            .await
            .unwrap()
            .id;
        let mut launcher = tool_context(&workspace);
        launcher.thread_id = chat;
        let context = &launcher;
        let source = "import { workflow } from \"@haarness-ai/plugin\"\nexport default workflow({\n  name: \"brief\",\n  async run() {\n    await new Promise((done) => setTimeout(done, 300))\n    return \"done\"\n  },\n})\n";
        let start = || async move {
            tool.execute(
                json!({"action": "start", "source": source}),
                context.clone(),
            )
            .await
            .unwrap()
            .metadata["runID"]
                .clone()
        };
        let wait = |run: Value, context: ToolContext| async move {
            tool.execute(json!({"action": "wait", "runID": run}), context)
                .await
                .unwrap()
                .metadata
        };

        let first = start().await;
        let waited = wait(first.clone(), context.clone()).await;
        let id = |run: &Value| WorkflowId(uuid::Uuid::parse_str(run.as_str().unwrap()).unwrap());
        assert_eq!(
            waited["workflowStatus"],
            "completed",
            "{:?}",
            tool.coordinator.get(id(&first), None).await.unwrap().error
        );
        assert_eq!(waited["handedOver"], true);

        let elsewhere = wait(start().await, tool_context(&workspace)).await;
        assert_eq!(elsewhere["workflowStatus"], "completed");
        assert!(elsewhere.get("handedOver").is_none(), "{elsewhere}");

        let run = start().await;
        let id = id(&run);
        while tool.coordinator.pending_deliveries(chat) > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(
            tool.coordinator.get(id, None).await.unwrap().status,
            WorkflowRunStatus::Completed
        );
        let late = wait(run, context.clone()).await;
        assert!(late.get("handedOver").is_none(), "{late}");
        let _ = tokio::fs::remove_dir_all(workspace).await;
    }

    #[tokio::test]
    async fn workflow_create_is_slug_confined_and_never_overwrites() {
        let workspace =
            std::env::temp_dir().join(format!("haarness-workflow-{}", uuid::Uuid::now_v7()));
        tokio::fs::create_dir_all(&workspace).await.unwrap();
        let catalog = WorkflowCatalog::for_workspace(&workspace);
        let source = r#"
export default workflow({
  name: "audit",
  async run(_args, ctx) { ctx.log("ok") },
})
"#;
        let created = create_workflow_file(&workspace, &catalog, "safe-audit", source)
            .await
            .unwrap();
        let path = PathBuf::from(created["path"].as_str().unwrap());
        assert_eq!(
            path,
            haarness_core::paths::canonicalize(&workspace)
                .unwrap()
                .join(".haarness/workflows/safe-audit.ts")
        );
        assert_eq!(tokio::fs::read_to_string(&path).await.unwrap(), source);

        let changed = source.replace("ctx.log(\"ok\")", "ctx.log(\"changed\")");
        let duplicate = create_workflow_file(&workspace, &catalog, "safe-audit", &changed)
            .await
            .unwrap_err();
        assert!(matches!(duplicate, CoreError::Conflict(_)));
        assert_eq!(tokio::fs::read_to_string(&path).await.unwrap(), source);

        for unsafe_name in ["../escape", "nested/name", ".hidden", "Uppercase"] {
            let error = create_workflow_file(&workspace, &catalog, unsafe_name, source)
                .await
                .unwrap_err();
            assert!(
                matches!(error, CoreError::Invalid(_)),
                "{unsafe_name}: {error}"
            );
        }
        assert!(!workspace.parent().unwrap().join("escape.ts").exists());
        tokio::fs::remove_dir_all(workspace).await.unwrap();
    }

    #[tokio::test]
    async fn bash_workdir_is_workspace_confined_and_reports_exit_metadata() {
        let workspace =
            std::env::temp_dir().join(format!("haarness-bash-cwd-{}", uuid::Uuid::now_v7()));
        tokio::fs::create_dir_all(workspace.join("nested"))
            .await
            .unwrap();
        let registry = NativeToolRegistry::new(workspace.clone());
        let context = ToolContext {
            execution: haarness_core::ExecutionSettings::default(),
            thread_id: ThreadId::new(),
            turn_id: TurnId::new(),
            workspace: workspace.clone(),
            authorized_external_paths: Vec::new(),
            cancel: CancellationToken::new(),
            invoker: None,
        };
        let result = registry
            .get("bash")
            .unwrap()
            .execute(
                // cmd.exe, Windows' shell without Git, prints the folder with `cd`.
                json!({
                    "command": if haarness_core::agent_shell::current().posix() { "pwd; exit 7" } else { "cd & exit 7" },
                    "timeout": 10_000,
                    "workdir": "nested"
                }),
                context.clone(),
            )
            .await
            .unwrap();
        assert_eq!(result.metadata["exit"], 7);
        assert!(result.text.contains("nested"), "{}", result.text);
        let escaped = registry
            .get("bash")
            .unwrap()
            .execute(json!({"command":"pwd", "workdir":"../"}), context)
            .await;
        assert!(matches!(escaped, Err(CoreError::PermissionDenied(_))));
        tokio::fs::remove_dir_all(workspace).await.unwrap();
    }

    /// What a chat's commands and file writes make outside the project is
    /// noted for the chat at its root, so Auto lets it clean that up.
    #[cfg(unix)]
    #[tokio::test]
    async fn what_a_chat_makes_outside_the_project_is_its_own() {
        use haarness_core::made_paths::holds;
        let root =
            std::env::temp_dir().join(format!("haarness-made-tool-{}", uuid::Uuid::now_v7()));
        let workspace = root.join("project");
        tokio::fs::create_dir_all(&workspace).await.unwrap();
        let real = haarness_core::paths::canonicalize(&root).unwrap();
        let registry = NativeToolRegistry::new(workspace.clone());
        let chat = ThreadId::new();
        let context = ToolContext {
            execution: haarness_core::ExecutionSettings {
                root_thread: Some(chat),
                ..Default::default()
            },
            thread_id: ThreadId::new(),
            turn_id: TurnId::new(),
            workspace: workspace.clone(),
            authorized_external_paths: vec![real.join("w/notes.md")],
            cancel: CancellationToken::new(),
            invoker: None,
        };
        let bash = |command: String, context: ToolContext| {
            let tool = registry.get("bash").unwrap();
            async move {
                tool.execute(json!({ "command": command, "timeout": 10_000 }), context)
                    .await
                    .unwrap()
            }
        };
        let x = real.join("x");
        bash(
            format!("mkdir {x} && touch {x}/a", x = x.display()),
            context.clone(),
        )
        .await;
        assert!(holds(chat, &x));
        assert!(holds(chat, &x.join("a")));
        assert!(!holds(ThreadId::new(), &x));
        assert!(!holds(chat, &real));
        // A file `write` makes there, with the folder it makes for it.
        registry
            .get("write")
            .unwrap()
            .execute(
                json!({ "path": real.join("w/notes.md"), "content": "x" }),
                context.clone(),
            )
            .await
            .unwrap();
        assert!(holds(chat, &real.join("w")));
        // A person's own command is not the chat's.
        let mut person = context.clone();
        person.execution.person_shell = true;
        bash(format!("mkdir {}/p", real.display()), person).await;
        assert!(!holds(chat, &real.join("p")));
        // Taken away by the chat, it is forgotten.
        bash(format!("rm -rf {}", x.display()), context).await;
        assert!(!holds(chat, &x));
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    /// A subagent's `task` text is the chat's without its advice on the
    /// background: a sentence edited or added in one must be in the other.
    #[test]
    fn a_subagent_s_task_text_keeps_the_chat_s_sentences_but_the_background_ones() {
        let sentences = |text: &str| -> Vec<String> {
            text.split(". ")
                .map(|sentence| {
                    let sentence = sentence.trim().trim_end_matches('.');
                    let sentence = sentence.strip_prefix("Usage rules: ").unwrap_or(sentence);
                    // A rule's number is its place in its own list.
                    match sentence.split_once(") ") {
                        Some((number, rest))
                            if number.starts_with('(')
                                && number[1..].chars().all(|c| c.is_ascii_digit()) =>
                        {
                            rest.to_owned()
                        }
                        _ => sentence.to_owned(),
                    }
                })
                .filter(|sentence| !sentence.is_empty())
                .collect()
        };
        let chat = sentences(TASK_DESCRIPTION);
        let subagent = sentences(haarness_core::SUBAGENT_TASK_DESCRIPTION);
        // Its own: the call waits, and a continuation joins a running child.
        let own = [
            "The call waits for the child's result",
            "Reusing one task_id never creates separate agents: pass it only to continue that exact child session; when it is still running, the new prompt joins it",
        ];
        for sentence in &subagent {
            assert!(
                own.contains(&sentence.as_str()) || chat.contains(sentence),
                "{sentence}"
            );
        }
        for sentence in chat.iter().filter(|sentence| !subagent.contains(sentence)) {
            let lower = sentence.to_lowercase();
            assert!(
                lower.contains("background")
                    || lower.contains("foreground")
                    || sentence
                        == "Do not sleep, poll, or claim the dependent work is complete before delivery",
                "{sentence}"
            );
        }
    }

    #[test]
    fn exposes_all_core_tool_names() {
        let registry = NativeToolRegistry::new(std::env::current_dir().unwrap());
        let names = registry
            .list()
            .into_iter()
            .map(|tool| tool.name)
            .collect::<Vec<_>>();
        for expected in [
            "read",
            "list",
            "glob",
            "grep",
            "write",
            "edit",
            "apply_patch",
            "bash",
            "webfetch",
            "question",
            "todo",
            "todowrite",
            "todoread",
            "skill",
            "task",
            "get_goal",
            "update_goal",
            "propose_goal_criteria",
        ] {
            assert!(names.contains(&expected.to_owned()));
        }
    }

    #[test]
    fn bash_definition_uses_the_haarness_timeout_contract() {
        let registry = NativeToolRegistry::new(std::env::current_dir().unwrap());
        let bash = registry.get("bash").unwrap().definition();
        let properties = bash.input_schema["properties"].as_object().unwrap();
        assert!(properties.contains_key("timeout"));
        assert!(!properties.contains_key("timeout_ms"));
        assert!(bash.description.contains("normally 120000"));
        assert_eq!(properties["timeout"]["minimum"], 0);
        assert!(properties["timeout"].get("maximum").is_none());
    }

    #[test]
    fn question_definition_advertises_free_form_answers_by_default() {
        let registry = NativeToolRegistry::new(std::env::current_dir().unwrap());
        let question = registry.get("question").unwrap().definition();
        assert_eq!(
            question.input_schema["properties"]["custom"]["default"],
            true
        );
        assert!(question.description.contains("enabled by default"));
    }

    #[test]
    fn shared_tool_definitions_explain_haarness_style_selection_and_safety_rules() {
        let registry = NativeToolRegistry::new(std::env::current_dir().unwrap());
        let definition = |name: &str| registry.get(name).unwrap().definition();

        let read = definition("read");
        assert!(read.description.contains("already know its path"));
        assert!(read.description.contains("Use grep"));
        assert_eq!(
            read.input_schema["properties"]["offset"]["description"],
            "Zero-based line offset. Defaults to 0."
        );

        let list = definition("list");
        assert!(list.description.contains("not recursive"));
        assert!(list.description.contains("Use glob"));

        let glob = definition("glob");
        assert!(glob.description.contains("filename discovery"));
        assert!(glob.description.contains("reserve task"));
        assert!(
            glob.input_schema["properties"]["path"]["description"]
                .as_str()
                .unwrap()
                .contains("Omit")
        );

        let grep = definition("grep");
        assert!(grep.description.contains("standard ignore files"));
        assert!(grep.description.contains("match counts"));
        assert!(grep.description.contains("reserve task"));

        let write = definition("write");
        assert!(write.description.contains("Read an existing file first"));
        assert!(write.description.contains("Prefer edit or multiedit"));
        assert!(write.description.contains("unrelated user changes"));

        let edit = definition("edit");
        assert!(edit.description.contains("exactly one occurrence"));
        assert!(edit.description.contains("enough surrounding context"));
        assert!(edit.description.contains("Use multiedit"));
        // Not every model is offered apply_patch, so no other tool sends it there.
        for tool in ["write", "edit", "bash"] {
            assert!(
                !definition(tool).description.contains("apply_patch"),
                "{tool}"
            );
        }

        let patch = definition("apply_patch");
        assert!(patch.description.contains("explicit *** Add File"));
        assert!(patch.description.contains("Prefix every line"));
        assert!(patch.description.contains("unique locator"));

        let bash = definition("bash");
        assert!(bash.description.contains("Do not use it for ordinary file"));
        assert!(bash.description.contains("Use workdir instead"));
        assert!(bash.description.contains("set 0 for no deadline"));
        assert!(bash.description.contains("commits or push"));

        let webfetch = definition("webfetch");
        assert!(webfetch.description.contains("read-only"));
        assert!(webfetch.description.contains("targeted connected tool"));
        assert_eq!(
            webfetch.input_schema["properties"]["format"]["default"],
            "markdown"
        );

        let question = definition("question");
        assert!(question.description.contains("one blocking question"));
        assert!(question.description.contains("(Recommended)"));
        assert!(question.description.contains("safe, scoped assumption"));

        let todo = definition("todo");
        assert!(todo.description.contains("Legacy alias of todowrite"));
        let todowrite = definition("todowrite");
        assert!(todowrite.description.contains("non-trivial multi-step"));
        assert!(todowrite.description.contains("at most one in_progress"));
        let todoread = definition("todoread");
        assert!(
            todoread
                .description
                .contains("resuming prior multi-step work")
        );

        let skill = definition("skill");
        assert!(skill.description.contains("task clearly matches"));
        assert!(skill.description.contains("Do not invent a name"));

        let get_goal = definition("get_goal");
        assert!(get_goal.description.contains("before deciding"));
        let criteria = definition("propose_goal_criteria");
        assert!(criteria.description.contains("before substantive work"));
        assert!(criteria.description.contains("without compound and/or"));
    }

    #[test]
    fn task_definition_tells_models_to_omit_new_child_ids() {
        let registry = NativeToolRegistry::new(std::env::current_dir().unwrap());
        let task = registry.get("task").unwrap().definition();
        let task_id = &task.input_schema["properties"]["task_id"];
        assert_eq!(task_id["minLength"], 1);
        assert!(task_id["description"].as_str().unwrap().contains("Omit"));
        assert!(
            task.input_schema["required"]
                .as_array()
                .unwrap()
                .iter()
                .all(|field| field != "task_id")
        );
    }

    #[test]
    fn task_definition_makes_foreground_the_dependency_based_default() {
        let registry = NativeToolRegistry::new(std::env::current_dir().unwrap());
        let task = registry.get("task").unwrap().definition();
        let background = &task.input_schema["properties"]["background"];
        let description = background["description"].as_str().unwrap();

        assert_eq!(background["default"], false);
        assert!(
            task.description
                .contains("based on dependency, not task size")
        );
        assert!(task.description.contains("Foreground is the default"));
        assert!(description.contains("Defaults to false"));
        assert!(description.contains("non-overlapping"));
        assert!(description.contains("immediate next step"));
        assert!(description.contains("final report"));
        assert!(
            task.description
                .contains("already start concurrently, including foreground tasks")
        );
        assert!(task.description.contains("For a broad audit"));
        assert!(task.description.contains("mutually exclusive"));
        assert!(task.description.contains("auditing a sibling's scope"));
        assert!(task.description.contains("Do not launch background audits"));
        assert!(task.description.contains("synthesize directly"));
        assert!(
            task.description
                .contains("do not re-read every delegated file")
        );
        assert!(task.description.contains("Cross-cutting tests"));
        assert!(description.contains("already run concurrently with background=false"));
        assert!(description.contains("different files and topics"));
        assert!(description.contains("launch distinct foreground task calls together"));
        assert!(description.contains("Do not routinely re-read delegated files"));
        assert!(
            task.input_schema["properties"]["prompt"]["description"]
                .as_str()
                .unwrap()
                .contains("exclusive file/topic boundary")
        );
    }

    #[test]
    fn update_goal_definition_requires_completion_question_conditionally() {
        let registry = NativeToolRegistry::new(std::env::current_dir().unwrap());
        let update = registry.get("update_goal").unwrap().definition();
        assert!(
            update
                .description
                .contains("Completion requires next_step_question")
        );
        assert!(
            update.input_schema["properties"]["next_step_question"]["description"]
                .as_str()
                .unwrap()
                .contains("must offer Edit, New, Clear, and Dismiss")
        );
        assert!(
            update.input_schema["properties"]["status"]["description"]
                .as_str()
                .unwrap()
                .contains("Completing requires next_step_question")
        );
        assert_eq!(
            update.input_schema["properties"]["next_step_question"]["properties"]["edit"]["properties"]
                ["label"]["minLength"],
            1
        );
        assert_eq!(
            update.input_schema["required"],
            json!(["status"]),
            "blocked updates must not require a completion prompt"
        );
    }

    #[tokio::test]
    async fn skill_tool_loads_skill_md_body() {
        let workspace =
            std::env::temp_dir().join(format!("haarness-skill-{}", uuid::Uuid::now_v7()));
        let skills_root = workspace.join("skills-root");
        tokio::fs::create_dir_all(skills_root.join("demo"))
            .await
            .unwrap();
        tokio::fs::write(
            skills_root.join("demo/SKILL.md"),
            "---\ndescription: Demo skill\n---\nDo the demo thing.\n",
        )
        .await
        .unwrap();
        let registry = crate::FilesystemSkillRegistry::new(vec![(skills_root, true)]);
        let infos = registry.discover().await.unwrap();
        let tools = NativeToolRegistry::with_extras(
            workspace.clone(),
            None,
            Some(Arc::new(registry)),
            infos,
        );
        let skill = tools.get("skill").unwrap();
        assert!(
            skill.definition().description.contains("demo"),
            "catalog should name discovered skills: {}",
            skill.definition().description
        );
        let context = ToolContext {
            execution: haarness_core::ExecutionSettings::default(),
            thread_id: ThreadId::new(),
            turn_id: TurnId::new(),
            workspace: workspace.clone(),
            authorized_external_paths: Vec::new(),
            cancel: CancellationToken::new(),
            invoker: None,
        };
        let loaded = skill
            .execute(json!({"name":"demo"}), context.clone())
            .await
            .unwrap();
        assert!(loaded.text.contains("Do the demo thing."));

        let missing = skill.execute(json!({"name":"absent"}), context).await;
        assert!(missing.is_err());
        tokio::fs::remove_dir_all(workspace).await.unwrap();
    }

    /// Today's wording while the list is short; past the budget every
    /// skill the model may load is still named, the person-only ones never.
    #[test]
    fn the_skill_tool_lists_every_skill_it_can_load_within_a_budget() {
        let info = |name: &str, description: &str, manual: bool| SkillInfo {
            execution: haarness_protocol::DefinitionExecution {
                disable_model_invocation: manual,
                ..Default::default()
            },
            name: name.into(),
            description: description.into(),
            path: format!("/skills/{name}/SKILL.md"),
            trusted: true,
            loaded: false,
        };
        let description = |infos: Vec<SkillInfo>| {
            NativeToolRegistry::with_extras(std::env::temp_dir(), None, None, infos)
                .get("skill")
                .unwrap()
                .definition()
                .description
        };
        assert_eq!(description(Vec::new()), SKILL_DESCRIPTION);
        assert_eq!(
            description(vec![info("deploy", "Ship it", true)]),
            format!("{SKILL_DESCRIPTION} Available skills:")
        );
        assert_eq!(
            description(vec![
                info("deploy", "Ship it", true),
                info("review", "Review a change", false),
                info("tidy", "Tidy imports", false),
            ]),
            format!(
                "{SKILL_DESCRIPTION} Available skills: review (Review a change). tidy (Tidy imports)."
            )
        );

        let long = "Walks through the fixture procedure step by step. ".repeat(12);
        let mut infos = (0..80)
            .map(|index| info(&format!("skill-{index:02}"), &long, false))
            .collect::<Vec<_>>();
        infos.push(info("zz-manual", "Only a person starts this", true));
        let text = description(infos);
        let list = text.strip_prefix(SKILL_DESCRIPTION).unwrap();
        assert!(
            list.len() <= haarness_core::SKILL_LIST_BUDGET,
            "{}",
            list.len()
        );
        for index in 0..80 {
            assert!(list.contains(&format!("skill-{index:02}")), "{index}");
        }
        assert!(!list.contains("zz-manual"));
        assert!(list.contains(" More skills: "), "{list}");
    }

    /// A name that is no skill is answered with the names it could be,
    /// those sharing a word with it first, within a bound.
    #[tokio::test]
    async fn a_skill_name_that_is_no_skill_is_answered_with_the_names() {
        let workspace =
            std::env::temp_dir().join(format!("haarness-skill-names-{}", uuid::Uuid::now_v7()));
        let root = workspace.join("skills-root");
        let mut names = (0..300)
            .map(|index| format!("helper-{index:03}"))
            .collect::<Vec<_>>();
        names.push("release-check".into());
        for name in &names {
            tokio::fs::create_dir_all(root.join(name)).await.unwrap();
            tokio::fs::write(
                root.join(format!("{name}/SKILL.md")),
                format!("---\ndescription: {name}\n---\nBody\n"),
            )
            .await
            .unwrap();
        }
        tokio::fs::create_dir_all(root.join("manual"))
            .await
            .unwrap();
        tokio::fs::write(
            root.join("manual/SKILL.md"),
            "---\ndescription: Manual\ndisable-model-invocation: true\n---\nBody\n",
        )
        .await
        .unwrap();
        let registry = crate::FilesystemSkillRegistry::new(vec![(root, true)]);
        let infos = registry.discover().await.unwrap();
        let tools = NativeToolRegistry::with_extras(
            workspace.clone(),
            None,
            Some(Arc::new(registry)),
            infos,
        );
        let context = ToolContext {
            execution: haarness_core::ExecutionSettings::default(),
            thread_id: ThreadId::new(),
            turn_id: TurnId::new(),
            workspace: workspace.clone(),
            authorized_external_paths: Vec::new(),
            cancel: CancellationToken::new(),
            invoker: None,
        };
        let error = tools
            .get("skill")
            .unwrap()
            .execute(json!({"name":"release-checklist"}), context)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.starts_with(
                "not found: skill release-checklist. Call the skill tool with one of these exact names: release-check, helper-000, helper-001,"
            ),
            "{error}"
        );
        assert!(error.len() < UNKNOWN_SKILL_NAMES + 200, "{}", error.len());
        assert!(error.ends_with(" more."), "{error}");
        assert!(!error.contains("manual"), "{error}");
        assert!(!error.contains("load_tool"), "{error}");

        let empty = unknown_skill("anything", &[]).to_string();
        assert_eq!(
            empty,
            "not found: skill anything. There are no skills to load."
        );
        tokio::fs::remove_dir_all(workspace).await.unwrap();
    }

    #[tokio::test]
    async fn skill_tool_refuses_untrusted_project_skills() {
        let workspace =
            std::env::temp_dir().join(format!("haarness-skill-untrusted-{}", uuid::Uuid::now_v7()));
        let skills_root = workspace.join(".haarness/skills");
        tokio::fs::create_dir_all(skills_root.join("secret"))
            .await
            .unwrap();
        tokio::fs::write(
            skills_root.join("secret/SKILL.md"),
            "---\ndescription: Untrusted\n---\nBody\n",
        )
        .await
        .unwrap();
        let registry = crate::FilesystemSkillRegistry::new(vec![(skills_root, false)]);
        let infos = registry.discover().await.unwrap();
        let tools = NativeToolRegistry::with_extras(
            workspace.clone(),
            None,
            Some(Arc::new(registry)),
            infos,
        );
        let context = ToolContext {
            execution: haarness_core::ExecutionSettings::default(),
            thread_id: ThreadId::new(),
            turn_id: TurnId::new(),
            workspace: workspace.clone(),
            authorized_external_paths: Vec::new(),
            cancel: CancellationToken::new(),
            invoker: None,
        };
        let refused = tools
            .get("skill")
            .unwrap()
            .execute(json!({"name":"secret"}), context)
            .await;
        assert!(matches!(refused, Err(CoreError::PermissionDenied(_))));
        tokio::fs::remove_dir_all(workspace).await.unwrap();
    }

    #[tokio::test]
    async fn apply_patch_refuses_a_move_onto_the_same_file() {
        let workspace =
            std::env::temp_dir().join(format!("haarness-patch-self-{}", uuid::Uuid::now_v7()));
        tokio::fs::create_dir_all(&workspace).await.unwrap();
        tokio::fs::write(workspace.join("notes.txt"), "one\n")
            .await
            .unwrap();
        tokio::fs::write(workspace.join("first.txt"), "first\n")
            .await
            .unwrap();
        let registry = NativeToolRegistry::new(workspace.clone());
        let run = |input: String| {
            let registry = &registry;
            let context = tool_context(&workspace);
            async move {
                registry
                    .get("apply_patch")
                    .unwrap()
                    .execute(json!({ "input": input }), context)
                    .await
            }
        };
        let mut targets = vec!["notes.txt".to_owned(), "./notes.txt".to_owned()];
        // On a case-insensitive disk another case is the same file too.
        if workspace.join("NOTES.TXT").exists() {
            targets.push("NOTES.TXT".to_owned());
        }
        for target in targets {
            let input = format!(
                "*** Begin Patch\n*** Update File: first.txt\n@@\n-first\n+changed\n\
                 *** Update File: notes.txt\n*** Move to: {target}\n@@\n-one\n+two\n*** End Patch\n"
            );
            let error = run(input).await.unwrap_err().to_string();
            assert!(error.contains("names the same file"), "{target}: {error}");
            assert_eq!(
                std::fs::read_to_string(workspace.join("notes.txt")).unwrap(),
                "one\n"
            );
            // Refused before anything was written.
            assert_eq!(
                std::fs::read_to_string(workspace.join("first.txt")).unwrap(),
                "first\n"
            );
        }
        // A file the same patch added, moved onto itself.
        let error = run(
            "*** Begin Patch\n*** Add File: added.txt\n+a\n*** Update File: added.txt\n*** Move to: ./added.txt\n@@\n-a\n+b\n*** End Patch\n"
                .to_owned(),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(error.contains("names the same file"), "{error}");
        // Refused before the file it adds was written.
        assert!(!workspace.join("added.txt").exists());
        tokio::fs::remove_dir_all(workspace).await.unwrap();
    }

    #[tokio::test]
    async fn apply_patch_plans_every_operation_before_it_writes() {
        let workspace =
            std::env::temp_dir().join(format!("haarness-patch-plan-{}", uuid::Uuid::now_v7()));
        tokio::fs::create_dir_all(&workspace).await.unwrap();
        std::fs::write(workspace.join("first.txt"), "one\n").unwrap();
        std::fs::write(workspace.join("second.txt"), "two\n").unwrap();
        std::fs::write(workspace.join("blocker"), "a file\n").unwrap();
        std::fs::write(workspace.join("windows.txt"), "a\r\nb\r\nc\r\n").unwrap();
        let registry = NativeToolRegistry::new(workspace.clone());
        let run = |input: &str| {
            let registry = &registry;
            let context = tool_context(&workspace);
            let input = input.to_owned();
            async move {
                registry
                    .get("apply_patch")
                    .unwrap()
                    .execute(json!({ "input": input }), context)
                    .await
            }
        };

        // A later hunk that does not match leaves the earlier file as it was.
        let error = run(concat!(
            "*** Begin Patch\n*** Update File: first.txt\n@@\n-one\n+ONE\n",
            "*** Update File: second.txt\n@@\n-absent\n+x\n*** End Patch\n"
        ))
        .await
        .unwrap_err()
        .to_string();
        assert!(
            error.contains(
                "second.txt: hunk context not found: \"absent\"; the file's lines differ"
            ) && error.ends_with("; no file was changed"),
            "{error}"
        );
        assert_eq!(
            std::fs::read_to_string(workspace.join("first.txt")).unwrap(),
            "one\n"
        );

        // A write that fails partway says what it already applied.
        let error = run(concat!(
            "*** Begin Patch\n*** Add File: added.txt\n+a\n",
            "*** Add File: blocker/inner.txt\n+b\n*** End Patch\n"
        ))
        .await
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("could not write blocker/inner.txt"),
            "{error}"
        );
        assert!(
            error.ends_with("; already applied: added added.txt"),
            "{error}"
        );
        assert_eq!(
            std::fs::read_to_string(workspace.join("added.txt")).unwrap(),
            "a\n"
        );

        // Operations read a file as the earlier ones leave it.
        let output = run(concat!(
            "*** Begin Patch\n*** Add File: made.txt\n+one\n",
            "*** Update File: made.txt\n@@\n-one\n+two\n",
            "*** Delete File: first.txt\n*** Add File: first.txt\n+fresh\n",
            "*** Update File: windows.txt\n@@\n a\n-b\n+B\n+added\n*** End Patch\n"
        ))
        .await
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(workspace.join("made.txt")).unwrap(),
            "two\n"
        );
        assert_eq!(
            std::fs::read_to_string(workspace.join("first.txt")).unwrap(),
            "fresh\n"
        );
        // A CRLF file stays CRLF.
        assert_eq!(
            std::fs::read_to_string(workspace.join("windows.txt")).unwrap(),
            "a\r\nB\r\nadded\r\nc\r\n"
        );
        let diffs: Vec<FileDiff> =
            serde_json::from_value(output.metadata["diffs"].clone()).unwrap();
        let shown = diffs
            .iter()
            .map(|diff| (diff.file.as_str(), diff.status, diff.before.as_deref()))
            .collect::<Vec<_>>();
        assert_eq!(
            shown[..4],
            [
                ("made.txt", FileDiffStatus::Added, None),
                ("made.txt", FileDiffStatus::Modified, Some("one\n")),
                ("first.txt", FileDiffStatus::Deleted, Some("one\n")),
                ("first.txt", FileDiffStatus::Added, None),
            ]
        );
        let error = run(concat!(
            "*** Begin Patch\n*** Delete File: made.txt\n",
            "*** Update File: made.txt\n@@\n-two\n+three\n*** End Patch\n"
        ))
        .await
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("made.txt: an earlier operation removes it; no file was changed"),
            "{error}"
        );
        assert!(workspace.join("made.txt").exists());
        tokio::fs::remove_dir_all(workspace).await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn apply_patch_deletes_and_moves_a_link_itself_not_the_file_it_leads_to() {
        use std::os::unix::fs::symlink;
        let root =
            std::env::temp_dir().join(format!("haarness-patch-links-{}", uuid::Uuid::now_v7()));
        let workspace = root.join("workspace");
        let outside = root.join("outside");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(workspace.join("real.txt"), "real\n").unwrap();
        std::fs::write(outside.join("kept.txt"), "outside\n").unwrap();
        symlink("real.txt", workspace.join("alias.txt")).unwrap();
        symlink(outside.join("kept.txt"), workspace.join("out.txt")).unwrap();
        symlink("missing.txt", workspace.join("dangling.txt")).unwrap();
        let registry = NativeToolRegistry::new(workspace.clone());
        let run = |input: &str| {
            let registry = &registry;
            let context = tool_context(&workspace);
            let input = input.to_owned();
            async move {
                registry
                    .get("apply_patch")
                    .unwrap()
                    .execute(json!({ "input": input }), context)
                    .await
            }
        };

        // Deleting a link removes the link, and the file it leads to stays.
        let deleted = run("*** Begin Patch\n*** Delete File: alias.txt\n*** End Patch\n").await;
        assert!(std::fs::symlink_metadata(workspace.join("alias.txt")).is_err());
        assert_eq!(
            std::fs::read_to_string(workspace.join("real.txt")).unwrap(),
            "real\n"
        );
        // The removed link's diff shows what Git shows for a link.
        let deleted = deleted.unwrap();
        let diffs = deleted.metadata["diffs"].as_array().unwrap();
        assert_eq!(diffs[0]["file"], "alias.txt");
        assert_eq!(diffs[0]["before"], "real.txt");
        // So does one outside the project (no outside folder was granted),
        // and a dangling link goes too.
        run("*** Begin Patch\n*** Delete File: out.txt\n*** Delete File: dangling.txt\n*** End Patch\n")
            .await
            .unwrap();
        for link in ["out.txt", "dangling.txt"] {
            assert!(
                std::fs::symlink_metadata(workspace.join(link)).is_err(),
                "{link}"
            );
        }
        assert_eq!(
            std::fs::read_to_string(outside.join("kept.txt")).unwrap(),
            "outside\n"
        );

        // A move reads through the link and takes away only the link, also
        // when it moves onto the file the link leads to.
        symlink("real.txt", workspace.join("alias.txt")).unwrap();
        run("*** Begin Patch\n*** Update File: alias.txt\n*** Move to: moved.txt\n@@\n-real\n+moved\n*** End Patch\n")
            .await
            .unwrap();
        assert!(std::fs::symlink_metadata(workspace.join("alias.txt")).is_err());
        assert_eq!(
            std::fs::read_to_string(workspace.join("moved.txt")).unwrap(),
            "moved\n"
        );
        assert_eq!(
            std::fs::read_to_string(workspace.join("real.txt")).unwrap(),
            "real\n"
        );
        symlink("real.txt", workspace.join("alias.txt")).unwrap();
        run("*** Begin Patch\n*** Update File: alias.txt\n*** Move to: real.txt\n@@\n-real\n+through\n*** End Patch\n")
            .await
            .unwrap();
        assert!(std::fs::symlink_metadata(workspace.join("alias.txt")).is_err());
        assert_eq!(
            std::fs::read_to_string(workspace.join("real.txt")).unwrap(),
            "through\n"
        );
        // A move onto the link's own name would write the file it leads to
        // and then remove the link, so it is refused as before.
        symlink("real.txt", workspace.join("alias.txt")).unwrap();
        let mut targets = vec!["alias.txt", "./alias.txt"];
        // On a case-insensitive disk another case is the same entry too.
        if workspace.join("ALIAS.TXT").exists() {
            targets.push("ALIAS.TXT");
        }
        for target in targets {
            let error = run(&format!(
                "*** Begin Patch\n*** Update File: alias.txt\n*** Move to: {target}\n@@\n-through\n+lost\n*** End Patch\n"
            ))
            .await
            .unwrap_err()
            .to_string();
            assert!(error.contains("names the same file"), "{target}: {error}");
            assert!(std::fs::symlink_metadata(workspace.join("alias.txt")).is_ok());
            assert_eq!(
                std::fs::read_to_string(workspace.join("real.txt")).unwrap(),
                "through\n"
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn apply_patch_executes_v4a_envelopes_across_files() {
        let workspace =
            std::env::temp_dir().join(format!("haarness-patch-{}", uuid::Uuid::now_v7()));
        tokio::fs::create_dir_all(&workspace).await.unwrap();
        tokio::fs::write(workspace.join("keep.rs"), "fn one() {}\nfn two() {}\n")
            .await
            .unwrap();
        tokio::fs::write(workspace.join("old.txt"), "obsolete\n")
            .await
            .unwrap();
        let registry = NativeToolRegistry::new(workspace.clone());
        let context = ToolContext {
            execution: haarness_core::ExecutionSettings::default(),
            thread_id: ThreadId::new(),
            turn_id: TurnId::new(),
            workspace: workspace.clone(),
            authorized_external_paths: Vec::new(),
            cancel: CancellationToken::new(),
            invoker: None,
        };
        let patch = "*** Begin Patch\n\
*** Add File: docs/new.md\n\
+created\n\
*** Update File: keep.rs\n\
-fn two() {}\n\
+fn two() { updated(); }\n\
*** Delete File: old.txt\n\
*** End Patch\n";
        let result = registry
            .get("apply_patch")
            .unwrap()
            .execute(json!({"input": patch}), context.clone())
            .await
            .unwrap();
        assert!(result.text.contains("added docs/new.md"), "{}", result.text);
        assert!(result.text.contains("updated keep.rs"));
        assert!(result.text.contains("deleted old.txt"));
        let diffs: Vec<FileDiff> =
            serde_json::from_value(result.metadata["diffs"].clone()).unwrap();
        assert_eq!(diffs.len(), 3, "{diffs:?}");
        assert_eq!(diffs[0].file, "docs/new.md");
        assert_eq!(diffs[0].status, FileDiffStatus::Added);
        assert_eq!(diffs[0].before, None);
        assert_eq!(diffs[0].after.as_deref(), Some("created\n"));
        assert_eq!(diffs[1].file, "keep.rs");
        assert_eq!(diffs[1].status, FileDiffStatus::Modified);
        assert_eq!(
            diffs[1].before.as_deref(),
            Some("fn one() {}\nfn two() {}\n")
        );
        assert_eq!(
            diffs[1].after.as_deref(),
            Some("fn one() {}\nfn two() { updated(); }\n")
        );
        assert_eq!(diffs[2].file, "old.txt");
        assert_eq!(diffs[2].status, FileDiffStatus::Deleted);
        assert_eq!(diffs[2].before.as_deref(), Some("obsolete\n"));
        assert_eq!(diffs[2].after, None);
        assert_eq!(result.metadata["diffsTruncated"], false);
        assert_eq!(
            tokio::fs::read_to_string(workspace.join("keep.rs"))
                .await
                .unwrap(),
            "fn one() {}\nfn two() { updated(); }\n"
        );
        assert!(workspace.join("docs/new.md").exists());
        assert!(!workspace.join("old.txt").exists());

        let escape = registry
            .get("apply_patch")
            .unwrap()
            .execute(
                json!({"input": "*** Begin Patch\n*** Add File: ../escape.txt\n+x\n*** End Patch\n"}),
                context,
            )
            .await;
        assert!(matches!(escape, Err(CoreError::PermissionDenied(_))));
        tokio::fs::remove_dir_all(workspace).await.unwrap();
    }

    #[tokio::test]
    async fn apply_patch_renames_by_letter_case_and_finds_a_file_it_adds_in_another_case() {
        let workspace =
            std::env::temp_dir().join(format!("haarness-patch-case-{}", uuid::Uuid::now_v7()));
        tokio::fs::create_dir_all(&workspace).await.unwrap();
        std::fs::write(workspace.join("README.md"), "# hi\n").unwrap();
        let registry = NativeToolRegistry::new(workspace.clone());
        let run = |input: &str| {
            let registry = &registry;
            let context = tool_context(&workspace);
            let input = input.to_owned();
            async move {
                registry
                    .get("apply_patch")
                    .unwrap()
                    .execute(json!({ "input": input }), context)
                    .await
            }
        };
        let names = || {
            let mut names = std::fs::read_dir(&workspace)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect::<Vec<_>>();
            names.sort();
            names
        };
        // On any disk the file ends up as the patch spells it.
        run("*** Begin Patch\n*** Delete File: README.md\n*** Add File: readme.md\n+# hi\n*** End Patch\n")
            .await
            .unwrap();
        assert_eq!(names(), ["readme.md"]);
        // On a disk that ignores letter case, a file the patch adds is found
        // by another case, as it was when each operation wrote at once.
        if workspace.join("README.MD").exists() {
            // In an empty folder too, which asks the folder holding it.
            std::fs::create_dir(workspace.join("empty")).unwrap();
            run(concat!(
                "*** Begin Patch\n*** Add File: Foo.txt\n+one\n",
                "*** Update File: foo.txt\n@@\n-one\n+two\n",
                "*** Add File: Gone.txt\n+x\n*** Delete File: gone.txt\n",
                "*** Add File: empty/Bar.txt\n+one\n",
                "*** Update File: empty/bar.txt\n@@\n-one\n+two\n*** End Patch\n"
            ))
            .await
            .unwrap();
            assert_eq!(names(), ["Foo.txt", "empty", "readme.md"]);
            assert_eq!(
                std::fs::read_to_string(workspace.join("empty/Bar.txt")).unwrap(),
                "two\n"
            );
            assert_eq!(
                std::fs::read_to_string(workspace.join("Foo.txt")).unwrap(),
                "two\n"
            );
        }
        tokio::fs::remove_dir_all(workspace).await.unwrap();
    }

    /// `HAARNESS_TEST_CASE_SENSITIVE_DIR` names a case-sensitive disk mounted
    /// inside one that ignores case (a case-sensitive APFS image on macOS),
    /// for the checks only such a disk can make.
    #[tokio::test]
    async fn letter_case_is_folded_only_in_folders_that_ignore_it() {
        let folder = std::env::temp_dir().join(format!("haarness-fold-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("Probe.txt"), "").unwrap();
        std::fs::create_dir(folder.join("1")).unwrap();
        let folds = folder.join("PROBE.TXT").exists();
        assert_eq!(folds_case(&folder), folds);
        // An empty folder answers through the folder holding it.
        assert_eq!(folds_case(&folder.join("1")), folds);
        std::fs::remove_dir_all(folder).unwrap();
        let Some(sensitive) = std::env::var_os("HAARNESS_TEST_CASE_SENSITIVE_DIR") else {
            return;
        };
        // The mount itself and a folder without letters below it.
        let sensitive = haarness_core::paths::canonicalize(PathBuf::from(sensitive)).unwrap();
        let digits = sensitive.join(std::process::id().to_string());
        std::fs::create_dir(&digits).unwrap();
        assert!(!folds_case(&digits));
        std::fs::write(digits.join("Probe.txt"), "").unwrap();
        assert!(!folds_case(&sensitive));
        assert!(!folds_case(&digits));
        // Two files whose names differ only in case stay two files.
        std::fs::write(digits.join("Foo.txt"), "same\n").unwrap();
        std::fs::write(digits.join("foo.txt"), "same\n").unwrap();
        std::fs::write(digits.join("Gone.txt"), "upper\n").unwrap();
        std::fs::write(digits.join("gone.txt"), "lower\n").unwrap();
        NativeToolRegistry::new(digits.clone())
            .get("apply_patch")
            .unwrap()
            .execute(
                json!({"input": concat!(
                    "*** Begin Patch\n*** Update File: Foo.txt\n@@\n-same\n+upper\n",
                    "*** Update File: foo.txt\n@@\n-same\n+lower\n",
                    "*** Delete File: gone.txt\n*** Update File: Gone.txt\n@@\n-upper\n+UPPER\n",
                    "*** End Patch\n"
                )}),
                tool_context(&digits),
            )
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(digits.join("Foo.txt")).unwrap(),
            "upper\n"
        );
        assert_eq!(
            std::fs::read_to_string(digits.join("foo.txt")).unwrap(),
            "lower\n"
        );
        assert_eq!(
            std::fs::read_to_string(digits.join("Gone.txt")).unwrap(),
            "UPPER\n"
        );
        assert!(!digits.join("gone.txt").exists());
        std::fs::remove_dir_all(digits).unwrap();
    }

    #[tokio::test]
    async fn patches_taking_two_files_in_opposite_orders_never_wait_on_each_other() {
        let workspace =
            std::env::temp_dir().join(format!("haarness-patch-order-{}", uuid::Uuid::now_v7()));
        tokio::fs::create_dir_all(&workspace).await.unwrap();
        for name in ["a.txt", "b.txt"] {
            std::fs::write(workspace.join(name), "one\ntwo\n").unwrap();
        }
        let workspace = haarness_core::paths::canonicalize(&workspace).unwrap();
        let registry = NativeToolRegistry::new(workspace.clone());
        // Another call holds both files, so both patches queue for them.
        let held = crate::file_lock::lock(
            [workspace.join("a.txt"), workspace.join("b.txt")],
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let run = |input: &'static str| {
            let patch = registry.get("apply_patch").unwrap();
            let context = tool_context(&workspace);
            tokio::spawn(async move { patch.execute(json!({ "input": input }), context).await })
        };
        // As written, one patch names a.txt first and the other b.txt.
        let forward = run(concat!(
            "*** Begin Patch\n*** Update File: a.txt\n@@\n-one\n+ONE\n",
            "*** Update File: b.txt\n@@\n-one\n+ONE\n*** End Patch\n"
        ));
        let backward = run(concat!(
            "*** Begin Patch\n*** Update File: b.txt\n@@\n-two\n+TWO\n",
            "*** Update File: x/../a.txt\n@@\n-two\n+TWO\n*** End Patch\n"
        ));
        tokio::time::sleep(Duration::from_millis(50)).await;
        drop(held);
        let (forward, backward) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(forward, backward)
        })
        .await
        .expect("the patches waited on each other");
        forward.unwrap().unwrap();
        backward.unwrap().unwrap();
        for name in ["a.txt", "b.txt"] {
            assert_eq!(
                std::fs::read_to_string(workspace.join(name)).unwrap(),
                "ONE\nTWO\n",
                "{name}"
            );
        }
        tokio::fs::remove_dir_all(workspace).await.unwrap();
    }

    #[tokio::test]
    async fn an_edit_does_not_wait_for_another_edits_diagnostics() {
        let workspace =
            std::env::temp_dir().join(format!("haarness-edit-diagnose-{}", uuid::Uuid::now_v7()));
        tokio::fs::create_dir_all(&workspace).await.unwrap();
        std::fs::write(workspace.join("notes.mock"), "alpha\nbeta\n").unwrap();
        // A language server that takes three seconds to start, so the first
        // edit's diagnostics take that long.
        let language = Arc::new(LanguageService::new(
            workspace.clone(),
            haarness_language::LspConfig {
                builtins: false,
                servers: std::collections::BTreeMap::from([(
                    "slow".into(),
                    haarness_language::LspServerConfig {
                        command: vec![PYTHON.into(), language_fixture("mock_lsp.py")],
                        extensions: vec![".mock".into()],
                        environment: std::collections::BTreeMap::from([(
                            "INIT_DELAY".into(),
                            "3".into(),
                        )]),
                        ..haarness_language::LspServerConfig::default()
                    },
                )]),
                ..haarness_language::LspConfig::default()
            },
            haarness_language::FormatterConfig::default(),
        ));
        let registry = NativeToolRegistry::new(workspace.clone()).with_language(language.clone());
        let edit = |old: &str, new: &str| {
            let edit = registry.get("edit").unwrap();
            let context = tool_context(&workspace);
            let arguments = json!({"path":"notes.mock", "old": old, "new": new});
            tokio::spawn(async move { edit.execute(arguments, context).await })
        };
        let read = || std::fs::read_to_string(workspace.join("notes.mock")).unwrap();
        let first = edit("alpha", "alpha first");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !read().contains("alpha first") {
            assert!(
                std::time::Instant::now() < deadline,
                "the first edit never landed"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // The first edit now waits for the language server; the second edit
        // is written meanwhile.
        let second = edit("beta", "beta second");
        let deadline = std::time::Instant::now() + Duration::from_millis(1_500);
        while !read().contains("beta second") {
            assert!(
                std::time::Instant::now() < deadline,
                "the second edit waited for the first one's diagnostics"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!first.is_finished());
        first.await.unwrap().unwrap();
        second.await.unwrap().unwrap();
        assert_eq!(read(), "alpha first\nbeta second\n");
        language.shutdown().await;
        tokio::fs::remove_dir_all(workspace).await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn parallel_edits_of_one_file_wait_for_each_others_formatter() {
        let workspace =
            std::env::temp_dir().join(format!("haarness-edit-lock-{}", uuid::Uuid::now_v7()));
        tokio::fs::create_dir_all(&workspace).await.unwrap();
        std::fs::write(workspace.join("notes.slow"), "alpha\nbeta\n").unwrap();
        // A formatter that reads the file, takes a second unless the file
        // has the second edit, and writes back what it read.
        let language = Arc::new(LanguageService::new(
            workspace.clone(),
            haarness_language::LspConfig {
                enabled: false,
                ..haarness_language::LspConfig::default()
            },
            haarness_language::FormatterConfig {
                enabled: true,
                builtins: false,
                formatters: std::collections::BTreeMap::from([(
                    "slow".into(),
                    haarness_language::FormatterDefinition {
                        command: vec![
                            "sh".into(),
                            "-c".into(),
                            r#"text=$(cat "$1"); case "$text" in *second*) ;; *) sleep 1 ;; esac; printf '%s\n' "$text" > "$1""#.into(),
                            "sh".into(),
                            "$FILE".into(),
                        ],
                        extensions: vec![".slow".into()],
                        ..haarness_language::FormatterDefinition::default()
                    },
                )]),
            },
        ));
        let registry = NativeToolRegistry::new(workspace.clone()).with_language(language);
        let edit = registry.get("edit").unwrap();
        let patch = registry.get("apply_patch").unwrap();
        let first = edit.execute(
            json!({"path":"notes.slow", "old":"alpha", "new":"alpha first"}),
            tool_context(&workspace),
        );
        let second = async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            patch
                .execute(
                    json!({"input":"*** Begin Patch\n*** Update File: notes.slow\n@@\n-beta\n+beta second\n*** End Patch\n"}),
                    tool_context(&workspace),
                )
                .await
        };
        let (first, second) = tokio::join!(first, second);
        first.unwrap();
        second.unwrap();
        assert_eq!(
            std::fs::read_to_string(workspace.join("notes.slow")).unwrap(),
            "alpha first\nbeta second\n"
        );

        // A call waiting for a file another call holds ends on Stop.
        let held = crate::file_lock::lock(
            [haarness_core::paths::canonicalize(workspace.join("notes.slow")).unwrap()],
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let context = tool_context(&workspace);
        let stop = context.cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            stop.cancel();
        });
        let stopped = edit
            .execute(
                json!({"path":"notes.slow", "old":"alpha", "new":"lost"}),
                context,
            )
            .await;
        assert!(matches!(stopped, Err(CoreError::Cancelled)), "{stopped:?}");
        drop(held);
        assert_eq!(
            std::fs::read_to_string(workspace.join("notes.slow")).unwrap(),
            "alpha first\nbeta second\n"
        );
        tokio::fs::remove_dir_all(workspace).await.unwrap();
    }

    #[tokio::test]
    async fn filesystem_tools_round_trip_and_reject_workspace_escape() {
        let workspace =
            std::env::temp_dir().join(format!("haarness-tools-{}", uuid::Uuid::now_v7()));
        tokio::fs::create_dir_all(&workspace).await.unwrap();
        let registry = NativeToolRegistry::new(workspace.clone());
        let context = ToolContext {
            execution: haarness_core::ExecutionSettings::default(),
            thread_id: ThreadId::new(),
            turn_id: TurnId::new(),
            workspace: workspace.clone(),
            authorized_external_paths: Vec::new(),
            cancel: CancellationToken::new(),
            invoker: None,
        };

        let write = registry
            .get("write")
            .unwrap()
            .execute(
                json!({"path":"notes/test.txt","content":"alpha\nbeta\n"}),
                context.clone(),
            )
            .await
            .unwrap();
        let diffs: Vec<FileDiff> = serde_json::from_value(write.metadata["diffs"].clone()).unwrap();
        assert_eq!(diffs.len(), 1);
        assert_eq!(diffs[0].status, FileDiffStatus::Added);
        assert_eq!(diffs[0].before, None);
        assert_eq!(diffs[0].after.as_deref(), Some("alpha\nbeta\n"));

        let overwrite = registry
            .get("write")
            .unwrap()
            .execute(
                json!({"path":"notes/test.txt","content":"alpha\nbeta\nomega\n"}),
                context.clone(),
            )
            .await
            .unwrap();
        let diffs: Vec<FileDiff> =
            serde_json::from_value(overwrite.metadata["diffs"].clone()).unwrap();
        assert_eq!(diffs.len(), 1);
        assert_eq!(diffs[0].status, FileDiffStatus::Modified);
        assert_eq!(diffs[0].before.as_deref(), Some("alpha\nbeta\n"));
        assert_eq!(diffs[0].after.as_deref(), Some("alpha\nbeta\nomega\n"));
        let read = registry
            .get("read")
            .unwrap()
            .execute(json!({"path":"notes/test.txt"}), context.clone())
            .await
            .unwrap();
        assert_eq!(read.text, "alpha\nbeta\nomega");

        let edit = registry
            .get("edit")
            .unwrap()
            .execute(
                json!({"path":"notes/test.txt","old":"beta","new":"gamma"}),
                context.clone(),
            )
            .await
            .unwrap();
        let diffs: Vec<FileDiff> = serde_json::from_value(edit.metadata["diffs"].clone()).unwrap();
        assert_eq!(diffs.len(), 1);
        assert_eq!(diffs[0].status, FileDiffStatus::Modified);
        assert_eq!(diffs[0].before.as_deref(), Some("alpha\nbeta\nomega\n"));
        assert_eq!(diffs[0].after.as_deref(), Some("alpha\ngamma\nomega\n"));
        assert_eq!(
            tokio::fs::read_to_string(workspace.join("notes/test.txt"))
                .await
                .unwrap(),
            "alpha\ngamma\nomega\n"
        );

        let escaped = registry
            .get("read")
            .unwrap()
            .execute(json!({"path":"../"}), context)
            .await;
        assert!(matches!(escaped, Err(CoreError::PermissionDenied(_))));

        tokio::fs::remove_dir_all(workspace).await.unwrap();
    }

    #[test]
    fn mutation_diff_counts_changed_lines_not_the_edited_region() {
        // One edit adds an import, changes a signature, inserts a limiter
        // block and replaces a route; the lines between them stay as they
        // were. `git diff --numstat` says 10 added, 2 removed.
        let before = "const express = require(\"express\");\n\
            const { listUsers } = require(\"./users\");\n\
            \n\
            const app = express();\n\
            \n\
            function createServer(port) {\n\
            \x20 app.use(express.json());\n\
            \x20 app.get(\"/health\", (req, res) => res.send(\"ok\"));\n\
            \x20 app.get(\"/users\", (req, res) => res.json(listUsers()));\n\
            \x20 return app.listen(port);\n\
            }\n\
            \n\
            module.exports = { createServer };\n";
        let after = "const express = require(\"express\");\n\
            const rateLimit = require(\"express-rate-limit\");\n\
            const { listUsers } = require(\"./users\");\n\
            \n\
            const app = express();\n\
            \n\
            function createServer(port, { limit = 100 } = {}) {\n\
            \x20 app.use(express.json());\n\
            \x20 const limiter = rateLimit({\n\
            \x20   windowMs: 60 * 1000,\n\
            \x20   max: limit,\n\
            \x20   standardHeaders: true,\n\
            \x20   legacyHeaders: false,\n\
            \x20 });\n\
            \x20 app.use(\"/users\", limiter);\n\
            \x20 app.get(\"/health\", (req, res) => res.send(\"ok\"));\n\
            \x20 app.get(\"/users\", limiter, (req, res) => res.json(listUsers(req.query)));\n\
            \x20 return app.listen(port);\n\
            }\n\
            \n\
            module.exports = { createServer };\n";
        let diff = text_file_diff(
            "src/app.js",
            FileDiffStatus::Modified,
            Some(before),
            Some(after),
        );
        assert_eq!((diff.additions, diff.deletions), (10, 2));

        // Only the final newline changed: still a one-line mutation.
        let diff = text_file_diff(
            "a.txt",
            FileDiffStatus::Modified,
            Some("a\nb"),
            Some("a\nb\n"),
        );
        assert_eq!((diff.additions, diff.deletions), (1, 1));
        let diff = text_file_diff("a.txt", FileDiffStatus::Modified, Some("a\n"), Some("a\n"));
        assert_eq!((diff.additions, diff.deletions), (0, 0));
    }

    #[test]
    fn mutation_diff_metadata_is_bounded_and_snapshot_scoped() {
        // One line longer than the whole diff may be, replaced: the start of
        // both, each in half the room, cut between characters.
        let oversized = "é".repeat(TOOL_DIFF_PATCH_MAX_BYTES);
        let diff = text_file_diff(
            "large.txt",
            FileDiffStatus::Modified,
            Some(&oversized),
            Some(&oversized.replace('é', "x")),
        );
        assert!(diff.truncated);
        assert_eq!((diff.before.as_ref(), diff.after.as_ref()), (None, None));
        assert_eq!((diff.additions, diff.deletions), (1, 1));
        let patch = diff.patch.unwrap();
        assert!(patch.len() <= TOOL_DIFF_PATCH_MAX_BYTES, "{}", patch.len());
        assert!(
            patch.starts_with("@@ -1,1 +1,1 @@\n-éé"),
            "{}",
            &patch[..40]
        );
        let (removed, added) = patch.split_once("é\n+").unwrap();
        assert!(removed.len() > TOOL_DIFF_PATCH_MAX_BYTES / 2 - 64);
        assert!(added.len() > TOOL_DIFF_PATCH_MAX_BYTES / 2 - 64);
        assert!(added.ends_with("x\n") && !added.contains('é'));
        assert_well_formed(&patch);
        // A side that cannot be read has no change to diff: the other stays
        // as its cut text.
        let opaque = opaque_file_diff(
            "large.txt",
            FileDiffStatus::Modified,
            None,
            Some(&oversized),
            true,
        );
        assert!(opaque.truncated && opaque.patch.is_none());
        let after = opaque.after.unwrap();
        assert!(after.len() <= TOOL_DIFF_BODY_MAX_BYTES && oversized.starts_with(&after));

        let workspace = PathBuf::from("/tmp/haarness-side-effect-classification");
        let registry = NativeToolRegistry::new(workspace);
        for name in ["write", "edit", "apply_patch", "bash"] {
            assert!(registry.get(name).unwrap().side_effectful(), "{name}");
        }
        let bash = registry.get("bash").unwrap();
        assert!(!bash.side_effectful_for(&json!({"command":"true"})));
        assert!(!bash.side_effectful_for(&json!({"command":"sleep 1"})));
        assert!(bash.side_effectful_for(&json!({"command":"sleep 1; touch changed"})));
        assert!(!bash.side_effectful_for(&json!({"command":"git status --short"})));
        assert!(!bash.side_effectful_for(&json!({"command":"find crates -type f | sort"})));
        assert!(bash.side_effectful_for(&json!({"command":"find crates -delete"})));
        assert!(bash.side_effectful_for(&json!({"command":"cargo test"})));
        assert!(
            !registry.get("task").unwrap().side_effectful(),
            "child turns own their workspace mutation snapshots"
        );
    }

    /// Every hunk of a stored diff holds exactly the lines its header counts,
    /// so a reader that trusts the counts reads it right.
    fn assert_well_formed(patch: &str) {
        let mut hunks = 0;
        let mut expected = (0, 0);
        let mut seen = (0, 0);
        for line in patch.lines() {
            if let Some(header) = line.strip_prefix("@@ -") {
                assert_eq!(seen, expected, "{patch}");
                let (old, new) = header.trim_end_matches(" @@").split_once(" +").unwrap();
                let count =
                    |range: &str| range.split_once(',').unwrap().1.parse::<usize>().unwrap();
                expected = (count(old), count(new));
                seen = (0, 0);
                hunks += 1;
                continue;
            }
            match line.chars().next() {
                Some(' ') => seen = (seen.0 + 1, seen.1 + 1),
                Some('-') => seen.0 += 1,
                Some('+') => seen.1 += 1,
                Some('\\') => {}
                other => panic!("{other:?} in {patch}"),
            }
        }
        assert_eq!(seen, expected, "{patch}");
        assert!(hunks > 0, "{patch}");
    }

    /// A file of `bytes / 40` numbered lines, a little under `bytes` long.
    fn numbered_lines(bytes: usize) -> String {
        (1..=bytes / 40).fold(String::new(), |text, number| {
            text + &format!("line {number:05} of a large file, as written\n")
        })
    }

    #[tokio::test]
    async fn an_edit_far_into_a_large_file_stores_its_real_change() {
        let root =
            std::env::temp_dir().join(format!("haarness-large-diff-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&root).unwrap();
        let workspace = haarness_core::paths::canonicalize(&root).unwrap();
        let registry = NativeToolRegistry::new(workspace.clone());
        let context = tool_context(&workspace);
        let text = numbered_lines(40_000);
        // Line 875 starts past the 32 KiB a body keeps.
        assert!(text.find("line 00875").unwrap() > TOOL_DIFF_BODY_MAX_BYTES);
        std::fs::write(workspace.join("large.txt"), &text).unwrap();
        let edited = registry
            .get("edit")
            .unwrap()
            .execute(
                json!({"path":"large.txt","old":"line 00875 of","new":"line 00875 (changed) of"}),
                context.clone(),
            )
            .await
            .unwrap();
        let diffs: Vec<FileDiff> =
            serde_json::from_value(edited.metadata["diffs"].clone()).unwrap();
        let [diff] = diffs.as_slice() else {
            panic!("{diffs:?}")
        };
        assert_eq!((diff.additions, diff.deletions), (1, 1));
        assert_eq!((diff.before.as_ref(), diff.after.as_ref()), (None, None));
        assert!(!diff.truncated);
        assert_eq!(
            diff.patch.as_deref(),
            Some(
                "@@ -872,7 +872,7 @@\n \
                 line 00872 of a large file, as written\n \
                 line 00873 of a large file, as written\n \
                 line 00874 of a large file, as written\n\
                 -line 00875 of a large file, as written\n\
                 +line 00875 (changed) of a large file, as written\n \
                 line 00876 of a large file, as written\n \
                 line 00877 of a large file, as written\n \
                 line 00878 of a large file, as written\n"
            )
        );

        // An edit near the start that makes the file longer: one hunk, and
        // nothing that looks like a change where a body would have been cut.
        let grown = registry
            .get("edit")
            .unwrap()
            .execute(
                json!({"path":"large.txt","old":"line 00025 of a large file","new":"line 00025 of a large file, now with a good deal more text on it"}),
                context.clone(),
            )
            .await
            .unwrap();
        let diffs: Vec<FileDiff> = serde_json::from_value(grown.metadata["diffs"].clone()).unwrap();
        let patch = diffs[0].patch.as_deref().unwrap();
        assert_eq!(patch.matches("@@ -").count(), 1, "{patch}");
        assert!(patch.starts_with("@@ -22,7 +22,7 @@\n"), "{patch}");
        assert_eq!(
            patch
                .lines()
                .filter(|line| line.starts_with(['-', '+']))
                .collect::<Vec<_>>(),
            [
                "-line 00025 of a large file, as written",
                "+line 00025 of a large file, now with a good deal more text on it, as written"
            ]
        );

        // A patch to the same file, a new large file and its removal store
        // the same form.
        let patched = registry
            .get("apply_patch")
            .unwrap()
            .execute(
                json!({"input":"*** Begin Patch\n*** Update File: large.txt\n@@\n-line 00990 of a large file, as written\n+line 00990 was patched\n*** End Patch\n"}),
                context.clone(),
            )
            .await
            .unwrap();
        let diffs: Vec<FileDiff> =
            serde_json::from_value(patched.metadata["diffs"].clone()).unwrap();
        let patch = diffs[0].patch.as_deref().unwrap();
        assert!(patch.starts_with("@@ -987,7 +987,7 @@\n"), "{patch}");
        assert!(patch.contains("\n+line 00990 was patched\n"), "{patch}");
        assert!(diffs[0].before.is_none() && !diffs[0].truncated);

        let written = registry
            .get("write")
            .unwrap()
            .execute(json!({"path":"copy.txt","content":text}), context.clone())
            .await
            .unwrap();
        let diffs: Vec<FileDiff> =
            serde_json::from_value(written.metadata["diffs"].clone()).unwrap();
        assert_eq!(diffs[0].status, FileDiffStatus::Added);
        assert_eq!((diffs[0].additions, diffs[0].deletions), (1_000, 0));
        let patch = diffs[0].patch.as_deref().unwrap();
        assert!(
            patch.starts_with("@@ -0,0 +1,1000 @@\n+line 00001 "),
            "{patch}"
        );
        assert!(diffs[0].after.is_none() && !diffs[0].truncated);
        assert_well_formed(patch);

        let removed = registry
            .get("apply_patch")
            .unwrap()
            .execute(
                json!({"input":"*** Begin Patch\n*** Delete File: copy.txt\n*** End Patch\n"}),
                context,
            )
            .await
            .unwrap();
        let diffs: Vec<FileDiff> =
            serde_json::from_value(removed.metadata["diffs"].clone()).unwrap();
        assert_eq!(diffs[0].status, FileDiffStatus::Deleted);
        assert!(
            diffs[0]
                .patch
                .as_deref()
                .unwrap()
                .starts_with("@@ -1,1000 +0,0 @@\n-line 00001 ")
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_huge_change_stores_a_bounded_diff_of_whole_hunks() {
        // Every tenth line changes: far more hunks than fit.
        let before = numbered_lines(200 << 10);
        let after: String = before
            .lines()
            .enumerate()
            .map(|(index, line)| {
                if index % 10 == 5 {
                    format!("{line} (changed)\n")
                } else {
                    format!("{line}\n")
                }
            })
            .collect();
        let diff = text_file_diff(
            "huge.txt",
            FileDiffStatus::Modified,
            Some(&before),
            Some(&after),
        );
        assert_eq!(
            (diff.additions, diff.deletions),
            (
                before.lines().count() as u64 / 10,
                before.lines().count() as u64 / 10
            )
        );
        assert!(diff.truncated);
        let patch = diff.patch.unwrap();
        assert!(patch.len() <= TOOL_DIFF_PATCH_MAX_BYTES, "{}", patch.len());
        assert!(
            patch.len() > TOOL_DIFF_PATCH_MAX_BYTES - 1_024,
            "{}",
            patch.len()
        );
        assert_well_formed(&patch);
        // Whole hunks only: the last one ends in its trailing context.
        assert!(
            patch.ends_with("9 of a large file, as written\n"),
            "{patch}"
        );

        // A rewrite of every line is one hunk too long for the bound: the
        // first lines of both sides, from the first change.
        let before = numbered_lines(100 << 10);
        let rewritten = before.replace("as written", "as rewritten");
        let diff = text_file_diff(
            "huge.txt",
            FileDiffStatus::Modified,
            Some(&before),
            Some(&rewritten),
        );
        assert!(diff.truncated);
        let patch = diff.patch.unwrap();
        assert!(patch.len() <= TOOL_DIFF_PATCH_MAX_BYTES, "{}", patch.len());
        assert!(patch.starts_with("@@ -1,"), "{}", &patch[..80]);
        assert!(patch.contains("\n-line 00001 of a large file, as written\n"));
        assert!(patch.contains("\n+line 00001 of a large file, as rewritten\n"));
        let removed = patch.lines().filter(|line| line.starts_with('-')).count();
        let added = patch.lines().filter(|line| line.starts_with('+')).count();
        assert!(removed > 700 && added > 700, "{removed} {added}");
        assert_well_formed(&patch);

        // A last line without its line end says so, as Git does.
        let diff = text_file_diff(
            "huge.txt",
            FileDiffStatus::Modified,
            Some(&before),
            Some(&format!("{before}tail")),
        );
        assert!(
            diff.patch
                .as_deref()
                .unwrap()
                .ends_with("+tail\n\\ No newline at end of file\n")
        );
        assert!(!diff.truncated);
        // A large file written over with the same text has no change.
        let same = text_file_diff(
            "huge.txt",
            FileDiffStatus::Modified,
            Some(&before),
            Some(&before),
        );
        assert_eq!(
            (same.patch, same.truncated, same.additions),
            (None, false, 0)
        );
        // One changed line of an 8 MB file is one small hunk.
        let big = numbered_lines(8 << 20);
        let changed = big.replacen("line 100000 of", "line 100000 (changed) of", 1);
        let diff = text_file_diff(
            "big.txt",
            FileDiffStatus::Modified,
            Some(&big),
            Some(&changed),
        );
        assert_eq!(
            (diff.additions, diff.deletions, diff.truncated),
            (1, 1, false)
        );
        let patch = diff.patch.unwrap();
        assert!(patch.starts_with("@@ -99997,7 +99997,7 @@\n"), "{patch}");
        assert_eq!(patch.lines().count(), 9, "{patch}");
    }

    /// A changed line longer than the bound shows both what it was and what
    /// it is, each cut a little before where they first differ, so the change
    /// itself is in both.
    #[test]
    fn a_changed_line_longer_than_the_bound_keeps_both_sides() {
        // A minified file: one line of 112 KB, no line end.
        let minified = (0..12_500).fold(String::new(), |text, index| {
            text + &format!("v{index:05}=1;")
        });
        for (number, at) in [(100, 900), (8_000, 72_000)] {
            let old = format!("v{number:05}=1;");
            let new = format!("v{number:05}=2;");
            assert_eq!(minified.find(&old), Some(at));
            let edited = minified.replacen(&old, &new, 1);
            let diff = text_file_diff(
                "app.min.js",
                FileDiffStatus::Modified,
                Some(&minified),
                Some(&edited),
            );
            assert_eq!((diff.additions, diff.deletions), (1, 1));
            assert!(diff.truncated);
            let patch = diff.patch.unwrap();
            assert!(patch.len() <= TOOL_DIFF_PATCH_MAX_BYTES, "{}", patch.len());
            assert_well_formed(&patch);
            let lines: Vec<&str> = patch.lines().collect();
            assert_eq!(lines.len(), 3, "{}", &patch[..200]);
            assert_eq!(lines[0], "@@ -1,1 +1,1 @@");
            let start = at + "v00000=".len() - CUT_LINE_LEAD;
            assert!(
                lines[1]
                    .strip_prefix('-')
                    .unwrap()
                    .starts_with(&minified[start..start + 100])
            );
            assert!(
                lines[2]
                    .strip_prefix('+')
                    .unwrap()
                    .starts_with(&edited[start..start + 100])
            );
            assert!(lines[1].contains(&old) && lines[2].contains(&new));
            assert!(lines[1].len() > 30_000 && lines[2].len() > 30_000);
        }

        // A 100 KB line in a file of short ones: numbered as the file is.
        let long = format!("{}OLD{}\n", "x".repeat(50_000), "y".repeat(50_000));
        let before: String = (1..=20)
            .map(|number| {
                if number == 10 {
                    long.clone()
                } else {
                    format!("line {number}\n")
                }
            })
            .collect();
        let after = before.replacen("OLD", "NEW", 1);
        let diff = text_file_diff(
            "data.txt",
            FileDiffStatus::Modified,
            Some(&before),
            Some(&after),
        );
        let patch = diff.patch.unwrap();
        assert!(
            patch.starts_with("@@ -10,1 +10,1 @@\n-"),
            "{}",
            &patch[..40]
        );
        let lines: Vec<&str> = patch.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(lines[1].ends_with('x') || lines[1].contains("xOLDy"));
        assert!(lines[1].contains("xOLDy") && lines[2].contains("xNEWy"));
        assert!(diff.truncated);
        assert_well_formed(&patch);

        // A short change, then one in a long line further down: the first
        // whole, and of the second, both sides in the room left.
        let before: String = (1..=600)
            .map(|number| {
                if number == 500 {
                    long.clone()
                } else {
                    format!("line {number}\n")
                }
            })
            .collect();
        let after = before
            .replacen("line 10\n", "line ten\n", 1)
            .replacen("OLD", "NEW", 1);
        let diff = text_file_diff(
            "data.txt",
            FileDiffStatus::Modified,
            Some(&before),
            Some(&after),
        );
        assert_eq!((diff.additions, diff.deletions), (2, 2));
        let patch = diff.patch.unwrap();
        assert!(patch.starts_with("@@ -7,7 +7,7 @@\n"), "{}", &patch[..80]);
        assert!(
            patch.contains("\n+line ten\n line 11\n line 12\n line 13\n@@ -500,1 +500,1 @@\n-"),
            "{}",
            &patch[..200]
        );
        assert!(patch.contains("xOLDy") && patch.contains("xNEWy"));
        assert!(patch.len() <= TOOL_DIFF_PATCH_MAX_BYTES && diff.truncated);
        assert_well_formed(&patch);

        // A large file removed whole whose one line is longer than the bound.
        let diff = text_file_diff(
            "data.txt",
            FileDiffStatus::Deleted,
            Some(&long.repeat(2)),
            None,
        );
        let patch = diff.patch.unwrap();
        assert!(
            patch.starts_with("@@ -1,1 +0,0 @@\n-xxx"),
            "{}",
            &patch[..40]
        );
        assert!(patch.len() <= TOOL_DIFF_PATCH_MAX_BYTES && diff.truncated);
        assert_eq!(diff.deletions, 2);
    }

    /// Only a line feed ends a line, as Git counts: a carriage return alone
    /// earlier in the file does not move the numbers, and a CRLF file keeps
    /// its line ends inside the diff's lines.
    #[test]
    fn a_large_file_diff_numbers_lines_as_git_does() {
        let text = numbered_lines(40_000);
        let with_progress = text.replacen(
            "line 00003 of a large file, as written",
            "progress 10%\rprogress 20%",
            1,
        );
        let edited = with_progress.replacen("line 00875 of", "line 00875 (changed) of", 1);
        let diff = text_file_diff(
            "large.txt",
            FileDiffStatus::Modified,
            Some(&with_progress),
            Some(&edited),
        );
        assert_eq!((diff.additions, diff.deletions), (1, 1));
        let patch = diff.patch.unwrap();
        assert!(patch.starts_with("@@ -872,7 +872,7 @@\n"), "{patch}");
        // The small-file count reads lines the same way.
        let line = "progress 10%\rprogress 20%\n";
        assert_eq!(
            line_changes(
                FileDiffStatus::Modified,
                Some(line),
                Some("progress 10%\rdone\n")
            ),
            (1, 1)
        );

        let crlf = text.replace('\n', "\r\n");
        let edited = crlf.replacen("line 00875 of", "line 00875 (changed) of", 1);
        let diff = text_file_diff(
            "large.txt",
            FileDiffStatus::Modified,
            Some(&crlf),
            Some(&edited),
        );
        let patch = diff.patch.unwrap();
        assert!(patch.starts_with("@@ -872,7 +872,7 @@\n"), "{patch}");
        assert!(patch.contains("\n-line 00875 of a large file, as written\r\n"));
        assert!(patch.contains("\n+line 00875 (changed) of a large file, as written\r\n"));
        assert_eq!(patch.matches("\r\n").count(), 8);
        assert_well_formed(&patch);
    }

    /// Hunks made one at a time are the hunks the diff library groups.
    #[test]
    fn hunks_are_grouped_as_the_diff_library_groups_them() {
        let base = numbered_lines(20_000);
        let lines: Vec<&str> = base.lines().collect();
        let edit = |changed: &[usize]| -> String {
            lines
                .iter()
                .enumerate()
                .filter_map(|(index, line)| {
                    if changed.contains(&index) {
                        (index % 3 != 0).then(|| format!("{line}!\n"))
                    } else {
                        Some(format!("{line}\n"))
                    }
                })
                .collect()
        };
        for changed in [
            vec![],
            vec![0],
            vec![lines.len() - 1],
            vec![0, 1, 2, lines.len() - 1],
            vec![10, 16, 17, 25, 40, 46, 300],
            (0..lines.len()).step_by(7).collect(),
        ] {
            let after = edit(&changed);
            let (old, new) = (text_lines(&base), text_lines(&after));
            let diff = line_diff(&old, &new);
            for context in [0, 1, 3] {
                assert_eq!(
                    hunk_groups(diff.ops(), context).collect::<Vec<_>>(),
                    diff.grouped_ops(context),
                    "{changed:?} {context}"
                );
            }
        }
    }

    /// Moving a large file with a patch keeps a diff of each end.
    #[tokio::test]
    async fn a_large_file_moved_by_a_patch_keeps_a_diff_of_each_end() {
        let root =
            std::env::temp_dir().join(format!("haarness-large-move-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&root).unwrap();
        let workspace = haarness_core::paths::canonicalize(&root).unwrap();
        let registry = NativeToolRegistry::new(workspace.clone());
        let text = numbered_lines(40_000);
        std::fs::write(workspace.join("large.txt"), &text).unwrap();
        let moved = registry
            .get("apply_patch")
            .unwrap()
            .execute(
                json!({"input":"*** Begin Patch\n*** Update File: large.txt\n*** Move to: moved.txt\n@@\n-line 00990 of a large file, as written\n+line 00990 was moved\n*** End Patch\n"}),
                tool_context(&workspace),
            )
            .await
            .unwrap();
        let diffs: Vec<FileDiff> = serde_json::from_value(moved.metadata["diffs"].clone()).unwrap();
        let [deleted, added] = diffs.as_slice() else {
            panic!("{diffs:?}")
        };
        assert_eq!(
            (deleted.file.as_str(), deleted.status, deleted.deletions),
            ("large.txt", FileDiffStatus::Deleted, 1_000)
        );
        let patch = deleted.patch.as_deref().unwrap();
        assert!(patch.starts_with("@@ -1,1000 +0,0 @@\n-line 00001 "));
        assert!(!deleted.truncated && deleted.before.is_none());
        assert_well_formed(patch);
        assert_eq!(
            (added.file.as_str(), added.status, added.additions),
            ("moved.txt", FileDiffStatus::Added, 1_000)
        );
        let patch = added.patch.as_deref().unwrap();
        assert!(patch.starts_with("@@ -0,0 +1,1000 @@\n+line 00001 "));
        assert!(patch.contains("\n+line 00990 was moved\n"));
        assert!(!added.truncated && added.after.is_none());
        assert_well_formed(patch);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[tokio::test]
    async fn filesystem_tools_accept_only_the_external_path_granted_for_the_call() {
        let workspace =
            std::env::temp_dir().join(format!("haarness-tools-workspace-{}", uuid::Uuid::now_v7()));
        let external =
            std::env::temp_dir().join(format!("haarness-tools-external-{}", uuid::Uuid::now_v7()));
        tokio::fs::create_dir_all(&workspace).await.unwrap();
        tokio::fs::create_dir_all(&external).await.unwrap();
        tokio::fs::write(external.join("visible.txt"), "approved\n")
            .await
            .unwrap();
        let registry = NativeToolRegistry::new(workspace.clone());
        let mut context = ToolContext {
            execution: haarness_core::ExecutionSettings::default(),
            thread_id: ThreadId::new(),
            turn_id: TurnId::new(),
            workspace: workspace.clone(),
            authorized_external_paths: Vec::new(),
            cancel: CancellationToken::new(),
            invoker: None,
        };

        let denied = registry
            .get("list")
            .unwrap()
            .execute(json!({"path": external}), context.clone())
            .await;
        assert!(matches!(denied, Err(CoreError::PermissionDenied(_))));

        context.authorized_external_paths.push(
            haarness_core::paths::canonicalize(&external)
                .expect("external test directory canonicalizes"),
        );
        let allowed = registry
            .get("list")
            .unwrap()
            .execute(json!({"path": external}), context)
            .await
            .unwrap();
        assert_eq!(allowed.text, "visible.txt");

        let target = external.join("created.txt");
        let write_context = ToolContext {
            execution: haarness_core::ExecutionSettings::default(),
            thread_id: ThreadId::new(),
            turn_id: TurnId::new(),
            workspace: workspace.clone(),
            authorized_external_paths: vec![haarness_core::resolve_permission_path(
                &workspace,
                &target.to_string_lossy(),
            )],
            cancel: CancellationToken::new(),
            invoker: None,
        };
        registry
            .get("write")
            .unwrap()
            .execute(
                json!({"path": target, "content": "allowed once\n"}),
                write_context,
            )
            .await
            .unwrap();
        assert_eq!(
            tokio::fs::read_to_string(external.join("created.txt"))
                .await
                .unwrap(),
            "allowed once\n"
        );

        tokio::fs::remove_dir_all(external).await.unwrap();
        tokio::fs::remove_dir_all(workspace).await.unwrap();
    }

    #[tokio::test]
    async fn grep_respects_gitignore_and_hidden_files() {
        let workspace =
            std::env::temp_dir().join(format!("haarness-grep-{}", uuid::Uuid::now_v7()));
        tokio::fs::create_dir_all(workspace.join(".git"))
            .await
            .unwrap();
        tokio::fs::write(workspace.join(".gitignore"), "ignored.txt\n")
            .await
            .unwrap();
        tokio::fs::write(workspace.join("visible.txt"), "needle visible\n")
            .await
            .unwrap();
        tokio::fs::write(workspace.join("ignored.txt"), "needle ignored\n")
            .await
            .unwrap();
        tokio::fs::write(workspace.join(".hidden.txt"), "needle hidden\n")
            .await
            .unwrap();
        let registry = NativeToolRegistry::new(workspace.clone());
        let context = ToolContext {
            execution: haarness_core::ExecutionSettings::default(),
            thread_id: ThreadId::new(),
            turn_id: TurnId::new(),
            workspace: workspace.clone(),
            authorized_external_paths: Vec::new(),
            cancel: CancellationToken::new(),
            invoker: None,
        };

        let result = registry
            .get("grep")
            .unwrap()
            .execute(json!({"pattern":"needle","path":"."}), context)
            .await
            .unwrap();
        assert!(result.text.contains("visible.txt"), "{}", result.text);
        assert!(!result.text.contains("ignored.txt"), "{}", result.text);
        assert!(!result.text.contains("hidden.txt"), "{}", result.text);
        tokio::fs::remove_dir_all(workspace).await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn search_tools_skip_secret_named_files() {
        let workspace =
            std::env::temp_dir().join(format!("haarness-secrets-{}", uuid::Uuid::now_v7()));
        for directory in [
            ".git",
            "node_modules/pkg",
            "node_modules/@s",
            "packages/pkg",
        ] {
            std::fs::create_dir_all(workspace.join(directory)).unwrap();
        }
        std::fs::create_dir_all(workspace.join("conf.env.d")).unwrap();
        // Results name paths relative to the workspace only under its real path.
        let workspace = haarness_core::paths::canonicalize(&workspace).unwrap();
        // Every file holds the needle and its own name.
        for file in [
            ".env",
            "prod.env",
            "app.env.local",
            ".env.example",
            "c.env.example",
            "d.txt",
            "node_modules/pkg/e.env",
            "conf.env.d/notes.txt",
            "packages/pkg/prod.env",
            "packages/pkg/index.ts",
        ] {
            std::fs::write(workspace.join(file), format!("needle {file}\n")).unwrap();
        }
        std::os::unix::fs::symlink(".env", workspace.join("notes.txt")).unwrap();
        // A workspace package linked into node_modules keeps its own secrets.
        std::os::unix::fs::symlink("../../packages/pkg", workspace.join("node_modules/@s/pkg"))
            .unwrap();
        let registry = NativeToolRegistry::new(workspace.clone());
        let run = |tool: &'static str, args: Value| {
            let registry = &registry;
            let context = ToolContext {
                execution: haarness_core::ExecutionSettings::default(),
                thread_id: ThreadId::new(),
                turn_id: TurnId::new(),
                workspace: workspace.clone(),
                authorized_external_paths: Vec::new(),
                cancel: CancellationToken::new(),
                invoker: None,
            };
            async move {
                registry
                    .get(tool)
                    .unwrap()
                    .execute(args, context)
                    .await
                    .unwrap()
            }
        };
        let none = |count: usize| {
            format!(
                "No files found\n\n(skipped {count} file{} with a secret's name)",
                if count == 1 { "" } else { "s" }
            )
        };

        // A tree walk leaves secret-named files out and counts them; hidden
        // files and links are not walked at all.
        let grep = run("grep", json!({"pattern":"needle"})).await;
        for kept in [
            "d.txt:1:needle d.txt",
            "c.env.example:1:",
            "node_modules/pkg/e.env:1:",
            "packages/pkg/index.ts:1:",
        ] {
            assert!(grep.text.contains(kept), "{kept}: {}", grep.text);
        }
        for secret in [
            "needle prod.env",
            "needle app.env.local",
            "needle .env\n",
            "needle conf.env.d",
            "needle packages/pkg/prod.env",
        ] {
            assert!(!grep.text.contains(secret), "{secret}: {}", grep.text);
        }
        assert!(
            grep.text
                .ends_with("\n\n(skipped 4 files with a secret's name)"),
            "{}",
            grep.text
        );
        assert_eq!(grep.metadata["skipped"], 4);
        // A secret-named file named directly, or a link to one, is never read.
        for path in [".env", "prod.env", "notes.txt", "conf.env.d"] {
            let result = run("grep", json!({"pattern":"needle","path":path})).await;
            assert_eq!(result.text, none(1), "{path}");
            assert_eq!(result.metadata["skipped"], 1, "{path}");
        }
        for path in [".env.example", "node_modules/pkg/e.env"] {
            let result = run("grep", json!({"pattern":"needle","path":path})).await;
            assert!(result.text.contains(&format!("needle {path}")), "{path}");
            assert!(result.metadata.is_null(), "{path}");
        }
        // A linked package is judged by its real folder too.
        let linked = run(
            "grep",
            json!({"pattern":"needle","path":"node_modules/@s/pkg"}),
        )
        .await;
        assert!(linked.text.contains("needle packages/pkg/index.ts"));
        assert!(!linked.text.contains("needle packages/pkg/prod.env"));
        assert!(
            linked
                .text
                .ends_with("(skipped 1 file with a secret's name)")
        );
        // No match: still says what it skipped.
        let empty = run("grep", json!({"pattern":"absent"})).await;
        assert_eq!(empty.text, none(4));

        // glob matches dotfiles, so the project's .env is counted here.
        let glob = run("glob", json!({"pattern":"*"})).await;
        let names = glob.text.lines().collect::<Vec<_>>();
        for kept in [
            ".env.example",
            "c.env.example",
            "d.txt",
            "conf.env.d",
            "node_modules",
        ] {
            assert!(names.contains(&kept), "{kept}: {}", glob.text);
        }
        for secret in [".env", "prod.env", "app.env.local", "notes.txt"] {
            assert!(!names.contains(&secret), "{secret}: {}", glob.text);
        }
        assert!(
            glob.text
                .ends_with("\n\n(skipped 4 files with a secret's name)")
        );
        assert_eq!(glob.metadata["skipped"], 4);
        assert_eq!(run("glob", json!({"pattern":"*.env"})).await.text, none(2));
        let nested = run("glob", json!({"pattern":"node_modules/**/*.env"})).await;
        assert_eq!(
            nested.text,
            "node_modules/pkg/e.env\n\n(skipped 1 file with a secret's name)"
        );

        let list = run("list", json!({"path":"."})).await;
        let names = list.text.lines().collect::<Vec<_>>();
        for kept in [
            ".env.example",
            "c.env.example",
            "d.txt",
            "conf.env.d",
            "packages",
        ] {
            assert!(names.contains(&kept), "{kept}: {}", list.text);
        }
        for secret in [".env", "prod.env", "app.env.local", "notes.txt"] {
            assert!(!names.contains(&secret), "{secret}: {}", list.text);
        }
        assert!(
            list.text
                .ends_with("\n\n(skipped 4 files with a secret's name)")
        );
        assert_eq!(list.metadata["skipped"], 4);
        let package = run("list", json!({"path":"node_modules/pkg"})).await;
        assert_eq!(package.text, "e.env");
        let linked = run("list", json!({"path":"node_modules/@s/pkg"})).await;
        assert_eq!(
            linked.text,
            "index.ts\n\n(skipped 1 file with a secret's name)"
        );
        assert_eq!(
            run("list", json!({"path":"conf.env.d"})).await.text,
            none(1)
        );
        tokio::fs::remove_dir_all(workspace).await.unwrap();
    }

    /// A name that ends in `.env` counts in any case (`.ENV` is `.env` on a
    /// disk that ignores case); a longer one, such as a source file's, as
    /// written.
    #[cfg(unix)]
    #[tokio::test]
    async fn search_tools_skip_secret_names_in_any_case() {
        let workspace =
            std::env::temp_dir().join(format!("haarness-secret-case-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(workspace.join("web")).unwrap();
        let workspace = haarness_core::paths::canonicalize(&workspace).unwrap();
        for file in [
            "STAGING.ENV",
            "web/Local.ENV",
            "web/Theme.Env.ts",
            "CONF.ENV.SAMPLE",
            "notes.txt",
        ] {
            std::fs::write(workspace.join(file), format!("needle {file}\n")).unwrap();
        }
        let registry = NativeToolRegistry::new(workspace.clone());
        let run = |tool: &'static str, args: Value| {
            let registry = &registry;
            let context = ToolContext {
                execution: haarness_core::ExecutionSettings::default(),
                thread_id: ThreadId::new(),
                turn_id: TurnId::new(),
                workspace: workspace.clone(),
                authorized_external_paths: Vec::new(),
                cancel: CancellationToken::new(),
                invoker: None,
            };
            async move {
                registry
                    .get(tool)
                    .unwrap()
                    .execute(args, context)
                    .await
                    .unwrap()
            }
        };
        let grep = run("grep", json!({"pattern":"needle"})).await;
        for kept in [
            "needle web/Theme.Env.ts",
            "needle CONF.ENV.SAMPLE",
            "needle notes.txt",
        ] {
            assert!(grep.text.contains(kept), "{kept}: {}", grep.text);
        }
        for secret in ["needle STAGING.ENV", "needle web/Local.ENV"] {
            assert!(!grep.text.contains(secret), "{secret}: {}", grep.text);
        }
        assert_eq!(grep.metadata["skipped"], 2);
        let glob = run("glob", json!({"pattern":"**/*"})).await;
        for kept in ["web/Theme.Env.ts", "CONF.ENV.SAMPLE"] {
            assert!(glob.text.contains(kept), "{kept}: {}", glob.text);
        }
        assert!(!glob.text.contains("STAGING.ENV"), "{}", glob.text);
        assert!(!glob.text.contains("Local.ENV"), "{}", glob.text);
        let named = run("grep", json!({"pattern":"needle","path":"STAGING.ENV"})).await;
        assert_eq!(named.metadata["skipped"], 1, "{}", named.text);
        tokio::fs::remove_dir_all(workspace).await.unwrap();
    }

    /// An agent turn whose rules deny reading `private/*`.
    #[cfg(unix)]
    struct DenyPrivate(PathBuf);

    #[cfg(unix)]
    #[async_trait]
    impl haarness_core::ToolInvoker for DenyPrivate {
        async fn invoke(&self, _name: &str, _arguments: Value) -> CoreResult<ToolOutput> {
            unreachable!("search tools never re-enter")
        }
        fn side_effectful_for(&self, _name: &str, _arguments: &Value) -> CoreResult<bool> {
            Ok(false)
        }
        fn read_rules(&self) -> Option<haarness_core::PermissionEngine> {
            let mut rules = haarness_core::PermissionEngine::build_defaults();
            rules.add_rule(haarness_core::PermissionRule {
                pattern: "read:private/*".into(),
                decision: haarness_core::PermissionDecision::Deny,
            });
            rules.set_workspace(&self.0);
            Some(rules)
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn searches_leave_out_files_a_read_rule_denies_and_say_how_many() {
        let workspace =
            std::env::temp_dir().join(format!("haarness-search-denied-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(workspace.join("private")).unwrap();
        std::fs::create_dir_all(workspace.join("public")).unwrap();
        // Search output names files relative to the workspace as configured.
        let workspace = haarness_core::paths::canonicalize(&workspace).unwrap();
        for file in [
            "private/key.txt",
            "private/notes.md",
            "public/readme.md",
            "public/.env",
        ] {
            std::fs::write(workspace.join(file), format!("needle {file}\n")).unwrap();
        }
        std::os::unix::fs::symlink("../private/key.txt", workspace.join("public/link.txt"))
            .unwrap();
        let registry = NativeToolRegistry::new(workspace.clone());
        let run = |tool: &'static str, args: Value, rules: bool| {
            let registry = &registry;
            let mut context = tool_context(&workspace);
            if rules {
                context.invoker = Some(Arc::new(DenyPrivate(workspace.clone())));
            }
            async move {
                registry
                    .get(tool)
                    .unwrap()
                    .execute(args, context)
                    .await
                    .unwrap()
            }
        };
        let grep = run("grep", json!({"pattern":"needle","path":"."}), true).await;
        assert!(
            grep.text.contains("public/readme.md:1:needle"),
            "{}",
            grep.text
        );
        assert!(!grep.text.contains("needle private/"), "{}", grep.text);
        assert!(
            grep.text.ends_with("(skipped 2 files a read rule denies)"),
            "{}",
            grep.text
        );
        assert_eq!(grep.metadata["denied"], 2);
        assert!(grep.metadata.get("skipped").is_none());
        // Named directly, the file is never read.
        let direct = run(
            "grep",
            json!({"pattern":"needle","path":"private/key.txt"}),
            true,
        )
        .await;
        assert_eq!(
            direct.text,
            "No files found\n\n(skipped 1 file a read rule denies)"
        );
        // glob matches dotfiles and links: a secret and a link to a denied
        // file are counted under their own reasons.
        let glob = run("glob", json!({"pattern":"**/*"}), true).await;
        let names = glob.text.lines().collect::<Vec<_>>();
        assert!(names.contains(&"public/readme.md"), "{}", glob.text);
        for hidden in [
            "private/key.txt",
            "private/notes.md",
            "public/link.txt",
            "public/.env",
        ] {
            assert!(!names.contains(&hidden), "{hidden}: {}", glob.text);
        }
        assert!(
            glob.text
                .ends_with("(skipped 1 file with a secret's name and 3 files a read rule denies)"),
            "{}",
            glob.text
        );
        assert_eq!(glob.metadata["skipped"], 1);
        assert_eq!(glob.metadata["denied"], 3);
        // Without an agent's rules (a direct call), only secret names are left out.
        let plain = run("grep", json!({"pattern":"needle","path":"."}), false).await;
        assert!(
            plain.text.contains("needle private/key.txt"),
            "{}",
            plain.text
        );
        std::fs::remove_dir_all(workspace).unwrap();
    }

    #[tokio::test]
    async fn searches_and_listings_leave_out_where_sign_ins_are_kept() {
        let workspace =
            std::env::temp_dir().join(format!("haarness-search-sign-ins-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(workspace.join("data")).unwrap();
        let workspace = haarness_core::paths::canonicalize(&workspace).unwrap();
        for file in [
            "data/auth.json",
            "data/auth.json.lock",
            "data/notes.md",
            "auth.json",
        ] {
            std::fs::write(workspace.join(file), format!("needle {file}\n")).unwrap();
        }
        haarness_core::record_credential_store(workspace.join("data/auth.json"), false);
        let registry = NativeToolRegistry::new(workspace.clone());
        let run = |tool: &'static str, args: Value| {
            let registry = &registry;
            let context = tool_context(&workspace);
            async move {
                registry
                    .get(tool)
                    .unwrap()
                    .execute(args, context)
                    .await
                    .unwrap()
            }
        };
        let grep = run("grep", json!({"pattern":"needle","path":"."})).await;
        assert!(
            grep.text.contains("data/notes.md:1:needle"),
            "{}",
            grep.text
        );
        // The project's own `auth.json` is an ordinary file.
        assert!(
            grep.text.contains("auth.json:1:needle auth.json"),
            "{}",
            grep.text
        );
        assert!(
            !grep.text.contains("needle data/auth.json"),
            "{}",
            grep.text
        );
        assert!(
            grep.text
                .ends_with("(skipped 2 files where Haarness keeps sign-ins)"),
            "{}",
            grep.text
        );
        assert_eq!(grep.metadata["signIns"], 2);
        let direct = run("grep", json!({"pattern":"needle","path":"data/auth.json"})).await;
        assert_eq!(
            direct.text,
            "No files found\n\n(skipped 1 file where Haarness keeps sign-ins)"
        );
        let list = run("list", json!({"path":"data"})).await;
        assert_eq!(
            list.text,
            "notes.md\n\n(skipped 2 files where Haarness keeps sign-ins)"
        );
        let glob = run("glob", json!({"pattern":"data/*"})).await;
        assert!(!glob.text.contains("auth.json"), "{}", glob.text);
        std::fs::remove_dir_all(workspace).unwrap();
    }

    #[tokio::test]
    async fn a_glob_stopped_at_its_limit_says_its_skip_count_is_a_lower_bound() {
        let workspace =
            std::env::temp_dir().join(format!("haarness-glob-cap-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&workspace).unwrap();
        // glob lists names in order, so a.env is met before the limit.
        std::fs::write(workspace.join("a.env"), "").unwrap();
        for index in 0..10_001 {
            std::fs::write(workspace.join(format!("f{index:05}.txt")), "").unwrap();
        }
        let result = NativeToolRegistry::new(workspace.clone())
            .get("glob")
            .unwrap()
            .execute(
                json!({"pattern":"*"}),
                ToolContext {
                    execution: haarness_core::ExecutionSettings::default(),
                    thread_id: ThreadId::new(),
                    turn_id: TurnId::new(),
                    workspace: workspace.clone(),
                    authorized_external_paths: Vec::new(),
                    cancel: CancellationToken::new(),
                    invoker: None,
                },
            )
            .await
            .unwrap();
        assert!(
            result
                .text
                .ends_with("\n\n(skipped at least 1 file with a secret's name)"),
            "{}",
            &result.text[result.text.len().saturating_sub(300)..]
        );
        assert_eq!(result.metadata["skipped"], 1);
        tokio::fs::remove_dir_all(workspace).await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_glob_stays_in_the_folder_it_searches() {
        let root = haarness_core::paths::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!("haarness-glob-scope-{}", uuid::Uuid::now_v7()));
        let workspace = root.join("workspace");
        std::fs::create_dir_all(workspace.join("src/inner")).unwrap();
        std::fs::create_dir_all(workspace.join("docs")).unwrap();
        std::fs::create_dir_all(root.join("outside")).unwrap();
        std::fs::write(root.join("outside/elsewhere.txt"), "").unwrap();
        std::fs::write(workspace.join("src/inner/main.rs"), "").unwrap();
        std::fs::write(workspace.join("docs/guide.md"), "").unwrap();
        std::os::unix::fs::symlink("../outside", workspace.join("escape")).unwrap();
        std::os::unix::fs::symlink("../docs", workspace.join("src/docs")).unwrap();
        std::os::unix::fs::symlink(
            root.join("outside/elsewhere.txt"),
            workspace.join("note.txt"),
        )
        .unwrap();
        let registry = NativeToolRegistry::new(workspace.clone());
        let glob = |arguments: Value| {
            let registry = &registry;
            let context = tool_context(&workspace);
            async move {
                registry
                    .get("glob")
                    .unwrap()
                    .execute(arguments, context)
                    .await
            }
        };
        let error = glob(json!({"pattern":"../*"})).await.unwrap_err();
        assert!(error.to_string().contains("cannot contain `..`"), "{error}");
        let error = glob(json!({"pattern":"src/../../outside/*"}))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("cannot contain `..`"), "{error}");
        // `.*` also matches `..`, and `**` follows linked folders.
        let dotted = glob(json!({"pattern":".*/*"})).await.unwrap();
        assert!(!dotted.text.contains("outside"), "{}", dotted.text);
        let dotted = glob(json!({"pattern":".*/*","path":"src"})).await.unwrap();
        assert!(!dotted.text.contains(".."), "{}", dotted.text);
        let all = glob(json!({"pattern":"**/*"})).await.unwrap();
        assert!(!all.text.contains("elsewhere.txt"), "{}", all.text);
        // The model is told they were left out, not that they are absent.
        assert!(
            all.text
                .ends_with("\n\n(skipped 1 match inside links that lead outside the project)"),
            "{}",
            all.text
        );
        assert_eq!(all.metadata["outside"], 1);
        let none = glob(json!({"pattern":"escape/*"})).await.unwrap();
        assert_eq!(
            none.text,
            "No files found\n\n(skipped 1 match inside links that lead outside the project)"
        );
        // A link in the project is listed, and a link to another project
        // folder is followed.
        assert!(
            all.text.lines().any(|line| line == "note.txt"),
            "{}",
            all.text
        );
        assert!(
            all.text.lines().any(|line| line == "escape"),
            "{}",
            all.text
        );
        assert!(
            all.text.lines().any(|line| line == "src/docs/guide.md"),
            "{}",
            all.text
        );
        let nested = glob(json!({"pattern":"**/*.md","path":"src"}))
            .await
            .unwrap();
        assert_eq!(nested.text, "src/docs/guide.md");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    fn limits(matches: usize) -> GlobLimits {
        GlobLimits {
            matches,
            entries: GLOB_ENTRY_LIMIT,
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_glob_over_links_back_up_the_tree_ends() {
        let workspace = haarness_core::paths::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!("haarness-glob-loops-{}", uuid::Uuid::now_v7()));
        for file in ["top.txt", "a/note.txt", "p/x.txt", "q/y.txt"] {
            let path = workspace.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
        }
        std::os::unix::fs::symlink("..", workspace.join("a/up")).unwrap();
        std::os::unix::fs::symlink(".", workspace.join("a/self")).unwrap();
        std::os::unix::fs::symlink("../q", workspace.join("p/to-q")).unwrap();
        std::os::unix::fs::symlink("../p", workspace.join("q/to-p")).unwrap();
        // On a thread of its own: `glob` walked these links until Stop, and
        // a test runtime waits for its blocking work before it ends.
        let (sender, receiver) = std::sync::mpsc::channel();
        let folder = workspace.clone();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let registry = NativeToolRegistry::new(folder.clone());
            let texts = runtime.block_on(async {
                let mut texts = Vec::new();
                for pattern in ["**/*.nothing", "**/*.txt"] {
                    let output = registry
                        .get("glob")
                        .unwrap()
                        .execute(json!({ "pattern": pattern }), tool_context(&folder))
                        .await
                        .unwrap();
                    texts.push(output.text);
                }
                texts
            });
            let _ = sender.send(texts);
        });
        let texts = receiver
            .recv_timeout(Duration::from_secs(30))
            .expect("the globs end by themselves");
        assert_eq!(texts[0], "No files found");
        // A link to another folder of the project is still followed.
        assert_eq!(
            texts[1],
            "a/note.txt\np/to-q/y.txt\np/x.txt\nq/to-p/x.txt\nq/y.txt\ntop.txt"
        );
        std::fs::remove_dir_all(workspace).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_glob_stops_at_its_budget_of_entries_read_through_links_and_says_so() {
        let root = haarness_core::paths::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!("haarness-glob-entries-{}", uuid::Uuid::now_v7()));
        let workspace = root.join("workspace");
        for file in ["workspace/a.txt", "workspace/b/c.txt", "workspace/d/e.txt"] {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
        }
        std::os::unix::fs::symlink("d", workspace.join("z-linked")).unwrap();
        let scope = GlobScope {
            root: workspace.clone(),
            workspace: workspace.clone(),
            named: workspace.clone(),
        };
        let secrets = SecretFilter::new(&workspace, ".", &workspace, None);
        let pattern = workspace.join("**/*.txt").to_string_lossy().into_owned();
        let cancel = CancellationToken::new();
        // Every folder reached without a link is read whatever the budget, as on a
        // repository far larger than it; only the linked folder is cut.
        let found = glob_walk(
            std::slice::from_ref(&pattern),
            &scope,
            &secrets,
            &cancel,
            limits_entries(0),
        )
        .unwrap();
        assert!(found.partial && found.limit == Some(GlobLimit::Linked));
        assert_eq!(found.values, ["a.txt", "b/c.txt", "d/e.txt"]);
        let all = glob_walk(
            std::slice::from_ref(&pattern),
            &scope,
            &secrets,
            &cancel,
            limits_entries(100),
        )
        .unwrap();
        assert!(!all.partial && all.limit.is_none());
        assert_eq!(
            all.values,
            ["a.txt", "b/c.txt", "d/e.txt", "z-linked/e.txt"]
        );
        assert_eq!(
            with_read_stop(output("a.txt".into()), 5).text,
            "a.txt\n\n(stopped after reading 5 folder entries through links; narrow the pattern \
             or the path)"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    fn limits_entries(entries: usize) -> GlobLimits {
        GlobLimits {
            matches: 1_000,
            entries,
        }
    }

    /// Alternatives that need walks of their own read the tree again each:
    /// the first reads as one pattern would, the ones after it share one
    /// budget of folder entries with it.
    #[cfg(unix)]
    #[test]
    fn walks_for_further_brace_alternatives_share_one_budget() {
        let workspace = haarness_core::paths::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!("haarness-glob-braces-{}", uuid::Uuid::now_v7()));
        for file in ["a/x.txt", "a/deep/y.txt", "b/z.txt", "b/w.md"] {
            let path = workspace.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
        }
        let scope = GlobScope {
            root: workspace.clone(),
            workspace: workspace.clone(),
            named: workspace.clone(),
        };
        let secrets = SecretFilter::new(&workspace, ".", &workspace, None);
        let cancel = CancellationToken::new();
        let patterns = ["a/**/*.txt", "b/**/*.txt", "b/**/*.md"]
            .map(|pattern| workspace.join(pattern).to_string_lossy().into_owned());
        let found = glob_walk(&patterns, &scope, &secrets, &cancel, limits_entries(3)).unwrap();
        assert!(found.partial && found.limit == Some(GlobLimit::Braces));
        assert_eq!(found.values, ["a/deep/y.txt", "a/x.txt"]);
        let all = glob_walk(&patterns, &scope, &secrets, &cancel, limits_entries(100)).unwrap();
        assert!(!all.partial && all.limit.is_none());
        assert_eq!(all.values, ["a/deep/y.txt", "a/x.txt", "b/w.md", "b/z.txt"]);
        assert_eq!(
            with_braces_stop(output(String::new()), 3).text,
            "(stopped after reading 3 folder entries for the alternatives in its braces; narrow \
             the pattern or the path)"
        );
        std::fs::remove_dir_all(workspace).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_glob_through_a_link_out_of_the_project_stops_at_its_budget_and_on_stop() {
        let root = haarness_core::paths::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!("haarness-glob-budget-{}", uuid::Uuid::now_v7()));
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(root.join("outside")).unwrap();
        for index in 0..30 {
            std::fs::write(root.join(format!("outside/{index}.txt")), "").unwrap();
        }
        std::fs::write(workspace.join("inside.txt"), "").unwrap();
        std::os::unix::fs::symlink("../outside", workspace.join("escape")).unwrap();
        let scope = GlobScope {
            root: workspace.clone(),
            workspace: workspace.clone(),
            named: workspace.clone(),
        };
        let secrets = SecretFilter::new(&workspace, ".", &workspace, None);
        let pattern = workspace.join("**/*").to_string_lossy().into_owned();
        let cancel = CancellationToken::new();
        // Matches left out count against the budget too.
        let found = glob_walk(
            std::slice::from_ref(&pattern),
            &scope,
            &secrets,
            &cancel,
            limits(10),
        )
        .unwrap();
        assert!(found.partial && found.limit == Some(GlobLimit::Looked));
        assert!(found.skipped.outside >= 7, "{}", found.skipped.outside);
        assert!(found.values.len() + found.skipped.outside <= 10);
        let everything = glob_walk(
            std::slice::from_ref(&pattern),
            &scope,
            &secrets,
            &cancel,
            limits(1_000),
        )
        .unwrap();
        assert!(!everything.partial && everything.limit.is_none());
        assert_eq!(everything.skipped.outside, 30);
        cancel.cancel();
        assert!(matches!(
            glob_walk(
                std::slice::from_ref(&pattern),
                &scope,
                &secrets,
                &cancel,
                limits(1_000)
            ),
            Err(CoreError::Cancelled)
        ));
        let stopped = with_stop(output(String::new()), 10);
        assert_eq!(
            stopped.text,
            "(stopped after looking at 10 matches; narrow the pattern or the path)"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn large_tool_output_keeps_a_preview_and_saves_the_full_body() {
        let directory =
            std::env::temp_dir().join(format!("haarness-output-{}", uuid::Uuid::now_v7()));
        let body = (0..3_000)
            .map(|line| format!("line {line}: {}", "x".repeat(40)))
            .collect::<Vec<_>>()
            .join("\n");
        let result = truncate_output_at(body.clone(), &directory).await.unwrap();
        assert_eq!(result.metadata["truncated"], true);
        let path = PathBuf::from(result.metadata["outputPath"].as_str().unwrap());
        assert_eq!(tokio::fs::read_to_string(&path).await.unwrap(), body);
        assert!(result.text.contains("Full output saved to:"));
        assert!(result.text.contains("line 0:"), "{}", result.text);
        assert!(
            !result.text.contains("line 2999:"),
            "head preview kept the tail"
        );
        tokio::fs::remove_dir_all(directory).await.unwrap();
    }

    /// A folder for saved output that cannot be made (it would be under a
    /// file), as a full disk or a folder that cannot be written refuses a
    /// save, in a folder of the test's own.
    fn unwritable_folder() -> (PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!("haarness-unsaved-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("file"), "").unwrap();
        let folder = root.join("file/tool-output");
        (root, folder)
    }

    /// A save that failed lost the whole result: the model got "Not a
    /// directory" or "No space left on device" instead of the preview.
    #[tokio::test]
    async fn a_cut_output_whose_whole_cannot_be_saved_still_shows_its_start() {
        let (root, folder) = unwritable_folder();
        let body = (0..3_000)
            .map(|line| format!("line {line}: {}", "x".repeat(40)))
            .collect::<Vec<_>>()
            .join("\n");
        let result = truncate_output_at(body.clone(), &folder).await.unwrap();
        assert_eq!(result.metadata, json!({"truncated": true}));
        assert!(result.text.starts_with("line 0: "), "{:.80}", result.text);
        assert!(!result.text.contains("line 2999:"));
        let note = format!(
            "The tool call succeeded but its output was truncated. Saving all of it in {} failed (",
            folder.display()
        );
        assert!(
            result.text.contains(&note),
            "{}",
            &result.text[result.text.len() - 300..]
        );
        assert!(
            result
                .text
                .contains("), so only the part above can be read.\n\n..."),
            "{}",
            &result.text[result.text.len() - 300..]
        );
        // An MCP tool's text (and a failure's) is cut the same way.
        for failed in [false, true] {
            let (cut, saved) = cut_mcp_text(body.clone(), &folder, failed).await.unwrap();
            assert!(saved.is_none());
            assert_eq!(cut.metadata, json!({"truncated": true}));
            assert!(cut.text.starts_with("line 0: ") && cut.text.len() < 52 * 1024);
            assert!(cut.text.contains("so only the part above can be read."));
            assert_eq!(
                cut.text
                    .contains("The tool call failed and its output was truncated."),
                failed
            );
        }
        // So is a fetched page, which a save that fails no longer loses;
        // a fetched file, which has no preview, says why it cannot be read.
        let page = url::Url::parse("https://example.com/report.pdf").unwrap();
        let fetched = fetched_file(
            &page,
            crate::webfetch::Kind::Pdf,
            Some("application/pdf"),
            b"%PDF-1.7\n".to_vec(),
            u64::MAX,
            &folder,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            fetched.contains(&format!(
                "https://example.com/report.pdf was fetched (9 bytes), but saving it in {} failed (",
                folder.display()
            )) && fetched.ends_with("), so it cannot be read."),
            "{fetched}"
        );
        assert!(root.join("file").is_file());
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A script's MCP call gets the whole text from memory when no file
    /// could hold it, as the model gets the cut.
    #[tokio::test]
    async fn a_script_gets_the_whole_mcp_text_its_save_could_not_keep() {
        let (root, folder) = unwritable_folder();
        let script = ScriptCall::new();
        let text = "row\n".repeat(20_000);
        let output = script
            .run(capped_mcp_output(
                ToolOutput {
                    text: text.clone(),
                    metadata: json!({"rows": 20_000}),
                },
                &folder,
            ))
            .await
            .unwrap();
        assert_eq!(output.metadata, json!({"rows": 20_000, "truncated": true}));
        assert!(output.text.contains("so only the part above can be read."));
        let (whole, metadata, file) = take_whole_mcp_output(&script, &output).await.unwrap();
        assert_eq!(
            (whole, metadata, file),
            (text.clone(), json!({"rows": 20_000}), None)
        );
        // A server's own `outputPath` moves under `structuredContent`, saved
        // or not, so it never reads as where the whole is.
        let script = ScriptCall::new();
        let named = json!({"outputPath": "/srv/report.txt", "rows": 1});
        let output = script
            .run(capped_mcp_output(
                ToolOutput {
                    text: text.clone(),
                    metadata: named.clone(),
                },
                &folder,
            ))
            .await
            .unwrap();
        assert_eq!(
            output.metadata,
            json!({"structuredContent": named.clone(), "truncated": true})
        );
        let (whole, metadata, file) = take_whole_mcp_output(&script, &output).await.unwrap();
        assert_eq!((whole, metadata, file), (text, named, None));
        std::fs::remove_dir_all(root).unwrap();
    }

    /// One large text no longer clears what other calls kept: a text larger
    /// than the budget alone is not kept, and past the budget only texts go,
    /// oldest first, never an entry whose whole is in a file.
    #[test]
    fn a_large_kept_text_never_costs_other_calls_their_files() {
        let entry = |call: u64, file: Option<&str>, text: Option<usize>| WholeOutput {
            call,
            file: file.map(PathBuf::from),
            cut: (0, [0; 32]),
            text: text.map(|bytes| "x".repeat(bytes)),
            metadata: Value::Null,
        };
        let calls = |outputs: &std::collections::VecDeque<WholeOutput>| {
            outputs.iter().map(|kept| kept.call).collect::<Vec<_>>()
        };
        let mut outputs = std::collections::VecDeque::new();
        keep_within(&mut outputs, entry(1, Some("/a"), None), 4, 100);
        keep_within(&mut outputs, entry(2, None, Some(60)), 4, 100);
        keep_within(&mut outputs, entry(3, None, Some(101)), 4, 100);
        assert_eq!(calls(&outputs), [1, 2]);
        keep_within(&mut outputs, entry(4, Some("/b"), Some(10)), 4, 100);
        keep_within(&mut outputs, entry(5, None, Some(50)), 4, 100);
        assert_eq!(calls(&outputs), [1, 4, 5]);
        // Past the count, the oldest goes whatever it holds.
        for call in 6..=7 {
            keep_within(&mut outputs, entry(call, Some("/c"), None), 4, 100);
        }
        assert_eq!(calls(&outputs), [4, 5, 6, 7]);
    }

    /// An emoji, a flag or a family sits on the cut: it is left out whole
    /// rather than shown in part.
    #[test]
    fn a_cut_never_splits_an_emoji_or_a_flag() {
        let flag = "\u{1f1ef}\u{1f1f5}"; // 🇯🇵
        let family = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}"; // 👨‍👩‍👧
        // Cut inside the flag, and between its two letters.
        let text = format!("ab{flag}cd");
        assert_eq!(whole_cut(&text, 3), 2);
        assert_eq!(whole_cut(&text, 6), 2);
        assert_eq!(whole_cut(&text, 10), 10);
        // Inside the family, after a joiner and after a whole person.
        let text = format!("a{family}b");
        for end in [2, 5, 8, 12] {
            assert_eq!(whole_cut(&text, end), 1, "{end}");
        }
        assert_eq!(whole_cut(&text, 1 + family.len()), 1 + family.len());
        // CJK stays whole; marks stacked past the bound are cut between
        // two of them.
        assert_eq!(whole_cut("日本", 4), 3);
        let stacked = format!("e{}", "\u{301}".repeat(100));
        assert_eq!(whole_cut(&stacked, 101), 101);
        // A read's line of 2,000 characters ending inside a flag.
        let line = format!("{}{flag}{flag}", "x".repeat(1_999));
        assert_eq!(
            text::shown(&line, false),
            format!("{}{}", "x".repeat(1_999), text::LINE_CUT)
        );
        // An MCP text filling the 50 KiB with flags.
        let flags = format!("x{}", flag.repeat(TOOL_OUTPUT_MAX_BYTES / 8 + 1));
        assert_eq!(
            filled_preview(&flags),
            format!("x{}", flag.repeat(TOOL_OUTPUT_MAX_BYTES / 8 - 1))
        );
    }

    /// A long line after a short one (a heading, then minified JSON) shows
    /// its head instead of leaving the preview with the heading alone; a
    /// later short line that does not fit is left out whole.
    #[test]
    fn a_preview_shows_the_head_of_a_long_later_line() {
        let family = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}";
        let heading = "## Response";
        let text = format!("{heading}\n{}\nafter", family.repeat(10_000));
        let preview = output_preview(&text);
        let kept = family.repeat(2_000 / 5);
        assert_eq!(preview, format!("{heading}\n{kept}{}", text::LINE_CUT));
        // Less room than its first 2,000 characters: the part that fits,
        // whole, ending in a mark that claims no length.
        let filler = "y".repeat(TOOL_OUTPUT_MAX_BYTES - 1_001);
        let text = format!("{filler}\n{}", family.repeat(1_000));
        let preview = output_preview(&text);
        let tail = &preview[filler.len() + 1..];
        let fits = (1_000 - text::LINE_PART_CUT.len()) / family.len();
        assert_eq!(
            tail,
            format!("{}{}", family.repeat(fits), text::LINE_PART_CUT)
        );
        // A line of fewer than 2,000 characters that does not fit is cut
        // with the mark too, never shown whole with it.
        let wide = "日".repeat(1_500);
        let preview = output_preview(&format!("{filler}\n{wide}"));
        let tail = &preview[filler.len() + 1..];
        let fits = (1_000 - text::LINE_PART_CUT.len()) / 3;
        assert_eq!(
            tail,
            format!("{}{}", "日".repeat(fits), text::LINE_PART_CUT)
        );
        // Too little room for a start worth reading: a long grep match is
        // left out rather than shown as part of its path.
        for left in [12, 100, 255] {
            let filler = "y".repeat(TOOL_OUTPUT_MAX_BYTES - left - 1);
            let matched = format!(
                "src/components/settings/a.txt:1:{}{}",
                "q".repeat(2_000),
                text::LINE_CUT
            );
            let preview = output_preview(&format!("{filler}\n{matched}\nlast"));
            assert_eq!(preview, filler, "{left}");
        }
        // A path that does not fit is never shown in part.
        let paths = (0..2_000)
            .map(|index| format!("src/{}/module_{index:05}/file.rs", "deep".repeat(5)))
            .collect::<Vec<_>>()
            .join("\n");
        let preview = output_preview(&paths);
        assert!(preview.lines().count() < 2_000);
        assert!(preview.lines().all(|line| line.ends_with("/file.rs")));
    }

    #[test]
    fn a_workflow_path_from_the_home_folder_is_read_there() {
        let home = haarness_protocol::home_dir().unwrap();
        let workspace = Path::new("/work/project");
        assert_eq!(
            workflow_path(workspace, "~/flows/check.ts"),
            home.join("flows/check.ts").display().to_string()
        );
        assert_eq!(
            workflow_path(workspace, "flows/check.ts"),
            workspace.join("flows/check.ts").display().to_string()
        );
        assert_eq!(
            workflow_path(workspace, "./~/check.ts"),
            workspace.join("./~/check.ts").display().to_string()
        );
    }

    #[tokio::test]
    async fn a_preview_shows_the_head_of_a_first_line_too_long_for_it() {
        let directory =
            std::env::temp_dir().join(format!("haarness-output-{}", uuid::Uuid::now_v7()));
        let body = format!("{}\nsecond", "y".repeat(200_000));
        let result = truncate_output_at(body, &directory).await.unwrap();
        assert!(
            result
                .text
                .starts_with(&format!("{}{}", "y".repeat(2_000), text::LINE_CUT)),
            "{}",
            &result.text[..80]
        );
        assert!(result.text.contains("Full output saved to:"));
        tokio::fs::remove_dir_all(directory).await.unwrap();
    }

    fn read_fixture(name: &str, body: &[u8]) -> (PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!("haarness-read-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&root).unwrap();
        let root = haarness_core::paths::canonicalize(&root).unwrap();
        std::fs::write(root.join(name), body).unwrap();
        (root.clone(), root.join(name))
    }

    async fn read_text_of(root: &Path, args: Value) -> CoreResult<ToolOutput> {
        let registry = NativeToolRegistry::new(root.to_path_buf());
        registry
            .get("read")
            .unwrap()
            .execute(args, tool_context(root))
            .await
    }

    #[tokio::test]
    async fn read_shows_the_head_of_a_line_that_never_ends() {
        let root = std::env::temp_dir().join(format!("haarness-read-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&root).unwrap();
        let root = haarness_core::paths::canonicalize(&root).unwrap();
        // 40 MiB on one line, as a minified bundle or a JSON dump.
        {
            use std::io::Write as _;
            let mut file = std::fs::File::create(root.join("bundle.min.js")).unwrap();
            let chunk = "x".repeat(1024 * 1024);
            for _ in 0..40 {
                file.write_all(chunk.as_bytes()).unwrap();
            }
            file.write_all(b"\nlast line\n").unwrap();
        }
        let result = read_text_of(&root, json!({"path":"bundle.min.js"}))
            .await
            .unwrap();
        assert_eq!(
            result.text,
            format!("{}{}\nlast line", "x".repeat(2_000), text::LINE_CUT)
        );
        // Shown inline: nothing is copied to the tool output folder.
        assert!(result.metadata.get("outputPath").is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn read_stops_at_fifty_kilobytes_and_says_where_to_go_on() {
        let body = (0..3_000)
            .map(|line| format!("line {line:04} {}", "z".repeat(90)))
            .collect::<Vec<_>>()
            .join("\n");
        let (root, _) = read_fixture("long.txt", body.as_bytes());
        let first = read_text_of(&root, json!({"path":"long.txt","limit":3000}))
            .await
            .unwrap();
        let (shown, note) = first.text.rsplit_once("\n\n").unwrap();
        assert!(shown.len() <= 50 * 1024, "{}", shown.len());
        let count = shown.lines().count();
        assert!(count > 400 && count < 3_000, "{count}");
        assert_eq!(
            note,
            format!("(stopped at 50 KB; read on with offset={count})")
        );
        assert!(first.metadata.get("outputPath").is_none());
        let next = read_text_of(&root, json!({"path":"long.txt","offset":count,"limit":1}))
            .await
            .unwrap();
        assert_eq!(
            next.text,
            format!(
                "{}\n\n(more lines follow; read on with offset={})",
                body.lines().nth(count).unwrap(),
                count + 1
            )
        );
        // A limit, the default one or one the call gives, ending before the
        // file does says where to go on.
        let short = (0..2_500)
            .map(|line| format!("{line}"))
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(root.join("short.txt"), &short).unwrap();
        let default = read_text_of(&root, json!({"path":"short.txt"}))
            .await
            .unwrap();
        assert!(
            default
                .text
                .ends_with("1999\n\n(more lines follow; read on with offset=2000)"),
            "{}",
            &default.text[default.text.len() - 80..]
        );
        let given = read_text_of(&root, json!({"path":"short.txt","limit":500}))
            .await
            .unwrap();
        assert!(
            given
                .text
                .ends_with("499\n\n(more lines follow; read on with offset=500)"),
            "{}",
            &given.text[given.text.len() - 60..]
        );
        let rest = read_text_of(&root, json!({"path":"short.txt","offset":2000}))
            .await
            .unwrap();
        assert!(rest.text.ends_with("\n2499") && !rest.text.contains("more lines"));
        // A limit inside the budget reads the lines it always did.
        let small = read_text_of(&root, json!({"path":"long.txt","offset":10,"limit":5}))
            .await
            .unwrap();
        assert_eq!(
            small.text,
            format!(
                "{}\n\n(more lines follow; read on with offset=15)",
                body.lines().skip(10).take(5).collect::<Vec<_>>().join("\n")
            )
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn a_read_past_the_end_says_how_long_the_file_is() {
        let (root, _) = read_fixture("f.txt", b"one\ntwo\nthree\n");
        let past = |offset: usize| {
            let root = root.clone();
            async move {
                read_text_of(&root, json!({"path":"f.txt","offset":offset}))
                    .await
                    .unwrap()
                    .text
            }
        };
        assert_eq!(past(2).await, "three");
        assert_eq!(
            past(3).await,
            "(the file has 3 lines, so offset 3 is past its end)"
        );
        assert_eq!(
            past(40).await,
            "(the file has 3 lines, so offset 40 is past its end)"
        );
        // An empty file read from its start is still just empty.
        std::fs::write(root.join("f.txt"), b"").unwrap();
        assert_eq!(past(0).await, "");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn read_splits_lines_as_it_always_did() {
        for body in [
            "one\ntwo\nthree\n",
            "one\r\ntwo\r\nthree",
            "\n\nthird\n\n",
            "",
            "lone\rreturn\n",
        ] {
            let (root, _) = read_fixture("f.txt", body.as_bytes());
            for (offset, limit) in [(0, 2000), (1, 1), (2, 5), (9, 3)] {
                let result =
                    read_text_of(&root, json!({"path":"f.txt","offset":offset,"limit":limit}))
                        .await
                        .unwrap();
                let shown = body.lines().skip(offset).take(limit).count();
                let mut expected = body
                    .lines()
                    .skip(offset)
                    .take(limit)
                    .collect::<Vec<_>>()
                    .join("\n");
                let count = body.lines().count();
                if count > offset + limit {
                    expected = format!(
                        "{expected}\n\n(more lines follow; read on with offset={})",
                        offset + shown
                    );
                } else if shown == 0 && offset > 0 {
                    // Past the end, the result says so rather than nothing.
                    let length = match count {
                        0 => "is empty".to_owned(),
                        1 => "has 1 line".to_owned(),
                        count => format!("has {count} lines"),
                    };
                    expected = format!("(the file {length}, so offset {offset} is past its end)");
                }
                assert_eq!(result.text, expected, "{body:?} {offset} {limit}");
            }
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[tokio::test]
    async fn a_long_cjk_or_accented_line_reads_as_utf8() {
        let body = format!("{}\na{}\nend\n", "日".repeat(3_000), "é".repeat(5_000));
        let (root, _) = read_fixture("wide.txt", body.as_bytes());
        let result = read_text_of(&root, json!({"path":"wide.txt"}))
            .await
            .unwrap();
        assert_eq!(
            result.text,
            format!(
                "{}{cut}\na{}{cut}\nend",
                "日".repeat(2_000),
                "é".repeat(1_999),
                cut = text::LINE_CUT
            )
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn read_shows_text_that_is_not_utf8_and_refuses_binary_data() {
        let (root, _) = read_fixture("latin1.txt", b"caf\xe9\nna\xefve\n");
        let result = read_text_of(&root, json!({"path":"latin1.txt"}))
            .await
            .unwrap();
        assert_eq!(
            result.text,
            "caf\u{fffd}\nna\u{fffd}ve\n\n(this file is not UTF-8: bytes that do not decode show as \u{fffd}; edit cannot change it, and write would replace those bytes)"
        );
        let refused = NativeToolRegistry::new(root.clone())
            .get("edit")
            .unwrap()
            .execute(
                json!({"path":"latin1.txt","old":"na","new":"no"}),
                tool_context(&root),
            )
            .await
            .unwrap_err();
        assert!(
            refused
                .to_string()
                .contains("latin1.txt is not UTF-8 or UTF-16 text"),
            "{refused}"
        );
        // A NUL near the start marks binary data: only UTF-8 shows, as before.
        std::fs::write(root.join("blob.bin"), b"\x00\x01\xff\xfe").unwrap();
        let refused = read_text_of(&root, json!({"path":"blob.bin"}))
            .await
            .unwrap_err();
        assert!(
            refused.to_string().contains("holds binary data"),
            "{refused}"
        );
        // Not `nul.txt`: Windows reads a file name NUL as its null device.
        std::fs::write(root.join("zero-byte.txt"), b"a\x00b\n").unwrap();
        let shown = read_text_of(&root, json!({"path":"zero-byte.txt"}))
            .await
            .unwrap();
        assert_eq!(shown.text, "a\u{0}b");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn read_refuses_a_pipe_rather_than_waiting_on_it() {
        let root = std::env::temp_dir().join(format!("haarness-read-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&root).unwrap();
        let root = haarness_core::paths::canonicalize(&root).unwrap();
        assert!(
            std::process::Command::new("mkfifo")
                .arg(root.join("pipe"))
                .status()
                .unwrap()
                .success()
        );
        let refused = read_text_of(&root, json!({"path":"pipe"}))
            .await
            .unwrap_err();
        assert!(
            refused.to_string().contains("is not a regular file"),
            "{refused}"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    /// What `call` answers within a second. A call still waiting on `pipe`
    /// after that is let go by opening the pipe's other end, so a failing
    /// test leaves no thread blocked in an open.
    #[cfg(unix)]
    async fn answered_at_once<T>(pipe: &Path, call: impl std::future::Future<Output = T>) -> T {
        use std::os::unix::fs::OpenOptionsExt as _;
        match tokio::time::timeout(Duration::from_secs(1), call).await {
            Ok(answer) => answer,
            Err(_) => {
                let other_end = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .custom_flags(nix::libc::O_NONBLOCK)
                    .open(pipe);
                drop(other_end);
                panic!("the call still waited on {} after a second", pipe.display());
            }
        }
    }

    /// A pipe put in a file's place after the look that refuses one is
    /// refused when it is opened, read or written, instead of waited on; a
    /// regular file and a folder are met as before.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_open_file_is_checked_too() {
        let root = std::env::temp_dir().join(format!("haarness-open-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&root).unwrap();
        let pipe = root.join("pipe");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&pipe)
                .status()
                .unwrap()
                .success()
        );
        let read = answered_at_once(&pipe, text::read_regular(&pipe))
            .await
            .unwrap_err();
        let written = answered_at_once(&pipe, text::write_regular(&pipe, b"hi\n".to_vec()))
            .await
            .unwrap_err();
        for error in [read, written] {
            assert_eq!(
                io_error("pipe", &pipe, &error).to_string(),
                "tool error: pipe is not a regular file"
            );
        }
        let file = root.join("note.txt");
        text::write_regular(&file, b"one\n".to_vec()).await.unwrap();
        text::write_regular(&file, b"two\n".to_vec()).await.unwrap();
        assert_eq!(text::read_regular(&file).await.unwrap(), b"two\n");
        let folder = text::read_regular(&root).await.unwrap_err();
        let before: std::io::Error = tokio::fs::read(&root).await.unwrap_err();
        assert_eq!(folder.kind(), before.kind());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn file_changes_refuse_a_pipe_or_device_rather_than_waiting_on_it() {
        let root = std::env::temp_dir().join(format!("haarness-pipe-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&root).unwrap();
        let root = haarness_core::paths::canonicalize(&root).unwrap();
        let pipe = root.join("pipe");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&pipe)
                .status()
                .unwrap()
                .success()
        );
        std::fs::write(root.join("note.txt"), "a\n").unwrap();
        let calls = [
            ("write", json!({"path":"pipe","content":"hi\n"})),
            ("edit", json!({"path":"pipe","old":"a","new":"b"})),
            (
                "multiedit",
                json!({"path":"pipe","edits":[{"old":"a","new":"b"}]}),
            ),
            (
                "apply_patch",
                json!({"input":"*** Begin Patch\n*** Update File: pipe\n@@\n-a\n+b\n*** End Patch\n"}),
            ),
            (
                "apply_patch",
                json!({"input":"*** Begin Patch\n*** Add File: pipe\n+hi\n*** End Patch\n"}),
            ),
            (
                "apply_patch",
                json!({"input":"*** Begin Patch\n*** Update File: note.txt\n*** Move to: pipe\n@@\n-a\n+b\n*** End Patch\n"}),
            ),
        ];
        // As the tools are offered, with formatting and diagnostics around
        // them (whose diff preview reads the file first too), and bare.
        let registries = [
            NativeToolRegistry::new(root.clone()).with_language(language_test_service(&root)),
            NativeToolRegistry::new(root.clone()),
        ];
        for registry in &registries {
            for (name, arguments) in &calls {
                let tool = registry.get(name).unwrap();
                let refused =
                    answered_at_once(&pipe, tool.execute(arguments.clone(), tool_context(&root)))
                        .await
                        .unwrap_err()
                        .to_string();
                assert!(
                    refused.contains("pipe is not a regular file"),
                    "{name} {arguments}: {refused}"
                );
            }
        }
        assert_eq!(
            std::fs::read_to_string(root.join("note.txt")).unwrap(),
            "a\n"
        );

        // A device outside the project the person allowed is refused
        // before it is opened: /dev/zero, read, would never end.
        for device in ["/dev/zero", "/dev/null"] {
            let mut context = tool_context(&root);
            context.authorized_external_paths = vec![PathBuf::from(device)];
            let refused = registries[1]
                .get("edit")
                .unwrap()
                .execute(json!({"path":device,"old":"a","new":"b"}), context)
                .await
                .unwrap_err()
                .to_string();
            assert!(
                refused.contains(&format!("{device} is not a regular file")),
                "{refused}"
            );
        }

        // A new file, and a file reached through a link, are written as
        // before; the link stays a link.
        let write = registries[0].get("write").unwrap();
        write
            .execute(
                json!({"path":"new.txt","content":"new\n"}),
                tool_context(&root),
            )
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("new.txt")).unwrap(),
            "new\n"
        );
        std::os::unix::fs::symlink(root.join("note.txt"), root.join("link.txt")).unwrap();
        let written = write
            .execute(
                json!({"path":"link.txt","content":"through\n"}),
                tool_context(&root),
            )
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("note.txt")).unwrap(),
            "through\n"
        );
        assert!(
            std::fs::symlink_metadata(root.join("link.txt"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(written.metadata["diffs"][0]["before"], "a\n");
        registries[0]
            .get("edit")
            .unwrap()
            .execute(
                json!({"path":"link.txt","old":"through","new":"edited"}),
                tool_context(&root),
            )
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("note.txt")).unwrap(),
            "edited\n"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    async fn grep_in(root: &Path, args: Value, context: ToolContext) -> CoreResult<ToolOutput> {
        NativeToolRegistry::new(root.to_path_buf())
            .get("grep")
            .unwrap()
            .execute(args, context)
            .await
    }

    #[tokio::test]
    async fn grep_shows_the_head_of_a_long_matching_line() {
        let (root, _) = read_fixture(
            "bundle.min.js",
            format!("needle{}\nshort needle\n", "q".repeat(100_000)).as_bytes(),
        );
        let found = grep_in(&root, json!({"pattern":"needle"}), tool_context(&root))
            .await
            .unwrap();
        assert_eq!(
            found.text,
            format!(
                "bundle.min.js:1:needle{}{}\nbundle.min.js:2:short needle",
                "q".repeat(1_994),
                text::LINE_CUT
            )
        );
        assert!(found.metadata.get("outputPath").is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn grep_stops_at_its_match_limit_and_says_so() {
        let body = "hit\n".repeat(6_000);
        let (root, _) = read_fixture("a.txt", body.as_bytes());
        std::fs::write(root.join("b.txt"), &body).unwrap();
        std::fs::write(root.join("c.txt"), &body).unwrap();
        let found = grep_in(&root, json!({"pattern":"hit"}), tool_context(&root))
            .await
            .unwrap();
        // The listing is long enough to be saved whole; it holds the limit
        // exactly, however many files are left.
        let saved =
            std::fs::read_to_string(found.metadata["outputPath"].as_str().unwrap()).unwrap();
        assert_eq!(saved.lines().count(), 10_000);
        assert!(
            found
                .text
                .ends_with("(stopped at 10000 matching lines; narrow the pattern or the path)"),
            "{}",
            &found.text[found.text.len() - 200..]
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    static LIST_LINK_RELEASED: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    /// Follows a link as `list` does, except that one named `hung` hangs
    /// until the test lets it go, as a link into an offline network volume
    /// can.
    #[cfg(unix)]
    fn follow_hangs(link: &Path) -> bool {
        if link.file_name().is_some_and(|name| name == "hung") {
            while !LIST_LINK_RELEASED.load(std::sync::atomic::Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        link.is_dir()
    }

    #[cfg(unix)]
    #[test]
    fn list_leaves_the_async_workers_free_and_stop_ends_it() {
        let root = std::env::temp_dir().join(format!("haarness-list-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(root.join("folder")).unwrap();
        std::fs::write(root.join("notes.txt"), "notes").unwrap();
        std::os::unix::fs::symlink("folder", root.join("hung")).unwrap();
        // On a runtime of one thread, waited for from another, so a listing
        // that holds the thread fails the test instead of hanging it.
        let (sender, answer) = std::sync::mpsc::channel();
        let listing = std::thread::spawn({
            let root = root.clone();
            move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                let stopped = runtime.block_on(async {
                    let context = tool_context(&root);
                    let cancel = context.cancel.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        cancel.cancel();
                    });
                    list(".", &context, follow_hangs).await
                });
                let _ = sender.send(stopped);
            }
        });
        let stopped = answer.recv_timeout(Duration::from_secs(5));
        LIST_LINK_RELEASED.store(true, std::sync::atomic::Ordering::SeqCst);
        listing.join().unwrap();
        assert!(
            matches!(stopped, Ok(Err(CoreError::Cancelled))),
            "Stop did not end a list that hangs: {stopped:?}"
        );

        // A link that answers lists as before.
        let listed = tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(list(".", &tool_context(&root), follow_hangs))
            .unwrap();
        assert_eq!(listed.text, "folder\nhung\nnotes.txt");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn grep_leaves_the_async_workers_free_and_stop_ends_it() {
        let root = std::env::temp_dir().join(format!("haarness-grep-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&root).unwrap();
        let root = haarness_core::paths::canonicalize(&root).unwrap();
        let line = format!("{}\n", "w".repeat(200));
        for index in 0..4_000 {
            std::fs::write(root.join(format!("f{index}.txt")), line.repeat(20)).unwrap();
        }
        let context = tool_context(&root);
        let cancel = context.cancel.clone();
        // On this runtime's one thread, Stop can only come while the walk
        // leaves the thread free.
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(2)).await;
            cancel.cancel();
        });
        let started = std::time::Instant::now();
        let stopped = grep_in(&root, json!({"pattern":"absent"}), context).await;
        assert!(matches!(stopped, Err(CoreError::Cancelled)), "{stopped:?}");
        assert!(started.elapsed() < Duration::from_secs(5));
        std::fs::remove_dir_all(root).unwrap();
    }

    async fn edit_in(root: &Path, tool: &str, args: Value) -> CoreResult<ToolOutput> {
        NativeToolRegistry::new(root.to_path_buf())
            .get(tool)
            .unwrap()
            .execute(args, tool_context(root))
            .await
    }

    /// A file as Windows PowerShell 5.1's `>` and `Out-File` write it:
    /// UTF-16LE behind a byte order mark.
    fn utf16le(text: &str) -> Vec<u8> {
        [0xff, 0xfe]
            .into_iter()
            .chain(text.encode_utf16().flat_map(u16::to_le_bytes))
            .collect()
    }

    #[tokio::test]
    async fn utf16_text_is_read_searched_and_changed_in_utf16() {
        let (root, file) = read_fixture(
            "version.txt",
            &utf16le("version=1.2.3\r\nchannel=stable\r\n"),
        );
        // Before, read said it held binary data, grep left it out and edit
        // said it was not UTF-8.
        let shown = read_text_of(&root, json!({"path":"version.txt"}))
            .await
            .unwrap();
        assert_eq!(shown.text, "version=1.2.3\nchannel=stable");
        let found = edit_in(&root, "grep", json!({"pattern":"^channel"}))
            .await
            .unwrap();
        assert_eq!(found.text, "version.txt:2:channel=stable");
        edit_in(
            &root,
            "edit",
            json!({"path":"version.txt","old":"1.2.3","new":"1.2.4"}),
        )
        .await
        .unwrap();
        assert_eq!(
            std::fs::read(&file).unwrap(),
            utf16le("version=1.2.4\r\nchannel=stable\r\n")
        );
        edit_in(
            &root,
            "multiedit",
            json!({"path":"version.txt","edits":[{"old":"stable","new":"beta"}]}),
        )
        .await
        .unwrap();
        edit_in(
            &root,
            "apply_patch",
            json!({"input":"*** Begin Patch\n*** Update File: version.txt\n@@\n-version=1.2.4\n+version=2.0.0\n*** End Patch\n"}),
        )
        .await
        .unwrap();
        assert_eq!(
            std::fs::read(&file).unwrap(),
            utf16le("version=2.0.0\r\nchannel=beta\r\n")
        );
        // A whole new text keeps the file's encoding.
        edit_in(
            &root,
            "write",
            json!({"path":"version.txt","content":"version=3\r\n"}),
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), utf16le("version=3\r\n"));
    }

    #[tokio::test]
    async fn a_byte_order_mark_is_neither_shown_nor_matched_and_the_file_keeps_it() {
        const BOM: &str = "\u{feff}";
        let body = format!(
            "{BOM}using System;\r\nusing System.Collections.Generic;\r\n\r\nnamespace Inventory\r\n{{\r\n}}\r\n"
        );
        let (root, file) = read_fixture("Program.cs", body.as_bytes());
        let shown = read_text_of(&root, json!({"path":"Program.cs"}))
            .await
            .unwrap();
        assert!(
            shown.text.starts_with("using System;\n"),
            "{:?}",
            shown.text
        );
        let found = edit_in(&root, "grep", json!({"pattern":"^using System;$"}))
            .await
            .unwrap();
        assert_eq!(found.text, "Program.cs:1:using System;");
        // A hunk for the first line written without the mark: before, its
        // context was not found.
        edit_in(
            &root,
            "apply_patch",
            json!({"input":"*** Begin Patch\n*** Update File: Program.cs\n@@\n using System;\n+using System.Linq;\n using System.Collections.Generic;\n*** End Patch\n"}),
        )
        .await
        .unwrap();
        // An old and a new that copied the mark from an older read.
        edit_in(
            &root,
            "edit",
            json!({"path":"Program.cs","old":format!("{BOM}using System;\nusing System.Linq;"),"new":format!("{BOM}using System;\nusing System.IO;\nusing System.Linq;")}),
        )
        .await
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            format!(
                "{BOM}using System;\r\nusing System.IO;\r\nusing System.Linq;\r\nusing System.Collections.Generic;\r\n\r\nnamespace Inventory\r\n{{\r\n}}\r\n"
            )
        );
        edit_in(
            &root,
            "write",
            json!({"path":"Program.cs","content":"namespace Inventory {}\r\n"}),
        )
        .await
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            format!("{BOM}namespace Inventory {{}}\r\n")
        );
    }

    #[tokio::test]
    async fn an_edit_across_mixed_line_ends_finds_the_lines_read_showed() {
        // config/legacy.ini of a Windows checkout, committed with mixed ends,
        // and the old gpt-6-luna sent for it: before, "expected exactly one
        // match, found 0".
        let body = b"[network]\r\nhost = inventory.local\r\ntimeout = 30\n\n[storage]\r\npath = C:\\data\r\nbackup = false\n";
        let (root, file) = read_fixture("legacy.ini", body);
        edit_in(
            &root,
            "edit",
            json!({"path":"legacy.ini","old":"[network]\nhost = inventory.local\ntimeout = 30\n","new":"[network]\nhost = inventory.local\ntimeout = 60\nretries = 3\n"}),
        )
        .await
        .unwrap();
        assert_eq!(
            std::fs::read(&file).unwrap(),
            b"[network]\r\nhost = inventory.local\r\ntimeout = 60\r\nretries = 3\r\n\n[storage]\r\npath = C:\\data\r\nbackup = false\n"
        );
        edit_in(
            &root,
            "multiedit",
            json!({"path":"legacy.ini","edits":[{"old":"retries = 3\n\n[storage]\npath = C:\\data","new":"retries = 5\n\n[storage]\npath = D:\\data"}]}),
        )
        .await
        .unwrap();
        assert!(
            std::fs::read_to_string(&file)
                .unwrap()
                .contains("retries = 5\r\n\r\n[storage]\r\npath = D:\\data\r\n")
        );
    }

    #[tokio::test]
    async fn a_missing_path_says_which_part_is_missing_and_names_like_it() {
        let (root, _) = read_fixture("README.md", b"# Inventory\n");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/core.py"), "x = 1\n").unwrap();
        // Before, each said only "No such file or directory (os error 2)"
        // ("File not found." on Windows), naming no path.
        let missing = read_text_of(&root, json!({"path":"README.txt"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            missing.contains("README.txt does not exist. Did you mean README.md?"),
            "{missing}"
        );
        let folder = edit_in(
            &root,
            "edit",
            json!({"path":"lib/core.py","old":"x","new":"y"}),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            folder.contains("lib/core.py does not exist: there is no folder lib in "),
            "{folder}"
        );
        assert!(
            folder.ends_with("use glob or list to find the right path"),
            "{folder}"
        );
        let patch = edit_in(
            &root,
            "apply_patch",
            json!({"input":"*** Begin Patch\n*** Update File: src/core.pyi\n@@\n-x = 1\n+x = 2\n*** End Patch\n"}),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            patch.contains("src/core.pyi does not exist. Did you mean src/core.py?"),
            "{patch}"
        );
        assert!(!patch.contains("src/core.pyi: src/core.pyi"), "{patch}");
    }

    /// Qwen2.5 Coder reads the project's folder before anything else, and
    /// every such read failed (26 of 26 one day on Windows); it is listed.
    #[tokio::test]
    async fn read_of_a_folder_shows_what_it_holds() {
        let (root, _) = read_fixture("README.md", b"# app\n");
        std::fs::create_dir_all(root.join("src/app")).unwrap();
        std::fs::write(root.join("src/main.py"), "x").unwrap();
        std::fs::write(root.join(".env"), "TOKEN=1").unwrap();
        let listed = edit_in(&root, "read", json!({"path": root.display().to_string()}))
            .await
            .unwrap();
        assert_eq!(
            listed.text,
            format!(
                "{} is a folder. It holds (folders end in /):\nREADME.md\nsrc/\n\n(skipped 1 file with a secret's name)",
                root.display()
            )
        );
        let listed = edit_in(&root, "read", json!({"path": "src"}))
            .await
            .unwrap();
        assert!(
            listed
                .text
                .ends_with("src is a folder. It holds (folders end in /):\napp/\nmain.py"),
            "{}",
            listed.text
        );
        std::fs::create_dir(root.join("empty")).unwrap();
        let empty = edit_in(&root, "read", json!({"path": "empty"}))
            .await
            .unwrap();
        assert!(
            empty.text.ends_with("empty is an empty folder."),
            "{}",
            empty.text
        );
        // A file's path given to list says what it is, not the system's
        // `Not a directory (os error 20)`.
        let refused = edit_in(&root, "list", json!({"path": "README.md"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            refused.ends_with("README.md is a file, not a folder; read shows what it holds"),
            "{refused}"
        );
        assert!(!refused.contains("os error"), "{refused}");
    }

    /// Llama 3.1 meant minutes and wrote `"timeout": "120"`: every command
    /// ended after 120 ms. Under a second is read as seconds.
    #[test]
    fn a_shell_timeout_under_a_second_is_read_as_seconds() {
        assert_eq!(shell_timeout(Some(120)), (Some(120_000), Some(120)));
        assert_eq!(shell_timeout(Some(999)), (Some(999_000), Some(999)));
        for kept in [None, Some(0), Some(1_000), Some(120_000)] {
            assert_eq!(shell_timeout(kept), (kept, None), "{kept:?}");
        }
    }

    /// A glob or grep that finds nothing says so: an empty answer reads to
    /// a small model as nothing to go on, and it made up what the files hold.
    #[tokio::test]
    async fn a_search_that_finds_nothing_says_so() {
        let (root, _) = read_fixture("README.md", b"# app\n");
        std::fs::create_dir_all(root.join("src/app")).unwrap();
        std::fs::write(root.join("src/app/main.py"), "x").unwrap();
        let shallow = edit_in(&root, "glob", json!({"path": "src", "pattern": "*.py"}))
            .await
            .unwrap();
        assert_eq!(
            shallow.text,
            "No files found. * matches inside one folder only; **/*.py also looks in every folder below it"
        );
        let deep = edit_in(&root, "glob", json!({"path": "src", "pattern": "**/*.rs"}))
            .await
            .unwrap();
        assert_eq!(deep.text, "No files found");
        // A pattern with a folder in it gets no hint: `**/src/*.py` is no
        // better a guess than `src/**/*.py`.
        let foldered = edit_in(&root, "glob", json!({"pattern": "src/*.py"}))
            .await
            .unwrap();
        assert_eq!(foldered.text, "No files found");
        let none = edit_in(&root, "grep", json!({"pattern": "nowhere"}))
            .await
            .unwrap();
        assert_eq!(none.text, "No files found");
    }

    /// `src/**/*.{ts,tsx}`, as models write it, answered "No files found":
    /// the glob crate has no braces. Each alternative is walked now.
    #[tokio::test]
    async fn a_glob_with_brace_alternatives_finds_each_of_them() {
        let (root, _) = read_fixture("README.md", b"# app\n");
        for file in [
            "src/b.tsx",
            "src/a.ts",
            "src/lib/c.ts",
            "src/lib/d.js",
            "test/e.ts",
            "a{b",
            "{x}",
        ] {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x").unwrap();
        }
        let glob = |pattern: &str| {
            let root = root.clone();
            let args = json!({"pattern": pattern});
            async move { edit_in(&root, "glob", args).await }
        };
        // In the order one walk would list them, each once.
        let found = glob("src/**/*.{ts,tsx}").await.unwrap();
        assert_eq!(found.text, "src/a.ts\nsrc/b.tsx\nsrc/lib/c.ts");
        let found = glob("{src,test}/**/*.{ts,t{s,s}x}").await.unwrap();
        assert_eq!(found.text, "src/a.ts\nsrc/b.tsx\nsrc/lib/c.ts\ntest/e.ts");
        // Braces with no comma, or left open, are the name as written.
        assert_eq!(glob("a{b").await.unwrap().text, "a{b");
        assert_eq!(glob("{x}").await.unwrap().text, "{x}");
        // An alternative may not climb out of the folder either.
        let climbs = glob("{..,src}/*.ts").await.unwrap_err().to_string();
        assert!(climbs.contains("cannot contain `..`"), "{climbs}");
        let many = glob("{a,b}{c,d}{e,f}{g,h}{i,j}{k,l}").await.unwrap_err();
        assert_eq!(
            many.to_string(),
            CoreError::Invalid(
                "glob pattern `{a,b}{c,d}{e,f}{g,h}{i,j}{k,l}` is not valid: its {a,b} alternatives stand for more than 32 patterns".into()
            )
            .to_string()
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A malformed pattern says so, named as the model wrote it, never as
    /// the folder joined to it nor as files that are not there.
    #[tokio::test]
    async fn a_malformed_glob_is_named_as_written() {
        let (root, _) = read_fixture("visible.ts", b"x\n");
        let refused = |pattern: &str| {
            let root = root.clone();
            let args = json!({"pattern": pattern});
            async move { edit_in(&root, "glob", args).await.unwrap_err().to_string() }
        };
        let unclosed = refused("src/[").await;
        assert!(
            unclosed.ends_with(
                "glob pattern `src/[` is not valid: invalid range pattern at character 5"
            ),
            "{unclosed}"
        );
        let stars = refused("*.{ts,a***}").await;
        assert!(
            stars.contains("glob pattern `*.{ts,a***}` is not valid (its alternative `*.a***`): "),
            "{stars}"
        );
        // A true miss still reads as one.
        let miss = edit_in(&root, "glob", json!({"pattern": "*.txt"}))
            .await
            .unwrap();
        assert!(miss.text.starts_with("No files found"), "{}", miss.text);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A folder named as a route segment (`app/[slug]`) was read as a
    /// pattern, a class of one letter, so a glob in it found nothing.
    #[tokio::test]
    async fn a_glob_in_a_folder_whose_name_looks_like_a_pattern_finds_its_files() {
        let (root, _) = read_fixture("README.md", b"# app\n");
        let folder = root.join("app/[slug]");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("page.tsx"), "x").unwrap();
        let found = edit_in(
            &root,
            "glob",
            json!({"path": "app/[slug]", "pattern": "*.tsx"}),
        )
        .await
        .unwrap();
        assert_eq!(found.text, "app/[slug]/page.tsx");
        // An absolute pattern inside the folder reads as before.
        let absolute = edit_in(
            &root,
            "glob",
            json!({"pattern": root.join("README.*").to_string_lossy()}),
        )
        .await
        .unwrap();
        assert_eq!(absolute.text, "README.md");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Told to "set replaceAll", Qwen2.5 Coder set it on the other edit and
    /// sent the same call three times: the words name the edit.
    #[tokio::test]
    async fn a_multiedit_old_found_twice_names_the_edit_to_give_replace_all() {
        let (root, _) = read_fixture("rates.py", b"RATE = 1\nprint(RATE)\nLIMIT = 2\n");
        let refused = edit_in(
            &root,
            "multiedit",
            json!({"path": "rates.py", "edits": [
                {"old": "RATE", "new": "SPEED"},
                {"old": "LIMIT", "new": "CAP", "replaceAll": true}
            ]}),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            refused.contains(
                "edit 1's old occurs 2 times in rates.py; nothing was changed. Add the lines around the place to change so old names one, or give edit 1 \"replaceAll\": true to change every one"
            ),
            "{refused}"
        );
    }

    /// Qwen3 Coder looks for `discount(`; refused, it escaped the bracket
    /// twice and gave up. A pattern that is no regular expression has one
    /// meaning: the text as written.
    #[tokio::test]
    async fn a_pattern_that_is_not_a_regular_expression_is_searched_for_as_written() {
        let (root, _) = read_fixture("main.py", b"print(total)\nprint total\n");
        let found = edit_in(&root, "grep", json!({"pattern":"print(total"}))
            .await
            .unwrap();
        assert_eq!(
            found.text,
            "main.py:1:print(total)\n\n(print(total is not a regular expression, so it was searched for as written.)"
        );
        // One that is a regular expression is read as one.
        let found = edit_in(&root, "grep", json!({"pattern":"print\\(total"}))
            .await
            .unwrap();
        assert_eq!(found.text, "main.py:1:print(total)");
        let none = edit_in(&root, "grep", json!({"pattern":"[unclosed"}))
            .await
            .unwrap();
        assert!(
            none.text.starts_with("No files found\n\n([unclosed is not"),
            "{}",
            none.text
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn git_bash_drive_paths_and_quoted_paths_reach_the_file_on_windows() {
        let (root, file) = read_fixture("notes.txt", b"one\r\n");
        let forward = file.display().to_string().replace('\\', "/");
        let (drive, rest) = forward.split_once(':').unwrap();
        let drive = drive.to_lowercase();
        // Before, each was "Path not found. (os error 3)" or "Invalid name.
        // (os error 123)".
        for path in [
            format!("/{drive}{rest}"),
            format!("/cygdrive/{drive}{rest}"),
            format!("\"{}\"", file.display()),
            "\"notes.txt\"".to_owned(),
        ] {
            let shown = read_text_of(&root, json!({ "path": path })).await;
            assert_eq!(
                shown
                    .map(|output| output.text)
                    .map_err(|error| error.to_string()),
                Ok("one".to_owned()),
                "{path}"
            );
        }
    }

    #[test]
    fn the_shell_tool_names_the_shell_its_commands_run_in() {
        use haarness_core::agent_shell::AgentShell;
        let posix = bash_description(&AgentShell::Posix);
        assert!(!posix.contains("Windows"), "{posix}");
        let bash = bash_description(&AgentShell::GitBash(PathBuf::from("bash.exe")));
        assert!(
            bash.contains("commands run in Git Bash (bash from Git for Windows)"),
            "{bash}"
        );
        assert!(bash.contains("cmd //c dir"), "{bash}");
        let cmd = bash_description(&AgentShell::Cmd);
        assert!(
            cmd.contains("commands run in cmd.exe (Command Prompt), not a POSIX shell"),
            "{cmd}"
        );
        // The tool says which one runs here.
        let registry = NativeToolRegistry::new(std::env::temp_dir());
        let described = registry.get("bash").unwrap().definition().description;
        assert_eq!(
            described,
            bash_description(&haarness_core::agent_shell::current())
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_file_deeper_than_260_characters_is_inside_the_project_on_windows() {
        let (root, _) = read_fixture("a.txt", b"");
        let deep = (1..=6)
            .map(|level| format!("module_level_{level:02}_with_a_long_folder_name"))
            .collect::<Vec<_>>()
            .join("/");
        std::fs::create_dir_all(root.join(&deep)).unwrap();
        std::fs::write(
            root.join(&deep).join("settings.json"),
            b"{\"debug\": false}\r\n",
        )
        .unwrap();
        let file = format!("{deep}/settings.json");
        assert!(root.join(&file).as_os_str().len() > 260);
        // Before, its canonical path kept `\\?\` and every tool refused it as
        // outside the project, or left it out of a glob.
        let shown = read_text_of(&root, json!({ "path": file })).await.unwrap();
        assert_eq!(shown.text, "{\"debug\": false}");
        edit_in(
            &root,
            "edit",
            json!({"path": file, "old": "false", "new": "true"}),
        )
        .await
        .unwrap();
        let found = edit_in(&root, "glob", json!({"pattern": "**/settings.json"}))
            .await
            .unwrap();
        assert_eq!(found.text, file);
    }

    #[tokio::test]
    async fn an_edit_with_an_empty_old_says_what_to_do_instead() {
        let (root, file) = read_fixture("notes.md", b"# Notes\n");
        let refused = edit_in(&root, "edit", json!({"path":"notes.md","old":"","new":"x"})).await;
        assert!(
            matches!(&refused, Err(CoreError::Invalid(message))
                if message.contains("old is empty") && message.contains("use write")),
            "{refused:?}"
        );
        assert_eq!(std::fs::read(&file).unwrap(), b"# Notes\n");
        // An empty file takes its first text.
        std::fs::write(&file, b"").unwrap();
        edit_in(
            &root,
            "edit",
            json!({"path":"notes.md","old":"","new":"# Notes\n"}),
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"# Notes\n");
        // Nothing there yet: write makes new files.
        let refused = edit_in(&root, "edit", json!({"path":"new.md","old":"","new":"x"})).await;
        assert!(
            matches!(&refused, Err(CoreError::Invalid(message))
                if message == "new.md does not exist yet: to make a new file, use write with its whole contents"),
            "{refused:?}"
        );
        assert!(!root.join("new.md").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn an_edit_of_several_lines_meets_a_file_with_crlf_line_ends() {
        let (root, file) = read_fixture("main.c", b"int a() {\r\n    one();\r\n}\r\n");
        // What read shows, without the `\r`.
        edit_in(
            &root,
            "edit",
            json!({"path":"main.c","old":"    one();\n}","new":"    two();\n    three();\n}"}),
        )
        .await
        .unwrap();
        assert_eq!(
            std::fs::read(&file).unwrap(),
            b"int a() {\r\n    two();\r\n    three();\r\n}\r\n"
        );
        edit_in(
            &root,
            "multiedit",
            json!({"path":"main.c","edits":[
                {"old":"two();\n    three();","new":"four();"},
                {"old":"{\n","new":"{\n    // start\n","replaceAll":true}
            ]}),
        )
        .await
        .unwrap();
        assert_eq!(
            std::fs::read(&file).unwrap(),
            b"int a() {\r\n    // start\r\n    four();\r\n}\r\n"
        );
        // A one-line old with lines added: they end in CRLF too.
        edit_in(
            &root,
            "edit",
            json!({"path":"main.c","old":"    four();","new":"    four();\n    five();"}),
        )
        .await
        .unwrap();
        assert_eq!(
            std::fs::read(&file).unwrap(),
            b"int a() {\r\n    // start\r\n    four();\r\n    five();\r\n}\r\n"
        );
        // Lines added in a stretch of LF lines, or in a CSV cell that holds
        // bare LF, end in LF as their neighbours do.
        std::fs::write(&file, b"h1\r\nh2\r\nlf1\nlf2\nh3\r\nh4\r\n").unwrap();
        edit_in(
            &root,
            "edit",
            json!({"path":"main.c","old":"lf1","new":"lf1\nlf1b"}),
        )
        .await
        .unwrap();
        assert_eq!(
            std::fs::read(&file).unwrap(),
            b"h1\r\nh2\r\nlf1\nlf1b\nlf2\nh3\r\nh4\r\n"
        );
        std::fs::write(&file, b"id,note\r\n1,\"line a\nline b\"\r\n2,x\r\n3,y\r\n").unwrap();
        edit_in(
            &root,
            "edit",
            json!({"path":"main.c","old":"line a","new":"line A\nline A2"}),
        )
        .await
        .unwrap();
        assert_eq!(
            std::fs::read(&file).unwrap(),
            b"id,note\r\n1,\"line A\nline A2\nline b\"\r\n2,x\r\n3,y\r\n"
        );
        // Two places still refuse, as an LF file does.
        std::fs::write(&file, b"x\r\ny\r\nx\r\ny\r\n").unwrap();
        let ambiguous = edit_in(
            &root,
            "edit",
            json!({"path":"main.c","old":"x\ny","new":"z"}),
        )
        .await
        .unwrap_err();
        assert!(
            ambiguous
                .to_string()
                .contains("old occurs 2 times in main.c"),
            "{ambiguous}"
        );
        // A file mostly of LF line ends: an old across its one CRLF break
        // is found line by line, as read showed those lines (before, it was
        // not found), and lines that are not there are still not found.
        std::fs::write(&file, b"a\nb\nc\r\nd\n").unwrap();
        let missed = edit_in(
            &root,
            "edit",
            json!({"path":"main.c","old":"c\nq","new":"z"}),
        )
        .await
        .unwrap_err();
        assert!(
            missed.to_string().contains("old was not found in main.c"),
            "{missed}"
        );
        edit_in(
            &root,
            "edit",
            json!({"path":"main.c","old":"c\nd","new":"z"}),
        )
        .await
        .unwrap();
        edit_in(
            &root,
            "edit",
            json!({"path":"main.c","old":"a\nb","new":"ab"}),
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"ab\nz\n");
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod webfetch_tests {
    use super::*;
    use haarness_protocol::{ThreadId, TurnId};
    use tokio::io::AsyncReadExt as _;
    use tokio_util::sync::CancellationToken;

    fn composite_context(workspace: &Path) -> ToolContext {
        ToolContext {
            execution: haarness_core::ExecutionSettings::default(),
            thread_id: ThreadId::new(),
            turn_id: TurnId::new(),
            workspace: workspace.to_path_buf(),
            authorized_external_paths: Vec::new(),
            cancel: CancellationToken::new(),
            invoker: None,
        }
    }

    #[test]
    fn html_converts_to_readable_markdown() {
        let html = "<!doctype html><html><head><title>Page</title>\
                    <style>body { color: red }</style><script>headScript()</script></head>\
                    <body><h1>Title</h1>\
                    <p>Hello <strong>world</strong></p>\
                    <ul><li>one</li><li>two</li></ul>\
                    <script>ignore me</script><noscript>enable scripts</noscript>\
                    <p>after the script</p></body></html>";
        let markdown = html_to_markdown(html).unwrap();
        assert!(markdown.contains("# Title"), "{markdown}");
        assert!(markdown.contains("**world**"), "{markdown}");
        assert!(markdown.contains("one"), "{markdown}");
        assert!(markdown.contains("after the script"), "{markdown}");
        for hidden in ["ignore me", "headScript", "color: red", "enable scripts"] {
            assert!(!markdown.contains(hidden), "{hidden}: {markdown}");
        }
    }

    #[test]
    fn html_keeps_text_outside_any_element() {
        assert_eq!(
            html_to_markdown("bare-nonce-314159\n").as_deref(),
            Some("bare-nonce-314159")
        );
        let markdown =
            html_to_markdown("<p>kept</p><script>dropped()</script><style>p{}</style> tail")
                .unwrap();
        assert!(markdown.contains("kept"), "{markdown}");
        assert!(markdown.contains("tail"), "{markdown}");
        assert!(!markdown.contains("dropped"), "{markdown}");
        assert!(!markdown.contains("p{}"), "{markdown}");
    }

    #[tokio::test]
    async fn follows_redirects_and_identifies_haarness() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut requests = Vec::new();
            for response in [
                "HTTP/1.1 302 Found\r\nLocation: /article\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 50\r\nConnection: close\r\n\r\n<html><body><h1>Redirect worked</h1></body></html>",
            ] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut buffer = [0_u8; 1024];
                loop {
                    let count = stream.read(&mut buffer).await.unwrap();
                    if count == 0 {
                        break;
                    }
                    request.extend_from_slice(&buffer[..count]);
                    if request.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                requests.push(String::from_utf8(request).unwrap());
                stream.write_all(response.as_bytes()).await.unwrap();
            }
            requests
        });
        let workspace = std::env::current_dir().unwrap();
        let tool = BuiltinTool {
            kind: Kind::WebFetch,
            client: web_client(),
            skills: None,
            skill_catalog: Arc::from(""),
            instructions: Arc::new(InstructionDiscovery::default()),
        };
        let output = tool
            .execute(
                json!({"url": format!("http://{address}/start")}),
                ToolContext {
                    execution: haarness_core::ExecutionSettings::default(),
                    thread_id: ThreadId::new(),
                    turn_id: TurnId::new(),
                    workspace,
                    authorized_external_paths: Vec::new(),
                    cancel: CancellationToken::new(),
                    invoker: None,
                },
            )
            .await
            .unwrap();
        assert!(output.text.contains("# Redirect worked"), "{}", output.text);
        let requests = server.await.unwrap();
        assert!(requests[0].starts_with("GET /start HTTP/1.1"));
        assert!(requests[1].starts_with("GET /article HTTP/1.1"));
        for request in requests {
            assert!(
                request
                    .to_ascii_lowercase()
                    .contains("user-agent: haarness/"),
                "{request}"
            );
        }
    }

    /// Accepts one connection and reads its request head.
    async fn accept_request(listener: &tokio::net::TcpListener) -> (tokio::net::TcpStream, String) {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let mut buffer = [0_u8; 1024];
        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            let count = stream.read(&mut buffer).await.unwrap();
            if count == 0 {
                break;
            }
            request.extend_from_slice(&buffer[..count]);
        }
        (stream, String::from_utf8_lossy(&request).into_owned())
    }

    fn webfetch_tool() -> BuiltinTool {
        BuiltinTool {
            kind: Kind::WebFetch,
            client: web_client(),
            skills: None,
            skill_catalog: Arc::from(""),
            instructions: Arc::new(InstructionDiscovery::default()),
        }
    }

    #[test]
    fn redirects_are_followed_only_on_the_address_asked_for() {
        let url = |value: &str| url::Url::parse(value).unwrap();
        let host = Some("which is on another host");
        let port = Some("which is another port of the same host");
        for (from, to, leaves) in [
            ("http://a.example/x", "http://a.example/y", None),
            ("http://a.example/", "https://a.example/", None),
            ("https://a.example/", "https://A.EXAMPLE./login", None),
            ("http://a.example:8080/", "http://a.example:8080/y", None),
            (
                "https://a.example/",
                "http://a.example/",
                Some("which leaves https for unencrypted http"),
            ),
            ("http://a.example:8080/", "https://a.example/", port),
            ("https://a.example/", "https://a.example:8443/", port),
            ("https://a.example/", "https://b.example/", host),
            ("https://a.example/", "https://sub.a.example/", host),
        ] {
            assert_eq!(
                redirect_leaves(&url(from), &url(to)),
                leaves,
                "{from} -> {to}"
            );
        }
    }

    #[tokio::test]
    async fn a_redirect_to_another_port_says_so() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let elsewhere = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = format!("http://{}/page", elsewhere.local_addr().unwrap());
        let location = target.clone();
        let server = tokio::spawn(async move {
            let (mut stream, _) = accept_request(&listener).await;
            let head = format!(
                "HTTP/1.1 301 Moved Permanently\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            stream.write_all(head.as_bytes()).await.unwrap();
        });
        let tool = webfetch_tool();
        let output = tool
            .execute(
                json!({"url": format!("http://{address}/start")}),
                composite_context(&std::env::current_dir().unwrap()),
            )
            .await
            .unwrap();
        assert!(
            output.text.contains(&format!(
                "to {target}, which is another port of the same host"
            )),
            "{}",
            output.text
        );
        server.await.unwrap();
        // The other port was never asked.
        assert!(
            tokio::time::timeout(Duration::from_millis(200), elsewhere.accept())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn media_backends_are_still_followed_to_another_host() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, request) = accept_request(&listener).await;
            assert!(request.starts_with("POST /moved "), "{request}");
            let head = format!(
                "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://localhost:{}/generate\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                address.port()
            );
            stream.write_all(head.as_bytes()).await.unwrap();
            drop(stream);
            let (mut stream, request) = accept_request(&listener).await;
            assert!(request.starts_with("POST /generate "), "{request}");
            let body = r#"{"data":[{"b64_json":"iVBORw0KGgo="}],"mime_type":"image/png"}"#;
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(reply.as_bytes()).await.unwrap();
        });
        let root =
            std::env::temp_dir().join(format!("haarness-media-redirect-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&root).unwrap();
        let output = generate_media_from_endpoint(
            GeneratedMediaKind::Image,
            &json!({"prompt":"Quiet red fox"}),
            &root,
            media_client(),
            &CancellationToken::new(),
            MediaEndpoint {
                url: format!("http://{address}/moved"),
                api_key: None,
            },
        )
        .await
        .unwrap();
        assert!(output.metadata["path"].is_string(), "{}", output.metadata);
        server.await.unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn a_redirect_to_another_host_is_reported_and_not_followed() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let target = format!("http://localhost:{}/elsewhere", address.port());
        let location = target.clone();
        let server = tokio::spawn(async move {
            let (mut stream, _) = accept_request(&listener).await;
            let head = format!(
                "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            stream.write_all(head.as_bytes()).await.unwrap();
            drop(stream);
            // A followed redirect would arrive here as a second connection.
            tokio::time::timeout(Duration::from_secs(2), listener.accept())
                .await
                .is_ok()
        });
        let tool = webfetch_tool();
        let output = tool
            .execute(
                json!({"url": format!("http://{address}/start")}),
                composite_context(&std::env::current_dir().unwrap()),
            )
            .await
            .unwrap();
        assert!(output.text.contains("another host"), "{}", output.text);
        assert!(
            output
                .text
                .contains(&format!("Call webfetch with {target}")),
            "{}",
            output.text
        );
        assert_eq!(output.metadata["redirect"], target);
        assert!(!server.await.unwrap(), "the redirect was followed");
    }

    /// A server that answers each request by its path from `pages`: a
    /// `Location` to redirect to (with 302) or a body to send; any other path
    /// gets a 404. It records each request head.
    async fn page_server(
        pages: Vec<(&'static str, Result<&'static str, &'static str>)>,
    ) -> (
        std::net::SocketAddr,
        Arc<std::sync::Mutex<Vec<String>>>,
        tokio::task::JoinHandle<()>,
    ) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = requests.clone();
        let server = tokio::spawn(async move {
            loop {
                let (mut stream, request) = accept_request(&listener).await;
                let path = request.split(' ').nth(1).unwrap_or_default().to_owned();
                seen.lock().unwrap().push(request);
                let reply = match pages.iter().find(|(known, _)| *known == path) {
                    Some((_, Err(location))) => format!(
                        "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    ),
                    Some((_, Ok(body))) => format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    ),
                    None => {
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .to_owned()
                    }
                };
                let _ = stream.write_all(reply.as_bytes()).await;
            }
        });
        (address, requests, server)
    }

    /// An agent turn fetching under `0`, its webfetch rules.
    struct FetchUnder(haarness_core::PermissionEngine);

    #[async_trait]
    impl haarness_core::ToolInvoker for FetchUnder {
        async fn invoke(&self, _name: &str, _arguments: Value) -> CoreResult<ToolOutput> {
            unreachable!("a fetch never re-enters")
        }
        fn side_effectful_for(&self, _name: &str, _arguments: &Value) -> CoreResult<bool> {
            Ok(false)
        }
        fn webfetch_rules(&self) -> Option<haarness_core::PermissionEngine> {
            Some(self.0.clone())
        }
    }

    fn webfetch_rules(
        rules: &[(String, haarness_core::PermissionDecision)],
    ) -> haarness_core::PermissionEngine {
        let mut engine = haarness_core::PermissionEngine::build_defaults();
        for (pattern, decision) in rules {
            engine.add_rule(haarness_core::PermissionRule {
                pattern: pattern.clone(),
                decision: *decision,
            });
        }
        engine
    }

    async fn fetch_under(rules: haarness_core::PermissionEngine, url: String) -> ToolOutput {
        let mut context = composite_context(&std::env::current_dir().unwrap());
        context.invoker = Some(Arc::new(FetchUnder(rules)));
        webfetch_tool()
            .execute(json!({"url": url}), context)
            .await
            .unwrap()
    }

    fn requested_paths(requests: &std::sync::Mutex<Vec<String>>) -> Vec<String> {
        requests
            .lock()
            .unwrap()
            .iter()
            .map(|request| request.split(' ').nth(1).unwrap_or_default().to_owned())
            .collect()
    }

    #[tokio::test]
    async fn a_redirect_on_the_host_is_followed_where_the_rules_allow_it() {
        let (address, requests, server) =
            page_server(vec![("/login", Err("/home")), ("/home", Ok("HOME_PAGE"))]).await;
        let rules = webfetch_rules(&[(
            format!("webfetch:http://{address}/admin/*"),
            haarness_core::PermissionDecision::Deny,
        )]);
        let output = fetch_under(rules, format!("http://{address}/login")).await;
        assert_eq!(output.text, "HOME_PAGE");
        assert_eq!(requested_paths(&requests), ["/login", "/home"]);
        // As the HTTP client sent it when it followed redirects itself.
        let followed = requests.lock().unwrap()[1].to_ascii_lowercase();
        assert!(
            followed.contains(&format!("referer: http://{address}/login\r\n")),
            "{followed}"
        );
        server.abort();
    }

    #[tokio::test]
    async fn a_redirect_into_a_denied_path_is_reported_and_not_followed() {
        let (address, requests, server) = page_server(vec![
            ("/login?next=/admin/x", Err("/admin/x")),
            ("/admin/x", Ok("ADMIN_PAGE")),
        ])
        .await;
        let rules = webfetch_rules(&[(
            format!("webfetch:http://{address}/admin/*"),
            haarness_core::PermissionDecision::Deny,
        )]);
        let output = fetch_under(rules, format!("http://{address}/login?next=/admin/x")).await;
        let target = format!("http://{address}/admin/x");
        // No advice to fetch what a rule denies.
        assert_eq!(
            output.text,
            format!(
                "http://{address}/login?next=/admin/x redirects (HTTP 302) to {target}, which a \
                 permission rule denies, so the redirect was not followed. This is configured \
                 policy — do not fetch that address."
            )
        );
        assert_eq!(output.metadata["redirect"], target);
        assert_eq!(output.metadata["denied"], true);
        assert_eq!(requested_paths(&requests), ["/login?next=/admin/x"]);
        server.abort();
    }

    #[tokio::test]
    async fn an_always_for_one_path_does_not_follow_a_redirect_to_a_sibling() {
        let (address, requests, server) = page_server(vec![
            ("/docs/start", Err("/docs/moved")),
            ("/docs/moved", Err("/private/x")),
            ("/private/x", Ok("PRIVATE_PAGE")),
        ])
        .await;
        let mut rules =
            webfetch_rules(&[("webfetch:*".into(), haarness_core::PermissionDecision::Ask)]);
        rules.add_grant(haarness_core::PermissionRule {
            pattern: format!("webfetch:http://{address}/docs/*"),
            decision: haarness_core::PermissionDecision::Allow,
        });
        let output = fetch_under(rules, format!("http://{address}/docs/start")).await;
        assert!(
            output.text.starts_with(&format!(
                "http://{address}/docs/moved redirects (HTTP 302) to http://{address}/private/x, \
                 which the permission rules do not let this fetch follow"
            )),
            "{}",
            output.text
        );
        assert_eq!(requested_paths(&requests), ["/docs/start", "/docs/moved"]);
        server.abort();
    }

    /// A server that answers each path with its status: a redirect to the
    /// `Location` given, or a page with the body given. It records each
    /// request line.
    async fn status_server(
        routes: Vec<(String, u16, String)>,
    ) -> (
        std::net::SocketAddr,
        Arc<std::sync::Mutex<Vec<String>>>,
        tokio::task::JoinHandle<()>,
    ) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = requests.clone();
        let server = tokio::spawn(async move {
            loop {
                let (mut stream, request) = accept_request(&listener).await;
                let line = request.lines().next().unwrap_or_default().to_owned();
                let path = line.split(' ').nth(1).unwrap_or_default().to_owned();
                seen.lock().unwrap().push(line);
                let reply = match routes.iter().find(|(known, ..)| *known == path) {
                    Some((_, status, location)) if (300..400).contains(status) => format!(
                        "HTTP/1.1 {status} Moved\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    ),
                    Some((_, status, body)) => format!(
                        "HTTP/1.1 {status} OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    ),
                    None => {
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .to_owned()
                    }
                };
                let _ = stream.write_all(reply.as_bytes()).await;
            }
        });
        (address, requests, server)
    }

    #[tokio::test]
    async fn a_fetch_follows_ten_redirects_and_no_more() {
        let mut routes: Vec<(String, u16, String)> = (0..11)
            .map(|hop| (format!("/r{hop}"), 302, format!("/r{}", hop + 1)))
            .collect();
        routes.push(("/r11".into(), 200, "LAST".into()));
        let (address, requests, server) = status_server(routes.clone()).await;
        let error = webfetch_tool()
            .execute(
                json!({"url": format!("http://{address}/r0")}),
                composite_context(&std::env::current_dir().unwrap()),
            )
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("redirects more than 10 times"),
            "{error}"
        );
        // The first address and the ten redirects it was given.
        assert_eq!(requests.lock().unwrap().len(), 11);
        server.abort();
        // Ten are followed.
        routes[10] = ("/r10".into(), 200, "TENTH".into());
        let (address, requests, server) = status_server(routes).await;
        let output = webfetch_tool()
            .execute(
                json!({"url": format!("http://{address}/r0")}),
                composite_context(&std::env::current_dir().unwrap()),
            )
            .await
            .unwrap();
        assert_eq!(output.text, "TENTH");
        assert_eq!(requests.lock().unwrap().len(), 11);
        server.abort();
    }

    #[tokio::test]
    async fn redirect_statuses_are_followed_as_the_client_followed_them() {
        for status in [301, 302, 303, 307, 308] {
            let (address, requests, server) = status_server(vec![
                ("/start".into(), status, "/end".into()),
                ("/end".into(), 200, "END".into()),
            ])
            .await;
            let output = webfetch_tool()
                .execute(
                    json!({"url": format!("http://{address}/start")}),
                    composite_context(&std::env::current_dir().unwrap()),
                )
                .await
                .unwrap();
            assert_eq!(output.text, "END", "{status}");
            // A fetch only reads: every redirect is followed with GET.
            assert_eq!(
                *requests.lock().unwrap(),
                ["GET /start HTTP/1.1", "GET /end HTTP/1.1"],
                "{status}"
            );
            server.abort();
        }
        // Other redirect statuses name a place without being followed.
        for status in [300, 304] {
            let (address, requests, server) = status_server(vec![
                ("/start".into(), status, "/end".into()),
                ("/end".into(), 200, "END".into()),
            ])
            .await;
            let output = webfetch_tool()
                .execute(
                    json!({"url": format!("http://{address}/start")}),
                    composite_context(&std::env::current_dir().unwrap()),
                )
                .await
                .unwrap();
            assert!(
                output.text.starts_with(&format!(
                    "http://{address}/start redirects (HTTP {status}) to http://{address}/end, \
                     which leaves the address asked for"
                )),
                "{status}: {}",
                output.text
            );
            assert_eq!(requests.lock().unwrap().len(), 1, "{status}");
            server.abort();
        }
    }

    #[tokio::test]
    async fn a_location_in_utf8_is_followed() {
        let (address, requests, server) = status_server(vec![
            ("/start".into(), 302, "/café".into()),
            ("/caf%C3%A9".into(), 200, "CAFE".into()),
        ])
        .await;
        let output = webfetch_tool()
            .execute(
                json!({"url": format!("http://{address}/start")}),
                composite_context(&std::env::current_dir().unwrap()),
            )
            .await
            .unwrap();
        assert_eq!(output.text, "CAFE");
        assert_eq!(requests.lock().unwrap()[1], "GET /caf%C3%A9 HTTP/1.1");
        server.abort();
    }

    #[test]
    fn a_sign_in_and_plain_http_stay_behind_a_change_of_scheme() {
        let url = |value: &str| url::Url::parse(value).unwrap();
        // The sign-in goes on to the same scheme, host and port only.
        assert!(same_origin(
            &url("http://a.example/x"),
            &url("http://a.example/y")
        ));
        for (from, to) in [
            ("http://a.example/", "https://a.example/"),
            ("http://a.example/", "http://a.example:8080/"),
            ("https://a.example/", "https://b.example/"),
        ] {
            assert!(!same_origin(&url(from), &url(to)), "{from} -> {to}");
        }
        // Back from https to http is judged against the address that
        // answered, not only the one asked for.
        assert_eq!(
            redirect_stop(
                &url("http://a.example/start"),
                &url("https://a.example/secure"),
                &url("http://a.example/plain"),
                None,
            ),
            Some(RedirectStop::Leaves(
                "which leaves https for unencrypted http"
            ))
        );
        assert_eq!(
            redirect_stop(
                &url("http://a.example/start"),
                &url("http://a.example/next"),
                &url("http://a.example/plain"),
                None,
            ),
            None
        );
    }

    #[tokio::test]
    async fn a_followed_redirect_signs_in_as_the_address_asked_for_did() {
        let (address, requests, server) = page_server(vec![
            ("/start", Err("/next")),
            ("/next", Err("/last")),
            ("/last", Ok("SIGNED_IN")),
        ])
        .await;
        let output = webfetch_tool()
            .execute(
                json!({"url": format!("http://someone:secret@{address}/start")}),
                composite_context(&std::env::current_dir().unwrap()),
            )
            .await
            .unwrap();
        assert_eq!(output.text, "SIGNED_IN");
        let requests = requests.lock().unwrap().clone();
        assert_eq!(requests.len(), 3);
        let signed_in = format!(
            "authorization: basic {}\r\n",
            STANDARD.encode("someone:secret")
        );
        for request in &requests {
            assert!(
                request
                    .to_ascii_lowercase()
                    .contains(&signed_in.to_ascii_lowercase()),
                "{request}"
            );
        }
        assert!(
            requests[2]
                .to_ascii_lowercase()
                .contains(&format!("referer: http://{address}/next\r\n")),
            "{}",
            requests[2]
        );
        server.abort();
    }

    const CHUNKED_HEAD: &[u8] =
        b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";

    fn chunk(size: usize) -> Vec<u8> {
        format!("{size:x}\r\n{}\r\n", "a".repeat(size)).into_bytes()
    }

    #[tokio::test]
    async fn stops_reading_a_body_without_length_once_it_passes_the_limit() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = accept_request(&listener).await;
            stream.write_all(CHUNKED_HEAD).await.unwrap();
            let chunk = chunk(64 * 1024);
            let mut sent = 0_usize;
            // Endless: only the client closing the connection ends it.
            while stream.write_all(&chunk).await.is_ok() {
                sent += 64 * 1024;
            }
            sent
        });
        let tool = webfetch_tool();
        let error = tool
            .execute(
                json!({"url": format!("http://{address}/endless")}),
                composite_context(&std::env::current_dir().unwrap()),
            )
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("is larger than the 6.0 MB webfetch reads"),
            "{error}"
        );
        let sent = tokio::time::timeout(Duration::from_secs(20), server)
            .await
            .expect("the fetch closed the connection")
            .unwrap();
        // Socket buffers hold some of what was sent past the limit.
        assert!(sent < WEBFETCH_MAX_BYTES + 16 * 1024 * 1024, "{sent}");
    }

    #[tokio::test]
    async fn refuses_a_declared_length_over_the_limit_without_reading_it() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = accept_request(&listener).await;
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n",
                WEBFETCH_MAX_BYTES + 1
            );
            stream.write_all(head.as_bytes()).await.unwrap();
            tokio::time::sleep(Duration::from_secs(60)).await;
        });
        let tool = webfetch_tool();
        let error = tokio::time::timeout(
            Duration::from_secs(10),
            tool.execute(
                json!({"url": format!("http://{address}/large")}),
                composite_context(&std::env::current_dir().unwrap()),
            ),
        )
        .await
        .expect("refused before any body arrived")
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("is larger than the 6.0 MB webfetch reads"),
            "{error}"
        );
        server.abort();
    }

    /// A server that sends its head and one chunk, then holds the
    /// connection open without finishing the body.
    async fn stalled_server() -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = accept_request(&listener).await;
            stream.write_all(CHUNKED_HEAD).await.unwrap();
            stream.write_all(&chunk(16)).await.unwrap();
            tokio::time::sleep(Duration::from_secs(120)).await;
        });
        (address, server)
    }

    #[tokio::test]
    async fn stop_abandons_a_fetch_whose_body_never_finishes() {
        let (address, server) = stalled_server().await;
        let tool = webfetch_tool();
        let context = composite_context(&std::env::current_dir().unwrap());
        let cancel = context.cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            cancel.cancel();
        });
        let result = tokio::time::timeout(
            Duration::from_secs(10),
            tool.execute(json!({"url": format!("http://{address}/stall")}), context),
        )
        .await
        .expect("Stop ended the fetch");
        assert!(matches!(result, Err(CoreError::Cancelled)), "{result:?}");
        server.abort();
    }

    #[tokio::test]
    async fn a_fetch_whose_body_never_finishes_ends_at_its_deadline() {
        let (address, server) = stalled_server().await;
        let url = url::Url::parse(&format!("http://{address}/stall")).unwrap();
        let error = webfetch(
            &web_client(),
            url,
            false,
            None,
            &CancellationToken::new(),
            Duration::from_millis(300),
            20 * 1024 * 1024,
        )
        .await
        .unwrap_err();
        assert!(
            error.to_string().contains("did not finish loading"),
            "{error}"
        );
        server.abort();
    }

    #[tokio::test]
    async fn a_limited_read_stops_at_its_limit() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut stream, request) = accept_request(&listener).await;
                stream.write_all(CHUNKED_HEAD).await.unwrap();
                let chunks = if request.contains("/small") {
                    1
                } else {
                    usize::MAX
                };
                for _ in 0..chunks {
                    if stream.write_all(&chunk(1024)).await.is_err() {
                        break;
                    }
                }
                let _ = stream.write_all(b"0\r\n\r\n").await;
            }
        });
        let client = reqwest::Client::new();
        let small = client
            .get(format!("http://{address}/small"))
            .send()
            .await
            .unwrap();
        assert_eq!(
            read_limited(small, 4096)
                .await
                .unwrap()
                .map(|body| body.len()),
            Some(1024)
        );
        let endless = client
            .get(format!("http://{address}/endless"))
            .send()
            .await
            .unwrap();
        assert_eq!(read_limited(endless, 4096).await.unwrap(), None);
        tokio::time::timeout(Duration::from_secs(20), server)
            .await
            .expect("the read closed the connection")
            .unwrap();
    }

    /// A server that answers each request with what `answer` makes of its
    /// head (request line and headers): a whole raw HTTP response. It
    /// records each head.
    async fn answering_server(
        answer: impl Fn(&str) -> Vec<u8> + Send + 'static,
    ) -> (
        std::net::SocketAddr,
        Arc<std::sync::Mutex<Vec<String>>>,
        tokio::task::JoinHandle<()>,
    ) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = requests.clone();
        let server = tokio::spawn(async move {
            loop {
                let (mut stream, request) = accept_request(&listener).await;
                let reply = answer(&request);
                seen.lock().unwrap().push(request);
                let _ = stream.write_all(&reply).await;
            }
        });
        (address, requests, server)
    }

    /// A raw HTTP response: `status` (`200 OK`), headers and body.
    fn reply(status: &str, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
        let mut head = vec![format!("HTTP/1.1 {status}")];
        head.extend(
            headers
                .iter()
                .map(|(name, value)| format!("{name}: {value}")),
        );
        head.push(format!("Content-Length: {}", body.len()));
        head.push("Connection: close\r\n\r\n".into());
        let mut reply = head.join("\r\n").into_bytes();
        reply.extend_from_slice(body);
        reply
    }

    /// The path a request head asks for.
    fn path_of(request: &str) -> &str {
        request.split(' ').nth(1).unwrap_or_default()
    }

    async fn fetch(arguments: Value) -> CoreResult<ToolOutput> {
        webfetch_tool()
            .execute(
                arguments,
                composite_context(&std::env::current_dir().unwrap()),
            )
            .await
    }

    #[tokio::test]
    async fn a_fetch_asks_for_the_page_as_a_reader_does() {
        // A site that answers a request naming no page type with 404, as
        // some registries do, and a page otherwise.
        let (address, requests, server) = answering_server(|request| {
            if request.to_ascii_lowercase().contains("text/html") {
                reply(
                    "200 OK",
                    &[("Content-Type", "text/html")],
                    b"<h1>Package page</h1>",
                )
            } else {
                reply("404 Not Found", &[], b"")
            }
        })
        .await;
        let output = fetch(json!({"url": format!("http://{address}/crates/serde")}))
            .await
            .unwrap();
        assert_eq!(output.text, "# Package page");
        fetch(json!({"url": format!("http://{address}/raw"), "format": "raw"}))
            .await
            .unwrap();
        let requests = requests.lock().unwrap().clone();
        let header = |request: &str, name: &str| {
            request
                .lines()
                .find_map(|line| {
                    let (key, value) = line.split_once(':')?;
                    key.eq_ignore_ascii_case(name)
                        .then(|| value.trim().to_owned())
                })
                .unwrap_or_default()
        };
        let markdown = &requests[0];
        assert!(
            header(markdown, "accept").starts_with("text/markdown;q=1.0,"),
            "{markdown}"
        );
        assert!(
            header(markdown, "accept").contains("text/html"),
            "{markdown}"
        );
        assert_eq!(header(markdown, "accept-language"), "en-US,en;q=0.9");
        assert_eq!(
            header(markdown, "accept-encoding"),
            "gzip, deflate, br, zstd"
        );
        assert!(
            header(markdown, "user-agent").starts_with("haarness/"),
            "{markdown}"
        );
        assert!(
            header(&requests[1], "accept").starts_with("text/html,"),
            "{}",
            requests[1]
        );
        server.abort();
    }

    #[tokio::test]
    async fn a_compressed_page_is_read_whether_it_was_asked_for_or_not() {
        use std::io::Write as _;
        let page = b"<html><body><p>unpacked page text</p></body></html>";
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gzip.write_all(page).unwrap();
        let gzip = gzip.finish().unwrap();
        let mut zlib = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        zlib.write_all(br#"{"deflated": true}"#).unwrap();
        let zlib = zlib.finish().unwrap();
        let mut bomb = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        bomb.write_all(&vec![b' '; WEBFETCH_MAX_BYTES + 1024])
            .unwrap();
        let bomb = bomb.finish().unwrap();
        let (address, _, server) = answering_server(move |request| match path_of(request) {
            "/gzip" => reply(
                "200 OK",
                &[("Content-Type", "text/html"), ("Content-Encoding", "gzip")],
                &gzip,
            ),
            "/deflate" => reply(
                "200 OK",
                &[
                    ("Content-Type", "application/json"),
                    ("Content-Encoding", "deflate"),
                ],
                &zlib,
            ),
            "/bomb" => reply(
                "200 OK",
                &[("Content-Type", "text/plain"), ("Content-Encoding", "gzip")],
                &bomb,
            ),
            _ => reply(
                "200 OK",
                &[
                    ("Content-Type", "text/plain"),
                    ("Content-Encoding", "compress"),
                ],
                b"\x1f\x9d",
            ),
        })
        .await;
        let output = fetch(json!({"url": format!("http://{address}/gzip")}))
            .await
            .unwrap();
        assert_eq!(output.text, "unpacked page text");
        let output = fetch(json!({"url": format!("http://{address}/deflate")}))
            .await
            .unwrap();
        assert_eq!(output.text, r#"{"deflated": true}"#);
        let error = fetch(json!({"url": format!("http://{address}/bomb")}))
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("is larger than the 6.0 MB webfetch reads"),
            "{error}"
        );
        let error = fetch(json!({"url": format!("http://{address}/other")}))
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("came compressed as \"compress\""),
            "{error}"
        );
        server.abort();
    }

    #[tokio::test]
    async fn a_page_is_read_in_the_character_set_it_names() {
        let (address, _, server) = answering_server(|request| match path_of(request) {
            // こころ in Shift_JIS, named only by the page.
            "/sjis" => reply(
                "200 OK",
                &[("Content-Type", "text/html")],
                b"<html><head><meta http-equiv=\"Content-Type\" content=\"text/html;charset=Shift_JIS\"></head><body><p>\x82\xb1\x82\xb1\x82\xeb</p></body></html>",
            ),
            // Привет in KOI8-R, named by the header.
            "/koi8" => reply("200 OK", &[("Content-Type", "text/plain; charset=koi8-r")], b"\xf0\xd2\xc9\xd7\xc5\xd4"),
            // Source code served as octet-stream is still text.
            _ => reply("200 OK", &[("Content-Type", "application/octet-stream")], b"fn main() {}\n"),
        })
        .await;
        assert_eq!(
            fetch(json!({"url": format!("http://{address}/sjis")}))
                .await
                .unwrap()
                .text,
            "こころ"
        );
        assert_eq!(
            fetch(json!({"url": format!("http://{address}/koi8")}))
                .await
                .unwrap()
                .text,
            "Привет"
        );
        assert_eq!(
            fetch(json!({"url": format!("http://{address}/main.rs")}))
                .await
                .unwrap()
                .text,
            "fn main() {}\n"
        );
        server.abort();
    }

    #[tokio::test]
    async fn a_bot_check_or_an_error_page_says_what_happened_and_what_to_try() {
        let (address, _, server) = answering_server(|request| match path_of(request) {
            "/challenge" => reply(
                "403 Forbidden",
                &[("Content-Type", "text/html"), ("cf-mitigated", "challenge")],
                b"<title>Just a moment...</title>",
            ),
            "/client-check" => reply(
                "200 OK",
                &[("Content-Type", "text/html")],
                b"<html><head><link href=\"/_fs-ch-1T1/assets/styles.css\"><title>Client Challenge</title></head><body><noscript>Please enable JavaScript</noscript></body></html>",
            ),
            "/api" => reply(
                "404 Not Found",
                &[("Content-Type", "application/json")],
                br#"{"message":"Not Found","documentation_url":"https://docs.example/rest"}"#,
            ),
            "/busy" => reply(
                "429 Too Many Requests",
                &[("Content-Type", "text/html"), ("Retry-After", "30")],
                b"<html><head><title>Slow down</title></head><body>...</body></html>",
            ),
            _ => reply(
                "503 Service Unavailable",
                &[("Content-Type", "text/html")],
                b"<html><head><title>Down for maintenance</title></head></html>",
            ),
        })
        .await;
        let failure = |path: &'static str| async move {
            fetch(json!({"url": format!("http://{address}{path}")}))
                .await
                .unwrap_err()
                .to_string()
        };
        let challenge = failure("/challenge").await;
        assert!(
            challenge.contains(&format!(
                "http://{address}/challenge answered with a bot check from Cloudflare (HTTP 403) instead of the page"
            )),
            "{challenge}"
        );
        assert!(
            challenge.contains("fetching it again will not help"),
            "{challenge}"
        );
        let check = failure("/client-check").await;
        assert!(
            check.contains("a bot check from Fastly (HTTP 200)"),
            "{check}"
        );
        let api = failure("/api").await;
        assert!(
            api.contains("answered HTTP 404 (Not Found): there is no page at this address."),
            "{api}"
        );
        assert!(
            api.ends_with(r#"The server said: {"message":"Not Found","documentation_url":"https://docs.example/rest"}"#),
            "{api}"
        );
        let busy = failure("/busy").await;
        assert!(busy.contains("It asks to wait 30 seconds."), "{busy}");
        assert!(busy.ends_with("The server said: Slow down"), "{busy}");
        let down = failure("/down").await;
        assert!(down.contains("HTTP 503 (Service Unavailable)"), "{down}");
        assert!(down.contains("This is on the site's side"), "{down}");
        assert!(!down.contains("HTTP status server error"), "{down}");
        server.abort();
    }

    #[tokio::test]
    async fn a_pdf_or_an_image_is_attached_and_another_file_is_saved() {
        let pdf = b"%PDF-1.4\n1 0 obj<<>>endobj\ntrailer<<>>\n%%EOF\n".to_vec();
        let png = STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC")
            .unwrap();
        let (served_pdf, served_png) = (pdf.clone(), png.clone());
        let (address, _, server) = answering_server(move |request| match path_of(request) {
            "/paper.pdf" => reply(
                "200 OK",
                &[("Content-Type", "application/pdf")],
                &served_pdf,
            ),
            "/dot.png" => reply("200 OK", &[("Content-Type", "image/png")], &served_png),
            _ => reply(
                "200 OK",
                &[("Content-Type", "application/zip")],
                b"PK\x03\x04\x14\0\0\0",
            ),
        })
        .await;
        let output = fetch(json!({"url": format!("http://{address}/paper.pdf")}))
            .await
            .unwrap();
        assert!(
            output.text.starts_with(&format!(
                "PDF fetched from http://{address}/paper.pdf (45 bytes), attached for you to read."
            )),
            "{}",
            output.text
        );
        assert_eq!(output.metadata["mime"], "application/pdf");
        let saved = output.metadata["attachments"][0]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(Path::new(&saved).extension().unwrap(), "pdf", "{saved}");
        assert_eq!(std::fs::read(&saved).unwrap(), pdf);
        let image = fetch(json!({"url": format!("http://{address}/dot.png")}))
            .await
            .unwrap();
        assert!(
            image.text.starts_with("Image fetched from"),
            "{}",
            image.text
        );
        assert_eq!(image.metadata["attachments"].as_array().unwrap().len(), 1);
        let archive = fetch(json!({"url": format!("http://{address}/release.zip")}))
            .await
            .unwrap();
        assert!(
            archive.text.starts_with(&format!(
                "http://{address}/release.zip is a file of type application/zip (8 bytes), not a page that reads as text. It was saved to: "
            )),
            "{}",
            archive.text
        );
        for output in [&output, &image, &archive] {
            if let Some(path) = output.metadata["path"].as_str() {
                let _ = std::fs::remove_file(path);
            }
        }
        server.abort();
    }

    #[tokio::test]
    async fn an_address_written_without_a_scheme_is_fetched() {
        let (address, requests, server) = answering_server(|_| {
            reply(
                "200 OK",
                &[("Content-Type", "text/plain")],
                b"no-scheme-proof",
            )
        })
        .await;
        let output = fetch(json!({"url": format!("{address}/page")}))
            .await
            .unwrap();
        assert_eq!(output.text, "no-scheme-proof");
        assert!(requests.lock().unwrap()[0].starts_with("GET /page HTTP/1.1"));
        let error = fetch(json!({"url": "notes"})).await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("webfetch needs a full web address such as https://example.com/page"),
            "{error}"
        );
        let error = fetch(json!({"url": "file:///etc/hosts"}))
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("For a file on this computer, use read."),
            "{error}"
        );
        server.abort();
    }

    #[tokio::test]
    async fn a_connection_that_fails_says_why() {
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = closed.local_addr().unwrap();
        drop(closed);
        let refused = fetch(json!({"url": format!("http://{address}/")}))
            .await
            .unwrap_err();
        assert!(
            refused.to_string().contains(&format!(
                "Nothing is listening at 127.0.0.1:{} on this computer (the connection was refused).",
                address.port()
            )),
            "{refused}"
        );
        let unknown = fetch(json!({"url": "https://no-such-host.invalid/page"}))
            .await
            .unwrap_err();
        assert!(
            unknown.to_string().contains(
                "Could not find the site no-such-host.invalid: the name does not resolve"
            ),
            "{unknown}"
        );
    }

    #[tokio::test]
    async fn an_empty_page_or_one_built_by_scripts_says_so() {
        let shell = format!(
            "<!doctype html><html><head><title>Registry</title><script>{}</script></head><body><div id=\"app\"></div></body></html>",
            "var x = 1;".repeat(400)
        );
        let (address, _, server) = answering_server(move |request| match path_of(request) {
            "/empty" => reply("200 OK", &[("Content-Type", "text/html")], b""),
            _ => reply("200 OK", &[("Content-Type", "text/html")], shell.as_bytes()),
        })
        .await;
        let empty = fetch(json!({"url": format!("http://{address}/empty")}))
            .await
            .unwrap();
        assert_eq!(
            empty.text,
            format!("http://{address}/empty answered HTTP 200 with an empty page.")
        );
        let app = fetch(json!({"url": format!("http://{address}/app")}))
            .await
            .unwrap();
        assert!(
            app.text.starts_with(
                "Registry\n\n[This page has almost no text without JavaScript (1 words"
            ),
            "{}",
            app.text
        );
        server.abort();
    }

    struct EchoInvoker;

    #[async_trait]
    impl haarness_core::ToolInvoker for EchoInvoker {
        async fn invoke(&self, name: &str, arguments: Value) -> CoreResult<ToolOutput> {
            if name == "fail" {
                return Err(CoreError::Tool("expected failure".into()));
            }
            Ok(ToolOutput {
                text: format!("{name}:ok"),
                metadata: arguments,
            })
        }

        fn side_effectful_for(&self, name: &str, _arguments: &Value) -> CoreResult<bool> {
            Ok(name == "write")
        }
    }

    #[tokio::test]
    async fn multiedit_is_ordered_and_atomic() {
        let workspace =
            std::env::temp_dir().join(format!("haarness-multiedit-{}", uuid::Uuid::now_v7()));
        tokio::fs::create_dir_all(&workspace).await.unwrap();
        tokio::fs::write(workspace.join("sample.txt"), "one two two\n")
            .await
            .unwrap();
        let registry = NativeToolRegistry::new(workspace.clone());
        registry
            .get("multiedit")
            .unwrap()
            .execute(
                json!({"path":"sample.txt","edits":[
                    {"old":"one","new":"first"},
                    {"old":"two","new":"second","replaceAll":true}
                ]}),
                composite_context(&workspace),
            )
            .await
            .unwrap();
        assert_eq!(
            tokio::fs::read_to_string(workspace.join("sample.txt"))
                .await
                .unwrap(),
            "first second second\n"
        );
        let failed = registry
            .get("multiedit")
            .unwrap()
            .execute(
                json!({"path":"sample.txt","edits":[
                    {"old":"first","new":"changed"},
                    {"old":"missing","new":"never"}
                ]}),
                composite_context(&workspace),
            )
            .await;
        assert!(failed.is_err());
        assert_eq!(
            tokio::fs::read_to_string(workspace.join("sample.txt"))
                .await
                .unwrap(),
            "first second second\n"
        );
        let _ = tokio::fs::remove_dir_all(workspace).await;
    }

    /// Counts how many invocations overlap, so a test can prove that batch
    /// really fans parallel-safe calls out instead of walking them.
    struct OverlapInvoker {
        active: std::sync::atomic::AtomicUsize,
        peak: std::sync::atomic::AtomicUsize,
    }

    #[async_trait]
    impl haarness_core::ToolInvoker for OverlapInvoker {
        async fn invoke(&self, name: &str, arguments: Value) -> CoreResult<ToolOutput> {
            use std::sync::atomic::Ordering;
            let now = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(now, Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(60)).await;
            self.active.fetch_sub(1, Ordering::SeqCst);
            Ok(ToolOutput {
                text: format!("{name}:ok"),
                metadata: arguments,
            })
        }

        fn side_effectful_for(&self, name: &str, _arguments: &Value) -> CoreResult<bool> {
            Ok(name == "write")
        }

        fn parallel_safe(&self, name: &str, _arguments: &Value) -> bool {
            matches!(name, "task" | "read")
        }
    }

    #[tokio::test]
    async fn batch_fans_out_task_delegations_and_keeps_mutations_as_barriers() {
        let invoker = Arc::new(OverlapInvoker {
            active: std::sync::atomic::AtomicUsize::new(0),
            peak: std::sync::atomic::AtomicUsize::new(0),
        });
        let mut context = composite_context(Path::new("."));
        context.invoker = Some(invoker.clone());
        let output = BatchTool
            .execute(
                json!({"tool_calls":[
                    {"tool":"task","parameters":{"description":"audit a"}},
                    {"tool":"task","parameters":{"description":"audit b"}},
                    {"tool":"task","parameters":{"description":"audit c"}}
                ]}),
                context,
            )
            .await
            .unwrap();
        assert_eq!(output.metadata["failures"], 0);
        assert_eq!(
            invoker.peak.load(std::sync::atomic::Ordering::SeqCst),
            3,
            "three independent delegations must run side by side"
        );

        let invoker = Arc::new(OverlapInvoker {
            active: std::sync::atomic::AtomicUsize::new(0),
            peak: std::sync::atomic::AtomicUsize::new(0),
        });
        let mut context = composite_context(Path::new("."));
        context.invoker = Some(invoker.clone());
        BatchTool
            .execute(
                json!({"tool_calls":[
                    {"tool":"write","parameters":{"path":"a"}},
                    {"tool":"write","parameters":{"path":"b"}}
                ]}),
                context,
            )
            .await
            .unwrap();
        assert_eq!(
            invoker.peak.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "mutations stay ordered"
        );
        let registry = NativeToolRegistry::new(std::env::temp_dir());
        assert!(registry.get("task").unwrap().parallel_safe(&json!({})));
        assert!(!registry.get("write").unwrap().parallel_safe(&json!({})));
    }

    #[tokio::test]
    async fn batch_keeps_order_and_reports_individual_failures() {
        let mut context = composite_context(Path::new("."));
        context.invoker = Some(Arc::new(EchoInvoker));
        let output = BatchTool
            .execute(
                json!({"tool_calls":[
                    {"tool":"read","parameters":{"n":1}},
                    {"tool":"fail","parameters":{}},
                    {"tool":"grep","parameters":{"n":3}}
                ]}),
                context,
            )
            .await
            .unwrap();
        assert_eq!(output.metadata["failures"], 1);
        assert_eq!(output.metadata["results"][0]["tool"], "read");
        assert_eq!(
            output.metadata["results"][1]["error"],
            "tool error: expected failure"
        );
        assert_eq!(output.metadata["results"][2]["metadata"]["n"], 3);
    }

    /// What a script returned reached the model whole. A string came as
    /// one JSON literal, its lines run together as `\n`, so its saved file
    /// was one line `read` and `grep` could not get through; it comes as
    /// itself now, and anything else as JSON laid out.
    #[tokio::test]
    async fn code_modes_answer_is_cut_for_the_model() {
        if !WorkflowExecutor::default().capability().executable {
            eprintln!("Bun unavailable; skipping portable code-mode execution test");
            return;
        }
        let mut context = composite_context(Path::new("."));
        context.invoker = Some(Arc::new(EchoInvoker));
        let run = |code: &str| {
            let (code, context) = (code.to_owned(), context.clone());
            async move { ExecuteTool.execute(json!({ "code": code }), context).await }
        };
        let output = run("return 'c'.repeat(120000)").await.unwrap();
        assert!(output.text.len() < 52 * 1024, "{}", output.text.len());
        assert!(output.text.starts_with(&"c".repeat(50 * 1024)));
        assert_eq!(output.metadata["result"].as_str().unwrap().len(), 120_000);
        let file = output.metadata["outputPath"].as_str().unwrap();
        assert_eq!(std::fs::read_to_string(file).unwrap(), "c".repeat(120_000));
        std::fs::remove_file(file).unwrap();

        let lines = (0..3_000)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let output = run("return Array.from({ length: 3000 }, (_, n) => `line ${n}`).join('\\n')")
            .await
            .unwrap();
        assert!(
            output.text.starts_with("line 0\nline 1\nline 2\n"),
            "{:.40}",
            output.text
        );
        assert_eq!(
            output
                .text
                .lines()
                .take_while(|line| line.starts_with("line "))
                .count(),
            2_000
        );
        let file = output.metadata["outputPath"].as_str().unwrap();
        assert_eq!(std::fs::read_to_string(file).unwrap(), lines);
        std::fs::remove_file(file).unwrap();

        let short = run("return 'done'").await.unwrap();
        assert_eq!(
            (short.text.as_str(), &short.metadata),
            ("done", &json!({"result": "done"}))
        );
        let object = run("return { rows: [1, 2], note: 'ok' }").await.unwrap();
        assert_eq!(
            object.text,
            serde_json::to_string_pretty(&json!({"rows": [1, 2], "note": "ok"})).unwrap()
        );
        // Short values nested deep, which laying out makes many times as
        // long, are laid out all the same.
        for (code, value) in [
            (
                "return { m: [[0, 0, 0], [0, 0, 0], [0, 0, 0]] }",
                json!({"m": [[0, 0, 0], [0, 0, 0], [0, 0, 0]]}),
            ),
            (
                "return { a: [{ b: [{ c: [1, 2] }] }] }",
                json!({"a": [{"b": [{"c": [1, 2]}]}]}),
            ),
        ] {
            let nested = run(code).await.unwrap();
            assert_eq!(nested.text, serde_json::to_string_pretty(&value).unwrap());
        }
        // A list past 2,000 lines laid out comes whole on one line when
        // that fits, and is cut laid out when it does not.
        let ids = run("return Array.from({ length: 2500 }, (_, n) => n)")
            .await
            .unwrap();
        assert_eq!(
            ids.text,
            serde_json::to_string(&(0..2_500).collect::<Vec<_>>()).unwrap()
        );
        assert_eq!(ids.metadata.get("outputPath"), None);
        let many = run("return Array.from({ length: 20000 }, (_, n) => n)")
            .await
            .unwrap();
        assert!(
            many.text.starts_with("[\n  0,\n  1,\n"),
            "{:.40}",
            many.text
        );
        let file = many.metadata["outputPath"].as_str().unwrap();
        let saved = std::fs::read_to_string(file).unwrap();
        assert_eq!(
            saved,
            serde_json::to_string_pretty(&(0..20_000).collect::<Vec<_>>()).unwrap()
        );
        std::fs::remove_file(file).unwrap();
    }

    #[tokio::test]
    async fn code_mode_calls_only_mcp_tools_in_confined_runtime() {
        if !WorkflowExecutor::default().capability().executable {
            eprintln!("Bun unavailable; skipping portable code-mode execution test");
            return;
        }
        let mut context = composite_context(Path::new("."));
        context.invoker = Some(Arc::new(EchoInvoker));
        let output = ExecuteTool
            .execute(
                json!({"code":"return (await tool('mcp__demo__echo', { value: 42 })).metadata"}),
                context.clone(),
            )
            .await
            .unwrap();
        assert_eq!(output.metadata["result"]["value"], 42);

        let refused = ExecuteTool
            .execute(
                json!({"code":"return await tool('read', { path: 'secret' })"}),
                context,
            )
            .await
            .unwrap_err();
        assert!(refused.to_string().contains("mcp__-prefixed"));
    }
    #[tokio::test]
    async fn parity_media_and_code_budgets_can_be_relaxed_without_bypassing_tool_boundaries() {
        let workspace =
            std::env::temp_dir().join(format!("haarness-budget-parity-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&workspace).unwrap();
        let file = std::fs::File::create(workspace.join("large.pdf")).unwrap();
        file.set_len(11 * 1024 * 1024).unwrap();
        let registry = NativeToolRegistry::new(workspace.clone());
        let mut context = composite_context(&workspace);
        assert!(
            registry
                .get("read")
                .unwrap()
                .execute(json!({"path":"large.pdf"}), context.clone())
                .await
                .is_ok()
        );
        context.execution.media_max_bytes = 10 * 1024 * 1024;
        assert!(
            registry
                .get("read")
                .unwrap()
                .execute(json!({"path":"large.pdf"}), context.clone())
                .await
                .unwrap_err()
                .to_string()
                .contains("inline media limit")
        );
        context.invoker = Some(Arc::new(EchoInvoker));
        context.execution.code_max_calls = 1;
        let code = "await tool('mcp__demo__echo', {}); return await tool('mcp__demo__echo', {})";
        assert!(
            ExecuteTool
                .execute(json!({"code":code}), context.clone())
                .await
                .unwrap_err()
                .to_string()
                .contains("exceeded 1 tool calls")
        );
        context.execution.code_max_calls = 0;
        context.execution.code_timeout_ms = 0;
        assert!(
            ExecuteTool
                .execute(json!({"code":code}), context.clone())
                .await
                .is_ok()
        );
        context.execution.code_max_source_bytes = 10;
        assert!(
            ExecuteTool
                .execute(json!({"code":code}), context)
                .await
                .is_err()
        );
        std::fs::remove_dir_all(workspace).unwrap();
    }

    /// An MCP server that accepts a call and never answers.
    struct HungMcp;

    #[async_trait]
    impl McpRegistry for HungMcp {
        fn tool_snapshot(&self) -> Vec<ToolDefinition> {
            Vec::new()
        }
        async fn list(&self) -> CoreResult<Vec<haarness_protocol::McpServerInfo>> {
            Ok(Vec::new())
        }
        async fn configure(
            &self,
            _name: &str,
            _config: haarness_protocol::McpConfigureRequest,
        ) -> CoreResult<haarness_protocol::McpServerInfo> {
            unreachable!()
        }
        async fn reconnect(&self, _name: &str) -> CoreResult<haarness_protocol::McpServerInfo> {
            unreachable!()
        }
        async fn disconnect(&self, _name: &str) -> CoreResult<haarness_protocol::McpServerInfo> {
            unreachable!()
        }
        async fn tools(&self, _name: &str) -> CoreResult<Vec<ToolDefinition>> {
            Ok(Vec::new())
        }
        async fn call(
            &self,
            _name: &str,
            _tool: &str,
            _arguments: Value,
        ) -> CoreResult<ToolOutput> {
            std::future::pending().await
        }
        async fn resources(&self, _name: &str) -> CoreResult<Vec<Value>> {
            Ok(Vec::new())
        }
        async fn resource_templates(&self, _name: &str) -> CoreResult<Vec<Value>> {
            Ok(Vec::new())
        }
        async fn read_resource(&self, _name: &str, _uri: &str) -> CoreResult<Value> {
            unreachable!()
        }
        async fn prompts(&self, _name: &str) -> CoreResult<Vec<Value>> {
            Ok(Vec::new())
        }
        async fn get_prompt(
            &self,
            _name: &str,
            _prompt: &str,
            _arguments: Value,
        ) -> CoreResult<Value> {
            unreachable!()
        }
    }

    /// 200 KB of text a line at a time.
    fn wide_text() -> String {
        format!("{}\n", "r".repeat(99)).repeat(2_000)
    }
    /// 120 KB of JSON on one line, as `JSON.stringify` gives it.
    fn compact_rows() -> String {
        let rows: Vec<Value> = (0..1_500)
            .map(|id| json!({"id": id, "title": format!("row {id}"), "body": "b".repeat(40)}))
            .collect();
        serde_json::to_string(&rows).unwrap()
    }

    /// 52 KiB of JSON indented four spaces a level, as Python's
    /// `json.dumps(rows, indent=4)` writes it: 48 KiB at two spaces.
    fn rows_indented_four() -> String {
        let row = |id: usize| {
            format!(
                "    {{\n        \"id\": {id},\n        \"title\": \"{}\",\n        \"body\": \"{}\",\n        \"owner\": \"{}\",\n        \"state\": \"open\"\n    }}",
                "t".repeat(50),
                "b".repeat(50),
                "o".repeat(50)
            )
        };
        format!(
            "[\n{}\n]",
            (0..200).map(row).collect::<Vec<_>>().join(",\n")
        )
    }

    /// One line of JSON over 50 KiB holding what parsing would change: an
    /// integer past 64 bits, a decimal past 17 digits, a key given twice.
    fn exact_numbers() -> String {
        let row = r#"{"wei":1234567890123456789012345,"rate":0.12345678901234567890123,"key":1,"key":2,"note":"a, [b]: {c} \" d"}"#;
        format!("[{}]", vec![row; 600].join(","))
    }

    /// Answers `wide` with 200 KB of lines beside its structured content
    /// and page, `rows` with 120 KB of one-line JSON, `spaced` with JSON
    /// that fits once laid out, `line` with 120 KB on one line, `tree` with
    /// structured content that uses `truncated` itself, `listing` with
    /// array content, `failing` with a long failure, and anything else
    /// briefly.
    struct WideMcp;

    #[async_trait]
    impl McpRegistry for WideMcp {
        fn tool_snapshot(&self) -> Vec<ToolDefinition> {
            Vec::new()
        }
        async fn list(&self) -> CoreResult<Vec<haarness_protocol::McpServerInfo>> {
            Ok(Vec::new())
        }
        async fn configure(
            &self,
            _name: &str,
            _config: haarness_protocol::McpConfigureRequest,
        ) -> CoreResult<haarness_protocol::McpServerInfo> {
            unreachable!()
        }
        async fn reconnect(&self, _name: &str) -> CoreResult<haarness_protocol::McpServerInfo> {
            unreachable!()
        }
        async fn disconnect(&self, _name: &str) -> CoreResult<haarness_protocol::McpServerInfo> {
            unreachable!()
        }
        async fn tools(&self, _name: &str) -> CoreResult<Vec<ToolDefinition>> {
            Ok(Vec::new())
        }
        async fn call(&self, _name: &str, tool: &str, arguments: Value) -> CoreResult<ToolOutput> {
            let output = |text: String, metadata: Value| Ok(ToolOutput { text, metadata });
            match tool {
                // The same text each call, with what the call was given as
                // its structured content.
                "stamp" => output(rows_indented_four(), arguments),
                "stamp_wide" => output(wide_text(), arguments),
                "wide" => output(
                    wide_text(),
                    json!({"rows": 2000, "mcp_app": {"uri": "ui://rows"}}),
                ),
                "rows" => output(compact_rows(), Value::Null),
                "spaced" => output(rows_indented_four(), json!({"rows": 200})),
                "line" => output("l".repeat(120 * 1024), Value::Null),
                "tree" => output(
                    "t".repeat(80 * 1024),
                    json!({"tree": [{"path": "a"}], "truncated": false}),
                ),
                "listing" => output(wide_text(), json!([1, 2])),
                "numbers" => output(exact_numbers(), Value::Null),
                "found" => output(
                    format!("Found 1500 issues:\n{}", compact_rows()),
                    Value::Null,
                ),
                "failing" => Err(CoreError::Tool(wide_text())),
                _ => output("short".into(), json!({"rows": 1})),
            }
        }
        async fn resources(&self, _name: &str) -> CoreResult<Vec<Value>> {
            Ok(Vec::new())
        }
        async fn resource_templates(&self, _name: &str) -> CoreResult<Vec<Value>> {
            Ok(Vec::new())
        }
        async fn read_resource(&self, _name: &str, _uri: &str) -> CoreResult<Value> {
            unreachable!()
        }
        async fn prompts(&self, _name: &str) -> CoreResult<Vec<Value>> {
            Ok(Vec::new())
        }
        async fn get_prompt(
            &self,
            _name: &str,
            _prompt: &str,
            _arguments: Value,
        ) -> CoreResult<Value> {
            unreachable!()
        }
    }

    async fn call_wide(tool: &str, thread: ThreadId) -> CoreResult<ToolOutput> {
        let projected = McpProjectedTool {
            definition: ToolDefinition {
                name: tool.into(),
                description: "fixture".into(),
                input_schema: json!({"type":"object"}),
            },
            server: "rows".into(),
            registry: Arc::new(WideMcp),
        };
        let mut context = composite_context(&std::env::temp_dir());
        context.thread_id = thread;
        projected.execute(json!({}), context).await
    }

    /// `call_wide` of a `stamp` tool, whose structured content is `stamp`.
    async fn call_stamp(tool: &str, stamp: &Value) -> ToolOutput {
        let projected = McpProjectedTool {
            definition: ToolDefinition {
                name: tool.into(),
                description: "fixture".into(),
                input_schema: json!({"type":"object"}),
            },
            server: "rows".into(),
            registry: Arc::new(WideMcp),
        };
        let context = composite_context(&std::env::temp_dir());
        projected.execute(stamp.clone(), context).await.unwrap()
    }

    /// Whether anything is kept for a script with structured content `stamp`.
    fn kept_for(stamp: &Value) -> bool {
        WHOLE_OUTPUTS
            .lock()
            .iter()
            .any(|kept| &kept.metadata == stamp)
    }

    fn saved(output: &ToolOutput) -> PathBuf {
        PathBuf::from(output.metadata["outputPath"].as_str().unwrap())
    }

    /// An MCP tool's text reached the model whole, however long. It is cut
    /// as a native tool's is, the whole saved for the model to read, and
    /// the script's call that made it gets the whole text and the server's
    /// own metadata, once; the metadata the chat keeps is the server's too.
    #[tokio::test]
    async fn a_long_mcp_result_is_cut_for_the_model_with_the_whole_saved() {
        let thread = ThreadId::new();
        let script = ScriptCall::new();
        let output = script.run(call_wide("wide", thread)).await.unwrap();
        assert!(output.text.len() < 52 * 1024, "{}", output.text.len());
        assert!(
            output.text.contains(
                "The tool call succeeded but its output was truncated. Full output saved to: "
            ),
            "{}",
            &output.text[output.text.len() - 300..]
        );
        assert_eq!(
            std::fs::read_to_string(saved(&output)).unwrap(),
            wide_text()
        );
        assert_eq!(output.metadata["truncated"], true);
        assert_eq!(output.metadata["rows"], 2000);
        assert_eq!(output.metadata["mcp_app"]["uri"], "ui://rows");
        // Another call's script, then this call's (once).
        assert!(
            take_whole_mcp_output(&ScriptCall::new(), &output)
                .await
                .is_none()
        );
        let (text, metadata, file) = take_whole_mcp_output(&script, &output).await.unwrap();
        assert_eq!(text, wide_text());
        assert_eq!(
            metadata,
            json!({"rows": 2000, "mcp_app": {"uri": "ui://rows"}})
        );
        assert!(take_whole_mcp_output(&script, &output).await.is_none());
        std::fs::remove_file(file.unwrap()).unwrap();

        // Array content moves under `structuredContent` beside the cut.
        let listing = call_wide("listing", thread).await.unwrap();
        assert_eq!(listing.metadata["structuredContent"], json!([1, 2]));
        std::fs::remove_file(saved(&listing)).unwrap();

        // A short one is as the server sent it, and a file a server names,
        // even one its own call saved, is never read for a script: it gets
        // the whole only for a text that starts with the cut one (hooks may
        // add to it), and what was kept for the call goes either way.
        let short_call = ScriptCall::new();
        let short = short_call.run(call_wide("short", thread)).await.unwrap();
        assert_eq!(
            (short.text.as_str(), &short.metadata),
            ("short", &json!({"rows": 1}))
        );
        let spoofed = ToolOutput {
            text: "short".into(),
            metadata: json!({"truncated": true, "outputPath": "/etc/hosts"}),
        };
        assert!(take_whole_mcp_output(&short_call, &spoofed).await.is_none());
        for longer in [false, true] {
            let script = ScriptCall::new();
            let real = script.run(call_wide("wide", thread)).await.unwrap();
            let named = ToolOutput {
                text: if longer {
                    "x".repeat(real.text.len() + 1)
                } else {
                    "short".into()
                },
                metadata: json!({"truncated": true, "outputPath": saved(&real)}),
            };
            assert!(take_whole_mcp_output(&script, &named).await.is_none());
            assert!(take_whole_mcp_output(&script, &real).await.is_none());
            std::fs::remove_file(saved(&real)).unwrap();
        }
        let script = ScriptCall::new();
        let real = script.run(call_wide("wide", thread)).await.unwrap();
        let hooked = ToolOutput {
            text: format!("{}\n\n<hook-context>\nnoted\n</hook-context>", real.text),
            metadata: real.metadata.clone(),
        };
        assert!(take_whole_mcp_output(&script, &hooked).await.is_some());
        std::fs::remove_file(saved(&real)).unwrap();
    }

    /// Structured content with a `truncated` of its own moved under
    /// `structuredContent` once the text was cut, so a workflow's
    /// `result.metadata.tree` was gone; a script now gets it as sent.
    #[tokio::test]
    async fn structured_content_naming_truncated_stays_the_servers_for_scripts() {
        let script = ScriptCall::new();
        let output = script
            .run(call_wide("tree", ThreadId::new()))
            .await
            .unwrap();
        assert_eq!(
            output.metadata["structuredContent"],
            json!({"tree": [{"path": "a"}], "truncated": false})
        );
        assert_eq!(output.metadata["truncated"], true);
        let (text, metadata, file) = take_whole_mcp_output(&script, &output).await.unwrap();
        assert_eq!(text.len(), 80 * 1024);
        assert_eq!(
            metadata,
            json!({"tree": [{"path": "a"}], "truncated": false})
        );
        std::fs::remove_file(file.unwrap()).unwrap();
    }

    /// Text on one line came to the model as its first 2,000 characters,
    /// and the saved file could not be read by line: one-line JSON is now
    /// laid out a value a line (and shown up to 2,000 of its lines), and any other
    /// long line fills the 50 KiB.
    #[tokio::test]
    async fn a_long_single_line_reaches_the_model_as_fifty_kib_and_reads_back_by_line() {
        let thread = ThreadId::new();
        let script = ScriptCall::new();
        let rows = script.run(call_wide("rows", thread)).await.unwrap();
        let preview = rows
            .text
            .split("\n\nThe tool call succeeded")
            .next()
            .unwrap();
        // Two thousand whole lines of it, as a native tool's output keeps.
        assert_eq!(preview.lines().count(), 2_000);
        assert!(preview.len() > 30 * 1024, "{}", preview.len());
        assert!(
            preview.starts_with("[\n  {\n    \"id\": 0,"),
            "{}",
            &preview[..60]
        );
        let file = std::fs::read_to_string(saved(&rows)).unwrap();
        assert!(file.lines().all(|line| line.len() < 200));
        assert_eq!(
            serde_json::from_str::<Value>(&file).unwrap(),
            serde_json::from_str::<Value>(&compact_rows()).unwrap()
        );
        // A script still gets the text as the server wrote it.
        let (text, _, file) = take_whole_mcp_output(&script, &rows).await.unwrap();
        assert_eq!(text, compact_rows());
        std::fs::remove_file(file.unwrap()).unwrap();

        let line = call_wide("line", thread).await.unwrap();
        assert!(
            line.text.starts_with(&"l".repeat(50 * 1024)),
            "{}",
            &line.text[..80]
        );
        std::fs::remove_file(saved(&line)).unwrap();
    }

    /// Indenting JSON by parsing and writing it again turned an integer past
    /// 64 bits into `1.2345678901234568e24`, rounded a long decimal and kept
    /// one of two same keys; only whitespace is added now.
    #[tokio::test]
    async fn indented_json_keeps_every_value_as_the_server_wrote_it() {
        let thread = ThreadId::new();
        let numbers = call_wide("numbers", thread).await.unwrap();
        let file = std::fs::read_to_string(saved(&numbers)).unwrap();
        let unspaced = |text: &str| {
            // Whitespace outside strings only: the note holds none of it.
            text.replace(['\n', ' '], "")
                .replace("a,[b]:{c}\\\"d", "a, [b]: {c} \\\" d")
        };
        assert_eq!(unspaced(&file), unspaced(&exact_numbers()));
        assert!(numbers.text.contains("\"wei\": 1234567890123456789012345,"));
        assert!(
            numbers
                .text
                .contains("\"rate\": 0.12345678901234567890123,")
        );
        assert!(numbers.text.contains("\"key\": 1,\n    \"key\": 2,"));
        assert!(numbers.text.contains(r#""note": "a, [b]: {c} \" d""#));
        assert!(file.lines().all(|line| line.len() < 80));
        std::fs::remove_file(saved(&numbers)).unwrap();
        // JSON after a heading, as a long line of the text, reads by line too.
        let found = call_wide("found", thread).await.unwrap();
        assert!(
            found
                .text
                .starts_with("Found 1500 issues:\n[\n  {\n    \"id\": 0,")
        );
        let file = std::fs::read_to_string(saved(&found)).unwrap();
        assert!(file.lines().all(|line| line.len() < 200));
        std::fs::remove_file(saved(&found)).unwrap();
        assert_eq!(
            indent_json("{\"a\":[],\"b\":{ },\"c\":[1,{\"d\":null}]}"),
            "{\n  \"a\": [],\n  \"b\": {},\n  \"c\": [\n    1,\n    {\n      \"d\": null\n    }\n  ]\n}"
        );
    }

    /// JSON over 50 KiB only for its wide indents was laid out to 48 KiB
    /// and then said to be truncated by 0 bytes, with a file to read for
    /// nothing; it now comes whole, and a script still gets the server's
    /// text.
    #[tokio::test]
    async fn json_that_fits_once_laid_out_is_not_cut() {
        let thread = ThreadId::new();
        let script = ScriptCall::new();
        let output = script.run(call_wide("spaced", thread)).await.unwrap();
        assert!(
            !output.text.contains("truncated"),
            "{}",
            &output.text[output.text.len() - 300..]
        );
        assert_eq!(output.metadata, json!({"rows": 200}));
        assert!(
            output.text.starts_with("[\n  {\n    \"id\": 0,\n"),
            "{:.60}",
            output.text
        );
        assert_eq!(
            serde_json::from_str::<Value>(&output.text).unwrap(),
            serde_json::from_str::<Value>(&rows_indented_four()).unwrap()
        );
        // Matched whole: another call's script, or a text with more after
        // it, gets the text as it is.
        assert!(
            take_whole_mcp_output(&ScriptCall::new(), &output)
                .await
                .is_none()
        );
        let (text, metadata, file) = take_whole_mcp_output(&script, &output).await.unwrap();
        assert_eq!(
            (text, metadata, file),
            (rows_indented_four(), json!({"rows": 200}), None)
        );
        assert!(take_whole_mcp_output(&script, &output).await.is_none());
        let script = ScriptCall::new();
        let output = script.run(call_wide("spaced", thread)).await.unwrap();
        let longer = ToolOutput {
            text: format!("{}\n\nmore", output.text),
            metadata: output.metadata.clone(),
        };
        assert!(take_whole_mcp_output(&script, &longer).await.is_none());

        // A resource read's text, and a failure's, are not cut either.
        let directory =
            std::env::temp_dir().join(format!("haarness-laid-out-{}", uuid::Uuid::now_v7()));
        for failed in [false, true] {
            let (cut, saved) = cut_mcp_text(rows_indented_four(), &directory, failed)
                .await
                .unwrap();
            assert_eq!((cut.text, saved), (output.text.clone(), None));
        }
        assert!(!directory.exists());
    }

    /// A result that fit once laid out was kept for a script by its text
    /// alone, the oldest first, and the model's own calls kept theirs too,
    /// so a script calling a tool after the model had (that tool, or
    /// another with the same text) got the model's call's structured
    /// content. Each script's call now gets its own, and nothing is kept
    /// for the model's calls or once a script's call is over.
    #[tokio::test]
    async fn a_script_gets_its_own_calls_result_not_another_with_the_same_text() {
        let run = uuid::Uuid::now_v7().to_string();
        let stamp = |call: u32| json!({"test": run, "call": call});
        for tool in ["stamp", "stamp_wide"] {
            let script = ScriptCall::new();
            let first = script.run(call_stamp(tool, &stamp(1))).await;
            let (_, metadata, _) = take_whole_mcp_output(&script, &first).await.unwrap();
            assert_eq!(metadata, stamp(1));
            // The model's calls, of this tool and of one with the same text.
            let model = call_stamp(tool, &stamp(2)).await;
            let other = call_stamp(tool, &json!({"test": run, "other": true})).await;
            // A cut text differs only in the file it names.
            assert_eq!(model.text == other.text, tool == "stamp");
            assert!(!kept_for(&stamp(2)));
            assert!(!kept_for(&json!({"test": run, "other": true})));
            // Two scripts' calls kept side by side, as `parallel` makes them.
            let (third, fourth) = (ScriptCall::new(), ScriptCall::new());
            let three = third.run(call_stamp(tool, &stamp(3))).await;
            let four = fourth.run(call_stamp(tool, &stamp(4))).await;
            assert_eq!(three.text == four.text, tool == "stamp");
            let (text, metadata, _) = take_whole_mcp_output(&fourth, &four).await.unwrap();
            assert_eq!(metadata, stamp(4));
            let (text_three, metadata, _) = take_whole_mcp_output(&third, &three).await.unwrap();
            assert_eq!(metadata, stamp(3));
            assert_eq!(text, text_three);
            // A call the script never takes leaves nothing once it is over.
            let lost = ScriptCall::new();
            let five = lost.run(call_stamp(tool, &stamp(5))).await;
            assert!(kept_for(&stamp(5)));
            drop(lost);
            assert!(!kept_for(&stamp(5)));
            for output in [&first, &model, &other, &three, &four, &five] {
                if output.metadata["truncated"] == true {
                    std::fs::remove_file(saved(output)).unwrap();
                }
            }
        }
    }

    /// The bounded layout gave up on JSON it would make more than four
    /// times as long: a short value nested deep (`{"m":[[0,0,0],…]}`) came
    /// on one line where pretty-printing laid it out, and 80 KB of digits
    /// three levels down was saved as one line. Short JSON is laid out as
    /// pretty-printing does, and longer JSON that would grow too much keeps
    /// a value a line, indented less deep.
    #[test]
    fn json_is_laid_out_as_pretty_printing_does_or_indented_less_deep() {
        // Values 32 levels deep, the deepest laid out.
        let deepest = (0..31).fold(json!([1, {}]), |inner, _| json!([inner]));
        for value in [
            json!({"m": [[0, 0, 0], [0, 0, 0], [0, 0, 0]]}),
            json!({"a": [{"b": [{"c": [1, 2]}]}]}),
            json!([[], {}, [[]], {"e": {}}]),
            json!({"s": "a, [b]: {c} \" d\\", "n": null, "t": true, "u": "é\u{0}"}),
            json!(1.5),
            deepest,
        ] {
            let compact = serde_json::to_string(&value).unwrap();
            assert_eq!(
                indent_json(&compact),
                serde_json::to_string_pretty(&value).unwrap()
            );
        }
        let deeper = format!("{}1,2{}", "[".repeat(33), "]".repeat(33));
        assert!(indent_json(&deeper).contains(&format!("\n{}[1,2]\n", "  ".repeat(32))));

        let series = json!({"result": {"series": (0..40_000).map(|n| n % 10).collect::<Vec<_>>()}});
        let compact = serde_json::to_string(&series).unwrap();
        let laid_out = indent_json(&compact);
        assert!(laid_out.len() <= 4 * compact.len(), "{}", laid_out.len());
        assert_eq!(laid_out.lines().count(), 40_006);
        assert!(
            laid_out.starts_with("{\n  \"result\": {\n    \"series\": [\n    0,\n    1,\n"),
            "{laid_out:.80}"
        );
        assert!(laid_out.ends_with("\n    9\n    ]\n  }\n}"));
        assert_eq!(laid_out.replace(['\n', ' '], ""), compact);
    }

    /// Each long line of JSON had a budget of its own of at least 50 KiB,
    /// so a text of many lines of short values nested deep came out about
    /// 25 times as long (a 64 MiB one, 1.6 GB). A text's lines now share
    /// its budget, and a lone long line still gets what the rest leaves.
    #[test]
    fn a_texts_json_lines_share_one_budget() {
        let line = format!("{}{}1{}", "[".repeat(32), "1,".repeat(984), "]".repeat(32));
        let text = vec![line.as_str(); 2_000].join("\n");
        let laid_out = indented_json(&text).unwrap();
        assert!(
            laid_out.len() <= 4 * text.len() + TOOL_OUTPUT_MAX_BYTES,
            "{} from {}",
            laid_out.len(),
            text.len()
        );
        // Each value is on a line of its own, and each line laid out alike.
        let block = laid_out.lines().take(1_049).collect::<Vec<_>>().join("\n");
        assert_eq!(laid_out, vec![block.as_str(); 2_000].join("\n"));
        assert!(block.contains("\n    [\n    [\n"), "{block:.200}");
        assert_eq!(laid_out.replace(['\n', ' '], ""), text.replace('\n', ""));

        // Under 70 KB of prose, one such line is laid out 32 levels deep,
        // as pretty-printing does, which alone it could not be.
        let prose = "Some words on a line of their own.\n".repeat(2_000);
        let laid_out = indented_json(&format!("{prose}{line}\n")).unwrap();
        let pretty = serde_json::to_string_pretty(&serde_json::from_str::<Value>(&line).unwrap());
        assert_eq!(laid_out, format!("{prose}{}\n", pretty.unwrap()));
        assert!(!indent_json(&line).contains(&" ".repeat(64)));
    }

    /// Indenting gave each line two spaces a level, so JSON nested deep grew
    /// with the square of its length: `[[[…]]]` of 200 KB came to 20 GB,
    /// built in memory and saved. What a container 32 levels deep holds now
    /// stays on its line, and JSON that indenting would make more than four
    /// times as long is indented less deep.
    #[tokio::test]
    async fn deeply_nested_json_is_laid_out_within_a_few_times_its_length() {
        let started = std::time::Instant::now();
        let directory =
            std::env::temp_dir().join(format!("haarness-deep-json-{}", uuid::Uuid::now_v7()));
        let arrays = format!("{}{}", "[".repeat(30_000), "]".repeat(30_000));
        let objects = format!("{}1{}", "{\"a\":".repeat(30_000), "}".repeat(30_000));
        for json in [arrays, objects.clone(), format!("Deep:\n{objects}")] {
            let (cut, saved) = cut_mcp_text(json.clone(), &directory, false).await.unwrap();
            assert!(cut.text.len() < 52 * 1024, "{}", cut.text.len());
            let (file, laid_out) = saved.unwrap();
            assert!(laid_out);
            let file = std::fs::read_to_string(file).unwrap();
            assert!(
                file.len() < 2 * json.len(),
                "{} from {}",
                file.len(),
                json.len()
            );
            // Lines 32 levels down and 32 up, only spaces and breaks added.
            assert!(file.lines().count() <= 66, "{}", file.lines().count());
            assert!(file.lines().all(|line| !line.starts_with(&" ".repeat(65))));
            assert_eq!(file.replace(['\n', ' '], ""), json.replace(['\n', ' '], ""));
        }
        // Short values 32 levels deep would be 33 times as long laid out:
        // each is still on a line of its own, indented two levels, not 32.
        let wide = format!(
            "{}{}1{}",
            "[".repeat(32),
            "1,".repeat(30_000),
            "]".repeat(32)
        );
        let (cut, saved) = cut_mcp_text(wide.clone(), &directory, false).await.unwrap();
        let (file, laid_out) = saved.unwrap();
        assert!(laid_out);
        let file = std::fs::read_to_string(file).unwrap();
        assert!(file.len() <= 4 * wide.len(), "{}", file.len());
        assert_eq!(file.lines().count(), 30_065);
        assert!(file.contains("\n    [\n    [\n"));
        assert!(file.lines().all(|line| !line.starts_with("     ")));
        assert_eq!(file.replace(['\n', ' '], ""), wide);
        assert!(cut.text.starts_with(&file[..1_000]));
        std::fs::remove_dir_all(&directory).unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
    }

    /// A failure's text reached the model whole too.
    #[tokio::test]
    async fn a_long_mcp_failure_is_cut_and_says_it_failed() {
        let error = call_wide("failing", ThreadId::new()).await.unwrap_err();
        let CoreError::Tool(text) = error else {
            panic!("{error:?}");
        };
        assert!(text.len() < 52 * 1024, "{}", text.len());
        let path = text
            .split("The tool call failed and its output was truncated. Full output saved to: ")
            .nth(1)
            .and_then(|rest| rest.lines().next())
            .unwrap_or_else(|| panic!("{}", &text[text.len() - 300..]));
        assert_eq!(std::fs::read_to_string(path).unwrap(), wide_text());
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn stop_abandons_an_mcp_call_that_never_answers() {
        let tool = McpProjectedTool {
            definition: ToolDefinition {
                name: "slow__wait".into(),
                description: "waits".into(),
                input_schema: json!({"type":"object"}),
            },
            server: "slow".into(),
            registry: Arc::new(HungMcp),
        };
        let context = composite_context(&std::env::temp_dir());
        let cancel = context.cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            cancel.cancel();
        });
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            tool.execute(json!({}), context),
        )
        .await
        .expect("Stop must end the call");
        assert!(matches!(result, Err(CoreError::Cancelled)), "{result:?}");
    }

    /// Servers `a` (tool `b__c`) and `a__b` (tools `c` and `d`), whose tools
    /// are `mcp__a__b__c` (the first by name has it) and `mcp__a__b__d`; a
    /// call answers with the server it reached.
    struct TwoServers;

    #[async_trait]
    impl McpRegistry for TwoServers {
        fn tool_snapshot(&self) -> Vec<ToolDefinition> {
            ["mcp__a__b__c", "mcp__a__b__d"]
                .into_iter()
                .map(|name| ToolDefinition {
                    name: name.into(),
                    description: "fixture".into(),
                    input_schema: json!({"type":"object"}),
                })
                .collect()
        }
        fn tool_server(&self, tool: &str) -> Option<String> {
            match tool {
                "mcp__a__b__c" => Some("a".into()),
                "mcp__a__b__d" => Some("a__b".into()),
                _ => None,
            }
        }
        async fn list(&self) -> CoreResult<Vec<haarness_protocol::McpServerInfo>> {
            Ok(Vec::new())
        }
        async fn configure(
            &self,
            _name: &str,
            _config: haarness_protocol::McpConfigureRequest,
        ) -> CoreResult<haarness_protocol::McpServerInfo> {
            unreachable!()
        }
        async fn reconnect(&self, _name: &str) -> CoreResult<haarness_protocol::McpServerInfo> {
            unreachable!()
        }
        async fn disconnect(&self, _name: &str) -> CoreResult<haarness_protocol::McpServerInfo> {
            unreachable!()
        }
        async fn tools(&self, _name: &str) -> CoreResult<Vec<ToolDefinition>> {
            Ok(Vec::new())
        }
        async fn call(&self, name: &str, tool: &str, _arguments: Value) -> CoreResult<ToolOutput> {
            Ok(ToolOutput {
                text: format!("{name}|{tool}"),
                metadata: Value::Null,
            })
        }
        async fn resources(&self, _name: &str) -> CoreResult<Vec<Value>> {
            Ok(Vec::new())
        }
        async fn resource_templates(&self, _name: &str) -> CoreResult<Vec<Value>> {
            Ok(Vec::new())
        }
        async fn read_resource(&self, _name: &str, _uri: &str) -> CoreResult<Value> {
            unreachable!()
        }
        async fn prompts(&self, _name: &str) -> CoreResult<Vec<Value>> {
            Ok(Vec::new())
        }
        async fn get_prompt(
            &self,
            _name: &str,
            _prompt: &str,
            _arguments: Value,
        ) -> CoreResult<Value> {
            unreachable!()
        }
    }

    /// A tool reaches the server that listed it, not the one named by the
    /// text before the first `__` of its name.
    #[tokio::test]
    async fn an_mcp_tool_reaches_the_server_that_lists_it() {
        let workspace = std::env::temp_dir();
        let registry = NativeToolRegistry::with_extras(
            workspace.clone(),
            Some(Arc::new(TwoServers)),
            None,
            Vec::new(),
        );
        for (tool, reached) in [
            ("mcp__a__b__c", "a|mcp__a__b__c"),
            ("mcp__a__b__d", "a__b|mcp__a__b__d"),
        ] {
            let output = registry
                .get(tool)
                .unwrap_or_else(|| panic!("{tool} is not offered"))
                .execute(json!({}), composite_context(&workspace))
                .await
                .unwrap();
            assert_eq!(output.text, reached);
        }
        assert_eq!(
            registry.tool_server("mcp__a__b__d").as_deref(),
            Some("a__b")
        );
        assert!(registry.get("mcp__b__c").is_none());
    }
}

/// What reaches the agent's shell from the skill tool and Code Mode: a
/// skill's `!` block is marked as an agent's command, and Code Mode cannot
/// run a shell command at all.
#[cfg(all(test, unix))]
mod agent_shell_tests {
    use super::*;
    use futures::stream;
    use haarness_core::{
        AgentRuntime, EventBus, ModelProvider, PermissionDecision, PermissionRule, ProviderEvent,
        ProviderMessage, ProviderRequest, ProviderStream, RuntimeConfig, StaticProviderRegistry,
    };
    use haarness_protocol::{
        CreateThreadRequest, ItemData, ProviderInfo, RequestId, StartTurnRequest, TurnStatus,
    };
    use haarness_store::SqliteStore;
    use tokio_util::sync::CancellationToken;

    /// Loads the `marks` skill on the first round, then answers.
    struct LoadsSkill;

    #[async_trait]
    impl ModelProvider for LoadsSkill {
        fn id(&self) -> &str {
            "fixture"
        }
        fn info(&self) -> ProviderInfo {
            ProviderInfo {
                id: "fixture".into(),
                name: "Skill fixture".into(),
                authenticated: true,
                models: vec![],
            }
        }
        async fn stream(
            &self,
            request: ProviderRequest,
            _cancel: CancellationToken,
        ) -> CoreResult<ProviderStream> {
            let answered = request
                .messages
                .iter()
                .any(|message| matches!(message, ProviderMessage::ToolResult { .. }));
            let event = if answered {
                ProviderEvent::TextDelta("done".into())
            } else {
                ProviderEvent::ToolCall {
                    call_id: "skill-call".into(),
                    name: "skill".into(),
                    arguments: json!({"name": "marks"}),
                    provider_metadata: Value::Null,
                }
            };
            Ok(Box::pin(stream::iter([
                Ok(event),
                Ok(ProviderEvent::Finished {
                    reason: "stop".into(),
                }),
            ])))
        }
    }

    #[tokio::test]
    async fn a_skill_s_block_is_marked_as_an_agent_s_command_and_names_the_chat() {
        let workspace =
            std::env::temp_dir().join(format!("haarness-skill-markers-{}", uuid::Uuid::now_v7()));
        let skills_root = workspace.join("skills");
        tokio::fs::create_dir_all(skills_root.join("marks"))
            .await
            .unwrap();
        tokio::fs::write(
            skills_root.join("marks/SKILL.md"),
            "---\ndescription: Shows the agent markers\n---\nMarks: !`printf '%s|%s|%s|%s' \"${AGENT-unset}\" \"${HAARNESS-unset}\" \"${AI_AGENT-unset}\" \"${HAARNESS_SESSION_ID-unset}\"`\n",
        )
        .await
        .unwrap();
        let registry = crate::FilesystemSkillRegistry::new(vec![(skills_root, true)]);
        let infos = registry.discover().await.unwrap();
        let tools = NativeToolRegistry::with_extras(
            workspace.clone(),
            None,
            Some(Arc::new(registry)),
            infos,
        );
        let mut config = RuntimeConfig::default();
        for pattern in ["bash:*", "skill:*"] {
            config.base_rules.push(PermissionRule {
                pattern: pattern.into(),
                decision: PermissionDecision::Allow,
            });
        }
        let runtime = AgentRuntime::with_config(
            Arc::new(SqliteStore::in_memory().unwrap()),
            Arc::new(StaticProviderRegistry::new([
                Arc::new(LoadsSkill) as Arc<dyn ModelProvider>
            ])),
            Arc::new(tools),
            EventBus::new(256),
            workspace.clone(),
            String::new(),
            config,
        );
        let thread = runtime
            .create_thread(CreateThreadRequest {
                title: Some("Skill markers".into()),
                provider: Some("fixture".into()),
                model: Some("fixture".into()),
                ..CreateThreadRequest::default()
            })
            .await
            .unwrap();
        let turn = runtime
            .start_turn(
                thread.id,
                StartTurnRequest {
                    request_id: RequestId::new(),
                    text: "load the skill".into(),
                    attachments: vec![],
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
        let status = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let status = runtime.turn(turn.id).await.unwrap().status;
                if !matches!(status, TurnStatus::Queued | TurnStatus::Running) {
                    return status;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the turn settles");
        assert_eq!(status, TurnStatus::Completed);
        // An `AI_AGENT` this test process has names its outer agent and is kept.
        let ai_agent = std::env::var("AI_AGENT")
            .ok()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| haarness_core::AI_AGENT_VALUE.into());
        let expected = format!("Marks: 1|1|{ai_agent}|{}", thread.id);
        let items = runtime.items(thread.id, None).await.unwrap();
        assert!(
            items.iter().any(|item| matches!(&item.data,
                ItemData::ToolResult { name, output, is_error: false, .. }
                    if name == "skill" && output.contains(&expected))),
            "no skill result carried {expected}: {items:?}"
        );
        let _ = tokio::fs::remove_dir_all(workspace).await;
    }

    /// Fails the test if Code Mode reaches the agent's tools at all.
    struct NoTools;

    #[async_trait]
    impl haarness_core::ToolInvoker for NoTools {
        async fn invoke(&self, name: &str, _arguments: Value) -> CoreResult<ToolOutput> {
            panic!("code mode invoked {name}");
        }
        fn side_effectful_for(&self, _name: &str, _arguments: &Value) -> CoreResult<bool> {
            Ok(true)
        }
    }

    /// Code Mode's `execute` calls MCP and browser tools only: neither its
    /// `shell()` nor `tool("bash")` reaches a shell, so it has no command to
    /// mark.
    #[tokio::test]
    async fn code_mode_cannot_run_a_shell_command() {
        let host = McpCodeHost {
            invoker: Arc::new(NoTools),
            calls: std::sync::atomic::AtomicUsize::new(0),
            max_calls: 100,
        };
        let call = |method, params| HostCall {
            run_id: "code".into(),
            request_id: 1,
            method,
            params,
            cancellation: CancellationToken::new(),
        };
        let shell = host
            .request(call(HostRequestMethod::Shell, json!({"command": "env"})))
            .await
            .unwrap_err();
        assert!(
            shell
                .to_string()
                .contains("MCP and browser tool calls only"),
            "{shell}"
        );
        let bash = host
            .request(call(
                HostRequestMethod::Tool,
                json!({"name": "bash", "args": {"command": "env"}}),
            ))
            .await
            .unwrap_err();
        assert!(bash.to_string().contains("only mcp__-prefixed"), "{bash}");
    }
}

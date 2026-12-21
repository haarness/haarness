use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
};

use async_trait::async_trait;
use futures::Stream;
use haarness_protocol::{
    CompactRequest, CreateThreadRequest, GoalState, Item, ItemData, ItemId, McpConfigureRequest,
    McpServerInfo, ModelInfo, ProviderInfo, SessionArchive, SessionArchiveImportResult, SkillInfo,
    StartTurnRequest, Thread, ThreadId, Turn, TurnId, TurnStatus, UnrestoredFile, UnrestoredReason,
    UpdateThreadRequest,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Error, Clone)]
pub enum CoreError {
    #[error("not found: {0}")]
    NotFound(String),
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("permission denied: {0}")]
    PermissionDenied(String),
    /// The user rejected an approval prompt (vs. a configured rule denial):
    /// the model should adjust course, not treat it as policy.
    #[error("{0}")]
    PermissionRejected(String),
    /// A `PermissionRequest` hook or an extension's `permission.ask`
    /// refused the call before anyone saw it (or `failed` to answer, which
    /// refuses it too): `message` is what the model reads, `reason` the
    /// hook's own words (or its error), which clients show.
    #[error("{message}")]
    HookRefused {
        message: String,
        reason: Option<String>,
        failed: bool,
    },
    /// Auto's reviewer refused the call. The model reads why, and that it
    /// should not reach the same result another way.
    #[error("{}", crate::auto_review::blocked_message(.0))]
    ReviewBlocked(Box<haarness_protocol::PermissionReview>),
    #[error("invalid request: {0}")]
    Invalid(String),
    #[error("provider error: {0}")]
    Provider(String),
    /// The provider's safety check (a content filter, a guardrail or the
    /// model's own refusal) stopped the response. Never retried. A turn it
    /// ends is left out of later requests, and the person is told so (see
    /// `turn_failure_words`).
    #[error("Stopped by the provider's safety check ({0}).")]
    ProviderBlocked(String),
    #[error("Provider response ended before completion ({0}).")]
    ProviderIncomplete(String),
    /// The chat's provider isn't here now: a model runtime that stopped, or
    /// a provider disconnected since the chat began. Said as it is.
    #[error("{0}")]
    ProviderUnavailable(String),
    #[error("storage error: {0}")]
    Storage(String),
    #[error("tool error: {0}")]
    Tool(String),
    /// Refused for good: no retry can do it (see [`Refusal`]).
    #[error("{}", .0.message)]
    Refused(Box<Refusal>),
    #[error("operation cancelled")]
    Cancelled,
}

/// How what [`CoreError::ProviderBlocked`] says begins, up to its reason.
pub const PROVIDER_BLOCKED: &str = "Stopped by the provider's safety check (";

/// What [`CoreError::Refused`] says: `message` what to do instead, in
/// English, and `reason` and `path` the same for a client to put in the
/// person's language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub reason: haarness_protocol::RefusalReason,
    pub path: Option<String>,
    pub message: String,
}

impl CoreError {
    /// The reason in what [`CoreError::ProviderBlocked`] says, read back from
    /// a failed turn's stored error: `refusal` from "Stopped by the
    /// provider's safety check (refusal). …", and from the words older
    /// builds stored ("The provider's safety check stopped this response
    /// (refusal). Send a follow-up message …").
    #[must_use]
    pub fn provider_blocked_reason(message: &str) -> Option<&str> {
        if let Some(rest) = message.strip_prefix(PROVIDER_BLOCKED) {
            let (reason, rest) = rest.split_once(')')?;
            return rest.starts_with('.').then_some(reason);
        }
        let (reason, rest) = message
            .strip_prefix("The provider's safety check stopped this response (")?
            .split_once(')')?;
        rest.starts_with(". Send a follow-up message")
            .then_some(reason)
    }

    /// A short, stable category for telemetry (`error.type` on spans). Never the
    /// message: provider and tool messages can carry response bodies and paths.
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::NotFound(_) => "not_found",
            Self::Conflict(_) => "conflict",
            Self::PermissionDenied(_) => "permission_denied",
            Self::PermissionRejected(_) => "permission_rejected",
            Self::HookRefused { .. } => "hook_refused",
            Self::ReviewBlocked(_) => "review_blocked",
            Self::Invalid(_) => "invalid_request",
            Self::Provider(_) => "provider_error",
            Self::ProviderBlocked(_) => "provider_blocked",
            Self::ProviderIncomplete(_) => "provider_incomplete",
            Self::Storage(_) => "storage_error",
            Self::Tool(_) => "tool_error",
            Self::ProviderUnavailable(_) => "provider_unavailable",
            Self::Refused(_) => "refused",
            Self::Cancelled => "cancelled",
        }
    }
}

pub type CoreResult<T> = Result<T, CoreError>;

/// A subagent launched (or moved) into the background whose run ended
/// without its result reaching the chat that launched it: the server
/// stopped while it ran, or stopped between its end and the delivery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrandedTask {
    pub parent_thread_id: ThreadId,
    /// The turn that launched it, which holds its task checkpoints.
    pub parent_turn_id: Option<TurnId>,
    pub call_id: String,
    pub child_thread_id: ThreadId,
    pub child_turn_id: TurnId,
    /// The task's state as recovery recorded it: `done`, `failed` or
    /// `interrupted`.
    pub state: String,
    /// The `task` call's description, or the subagent chat's title.
    pub description: String,
    /// The subagent's last reply in that run, when it gave one.
    pub reply: Option<String>,
    /// Why its run failed, when it did.
    pub error: Option<String>,
}

/// What recovery records in the chat that launched a [`StrandedTask`].
pub type StrandedReport<'a> = dyn Fn(&StrandedTask) -> Vec<ItemData> + Send + Sync + 'a;

/// A shell command in the background that a chat's record shows still
/// running after a restart: the server stopped while it ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrandedCommand {
    pub thread_id: ThreadId,
    /// The turn whose call started it.
    pub turn_id: Option<TurnId>,
    pub call_id: String,
    pub command_id: String,
    /// The line it ran, from its call.
    pub command: String,
    /// The end of its output its last checkpoint kept.
    pub tail: String,
}

/// What recovery records in the chat of a [`StrandedCommand`].
pub type StrandedCommandReport<'a> = dyn Fn(&StrandedCommand) -> Vec<ItemData> + Send + Sync + 'a;

/// What became of a message a person steered into a running turn, as
/// [`ThreadRepository::steered_input`] reads it.
#[derive(Debug, Clone)]
pub enum SteeredInput {
    /// Taken: the turn it joined, while that turn runs or once the model has
    /// read the message; or, once it was sent again and ran as a turn of its
    /// own, that turn.
    Taken(Turn),
    /// Its turn ended before the model read it (the turn failed, was
    /// stopped, or the server restarted): the message as stored, and whether
    /// it already took its place in the history (`QueueConsumed`).
    Unread { message: Item, consumed: bool },
}

#[async_trait]
pub trait ThreadRepository: Send + Sync {
    /// Export one root thread and its complete descendant tree as a portable
    /// archive. Production repositories should provide a consistent snapshot.
    async fn export_session_archive(
        &self,
        _id: ThreadId,
        _sanitize: bool,
    ) -> CoreResult<SessionArchive> {
        Err(CoreError::Storage(
            "session archive export is unavailable".into(),
        ))
    }
    /// Restore a portable archive while preserving stable thread, turn, and
    /// item IDs. Re-importing the same archive must be idempotent.
    async fn import_session_archive(
        &self,
        _archive: SessionArchive,
    ) -> CoreResult<SessionArchiveImportResult> {
        Err(CoreError::Storage(
            "session archive import is unavailable".into(),
        ))
    }
    /// Store a new chat. `directory`, when set, is already the chat folder's
    /// canonical absolute path (the runtime resolves the requested one).
    async fn create_thread(&self, request: CreateThreadRequest) -> CoreResult<Thread>;
    async fn list_threads(&self, include_archived: bool) -> CoreResult<Vec<Thread>>;
    /// Give chat `id`, which has no folder, the folder `directory` (canonical
    /// and absolute), and return it as stored.
    async fn assign_thread_directory(&self, _id: ThreadId, _directory: &str) -> CoreResult<Thread> {
        Err(CoreError::Storage(
            "giving a chat a folder is unavailable".into(),
        ))
    }
    /// Whether a chat, archived or not, works in the folder `directory`
    /// (canonical and absolute, as [`Thread::directory`] holds it).
    async fn directory_in_use(&self, directory: &str) -> CoreResult<bool> {
        Ok(self
            .list_threads(true)
            .await?
            .iter()
            .any(|thread| thread.directory.as_deref() == Some(directory)))
    }
    async fn get_thread(&self, id: ThreadId) -> CoreResult<Thread>;
    async fn update_thread(&self, id: ThreadId, request: UpdateThreadRequest)
    -> CoreResult<Thread>;
    /// Atomically apply a generated title only while the user-visible title
    /// still matches. Stores without conditional writes may skip auto-titling.
    async fn update_generated_title(
        &self,
        _id: ThreadId,
        _expected: &str,
        _title: &str,
    ) -> CoreResult<Option<Thread>> {
        Ok(None)
    }
    async fn has_input_admission(
        &self,
        _id: ThreadId,
        _request: haarness_protocol::RequestId,
    ) -> CoreResult<bool> {
        Ok(false)
    }
    /// What became of request `request` of chat `id`, when a person steered
    /// it into a running turn and `append_steered_input` recorded where. A
    /// store that keeps no such records, and a record an older server kept,
    /// say nothing.
    async fn steered_input(
        &self,
        _id: ThreadId,
        _request: haarness_protocol::RequestId,
    ) -> CoreResult<Option<SteeredInput>> {
        Ok(None)
    }
    /// The turn request `request` of chat `id` started, if it started one.
    async fn turn_for_request(
        &self,
        _id: ThreadId,
        _request: haarness_protocol::RequestId,
    ) -> CoreResult<Option<Turn>> {
        Ok(None)
    }
    async fn input_queue(&self, _id: ThreadId) -> CoreResult<haarness_protocol::InputQueue> {
        Ok(haarness_protocol::InputQueue::default())
    }
    async fn enqueue_input(
        &self,
        _id: ThreadId,
        _input: haarness_protocol::PendingInput,
    ) -> CoreResult<haarness_protocol::InputQueue> {
        Err(CoreError::Invalid("Deferred input is unavailable".into()))
    }
    /// Appends `data` to running turn `turn` of chat `id` as request
    /// `request`'s steer, and records the request with where it went so
    /// `has_input_admission` and `steered_input` find a retry of it, both at
    /// once. `None`, and nothing appended, when the request was already
    /// taken. A store that keeps no records appends.
    async fn append_steered_input(
        &self,
        id: ThreadId,
        turn: TurnId,
        _request: haarness_protocol::RequestId,
        data: ItemData,
    ) -> CoreResult<Option<Item>> {
        self.append_item(id, Some(turn), data).await.map(Some)
    }
    async fn change_input_queue(
        &self,
        _id: ThreadId,
        _action: haarness_protocol::InputQueueAction,
    ) -> CoreResult<haarness_protocol::InputQueue> {
        Err(CoreError::Invalid("Deferred input is unavailable".into()))
    }
    /// Atomically remove a pending input and append its visible user message.
    /// None selects the first input; an explicit id/revision promotes a steer.
    async fn promote_input(
        &self,
        _id: ThreadId,
        _turn: TurnId,
        _selected: Option<(haarness_protocol::RequestId, u64)>,
    ) -> CoreResult<Option<Item>> {
        Ok(None)
    }
    async fn list_items(&self, id: ThreadId, after: Option<u64>) -> CoreResult<Vec<Item>>;
    /// The items of a thread whose stored form holds `text` in any ASCII
    /// letter case, oldest first: a narrowing for a search, which still
    /// checks each item it gets. Stores that can narrow override it; the
    /// default reads them all.
    async fn items_holding(&self, id: ThreadId, _text: &str) -> CoreResult<Vec<Item>> {
        self.list_items(id, None).await
    }
    /// The newest `limit` items of a thread, oldest first. Stores that can
    /// read only that many override it; the default reads them all.
    async fn recent_items(&self, id: ThreadId, limit: usize) -> CoreResult<Vec<Item>> {
        let mut items = self.list_items(id, None).await?;
        let start = items.len().saturating_sub(limit);
        Ok(items.split_off(start))
    }
    async fn start_turn(
        &self,
        id: ThreadId,
        request: StartTurnRequest,
    ) -> CoreResult<(Turn, Item, bool)>;
    async fn start_queued_turn(
        &self,
        _id: ThreadId,
        _request: StartTurnRequest,
        _revision: u64,
    ) -> CoreResult<(Turn, Item, bool)> {
        Err(CoreError::Invalid("Deferred input is unavailable".into()))
    }
    async fn get_turn(&self, id: TurnId) -> CoreResult<Turn>;
    /// The thread's newest turn by creation, whatever its status. Stores that
    /// cannot say report none.
    async fn last_turn(&self, _id: ThreadId) -> CoreResult<Option<Turn>> {
        Ok(None)
    }
    async fn prepare_command_input(
        &self,
        _thread: ThreadId,
        _turn: TurnId,
        _text: String,
    ) -> CoreResult<Item> {
        Err(CoreError::Storage(
            "command input preparation unavailable".into(),
        ))
    }
    async fn append_item(
        &self,
        thread: ThreadId,
        turn: Option<TurnId>,
        data: ItemData,
    ) -> CoreResult<Item>;
    /// Append `items` to `thread` in order, all or none. Stores without
    /// transactions append them one at a time.
    async fn append_items(
        &self,
        thread: ThreadId,
        turn: Option<TurnId>,
        items: Vec<ItemData>,
    ) -> CoreResult<Vec<Item>> {
        let mut appended = Vec::with_capacity(items.len());
        for data in items {
            appended.push(self.append_item(thread, turn, data).await?);
        }
        Ok(appended)
    }
    async fn set_turn_status(
        &self,
        id: TurnId,
        status: TurnStatus,
        error: Option<String>,
    ) -> CoreResult<Turn>;
    /// [`Self::set_turn_status`] for a turn that has not ended (queued or
    /// running); one that has keeps the status it ended with, which is
    /// returned. A stop that comes as a turn completes does not make it
    /// interrupted.
    async fn set_unfinished_turn_status(
        &self,
        id: TurnId,
        status: TurnStatus,
        error: Option<String>,
    ) -> CoreResult<Turn> {
        let turn = self.get_turn(id).await?;
        if !matches!(turn.status, TurnStatus::Queued | TurnStatus::Running) {
            return Ok(turn);
        }
        self.set_turn_status(id, status, error).await
    }
    /// Append a compaction boundary only when the current visible tail still
    /// equals `expected_tail`. `None` means the caller observed an empty
    /// transcript. The comparison and append must be one storage transaction.
    async fn compact(
        &self,
        id: ThreadId,
        request: CompactRequest,
        expected_tail: Option<(ItemId, u64)>,
    ) -> CoreResult<Item>;
    /// Create a new thread carrying the parent's agent/provider/model and a
    /// copy of its items up to and including `up_to_sequence` (all when
    /// `None`). Copied items keep their sequence but detach from turns.
    async fn fork_thread(
        &self,
        id: ThreadId,
        title: Option<String>,
        up_to_sequence: Option<u64>,
    ) -> CoreResult<Thread>;
    /// Record or clear the thread's reverted state (sequence, pre-revert
    /// backup snapshot id, post-undo/base snapshot id).
    async fn set_revert_state(
        &self,
        id: ThreadId,
        state: Option<(u64, String, Option<String>)>,
    ) -> CoreResult<()>;
    /// [`Self::set_revert_state`] for an undo or redo step, also recording
    /// the files that step left as they are. The steps of the same pending
    /// undo that are still undone keep theirs, except for the `settled`
    /// paths, which the step wrote, removed or found as its checkpoint has
    /// them; [`RevertState::unrestored`] lists them all. A redo drops those
    /// of the step it brings back. The default records none, which keeps
    /// test adapters source-compatible.
    ///
    /// [`RevertState::unrestored`]: haarness_protocol::RevertState::unrestored
    async fn set_revert_state_unrestored(
        &self,
        id: ThreadId,
        state: (u64, String, Option<String>),
        _unrestored: UndoStepFiles,
        _settled: Vec<String>,
    ) -> CoreResult<()> {
        self.set_revert_state(id, Some(state)).await
    }
    /// Commit a pending revert before a direct host-side action. Production
    /// repositories override this with one transaction; the default keeps
    /// test adapters source-compatible.
    async fn confirm_revert(&self, id: ThreadId) -> CoreResult<bool> {
        let thread = self.get_thread(id).await?;
        let Some(revert) = thread.revert else {
            return Ok(false);
        };
        self.soft_delete_items_after(id, revert.sequence).await?;
        self.set_revert_state(id, None).await?;
        Ok(true)
    }
    /// Soft-delete items past `sequence`; they stay in the database but leave
    /// every listing. Returns the number hidden.
    async fn soft_delete_items_after(&self, id: ThreadId, sequence: u64) -> CoreResult<u64>;
    /// Hide item `item` of chat `id` from every listing: one the runtime
    /// wrote and never announced, which a stop overtook. Stores that cannot
    /// hide a single item say so.
    async fn discard_item(&self, _id: ThreadId, _item: ItemId) -> CoreResult<()> {
        Err(CoreError::Storage("hiding an item is unavailable".into()))
    }
    /// Persist a workspace-scoped permission approval across restarts.
    async fn save_permission_rule(
        &self,
        workspace: &str,
        rule: &crate::PermissionRule,
    ) -> CoreResult<()>;
    async fn load_permission_rules(
        &self,
        workspace: &str,
    ) -> CoreResult<Vec<crate::PermissionRule>>;
    async fn recover_interrupted(&self) -> CoreResult<u64>;
    /// [`Self::recover_interrupted`], also recording in each launching chat
    /// the background subagents whose result it is still owed: `report`'s
    /// items are written with the task's final checkpoint, in one step, so a
    /// crash or failure cannot record one without the other. A chat that
    /// already holds the result, or is archived, gets none. Steering an
    /// interrupted turn took and no model request received gets a
    /// `QueueConsumed` marker each, and the turn's restart notice asks for a
    /// person's again ([`crate::UNREAD_WHILE_WORKING`]). Returns the task
    /// items and the markers written. A repository that does not track task
    /// checkpoints records none.
    async fn recover_interrupted_tasks(
        &self,
        _report: &StrandedReport<'_>,
    ) -> CoreResult<(u64, Vec<Item>)> {
        Ok((self.recover_interrupted().await?, Vec::new()))
    }
    /// Record as `interrupted` every shell command whose last checkpoint
    /// shows it still running in the background, and, in a chat that is
    /// not archived, not a subagent's and not told yet, `report`'s items, in
    /// one step. Returns the items written. A repository that does not
    /// keep command checkpoints records none.
    async fn recover_interrupted_commands(
        &self,
        _report: &StrandedCommandReport<'_>,
    ) -> CoreResult<Vec<Item>> {
        Ok(Vec::new())
    }
    /// Standing goal + loop configuration for a thread (absent by default).
    async fn thread_extras(
        &self,
        id: ThreadId,
    ) -> CoreResult<(Option<String>, Option<haarness_protocol::LoopConfig>)>;
    async fn set_goal(&self, id: ThreadId, goal: Option<String>) -> CoreResult<()>;
    /// Read the canonical whole-state goal document. Implementers must
    /// preserve its stable goal ID and lifecycle/accounting fields; deriving
    /// a fresh state from the legacy text column on every read is unsafe.
    async fn goal_state(&self, id: ThreadId) -> CoreResult<Option<GoalState>>;
    /// Persist or clear the canonical whole-state goal document.
    async fn save_goal_state(&self, id: ThreadId, state: Option<GoalState>) -> CoreResult<()>;
    async fn set_loop(
        &self,
        id: ThreadId,
        config: Option<haarness_protocol::LoopConfig>,
    ) -> CoreResult<()>;

    /// Read one workspace-scoped runtime setting. The defaults keep custom
    /// repository adapters source-compatible; production storage persists it.
    async fn runtime_setting(&self, _workspace: &str, _key: &str) -> CoreResult<Option<Value>> {
        Ok(None)
    }
    /// Persist one workspace-scoped runtime setting. `None` removes it.
    async fn save_runtime_setting(
        &self,
        _workspace: &str,
        _key: &str,
        _value: Option<Value>,
    ) -> CoreResult<()> {
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProviderMessage {
    Text {
        role: String,
        content: String,
    },
    /// A user message containing local or inline media. Providers translate
    /// the sources into their native multimodal content blocks.
    Media {
        role: String,
        content: String,
        attachments: Vec<String>,
    },
    ToolCall {
        call_id: String,
        name: String,
        arguments: Value,
        provider_metadata: Value,
    },
    ToolResult {
        call_id: String,
        name: String,
        output: String,
        is_error: bool,
        /// Binary tool output that must remain provider-visible without
        /// expanding base64 into the textual result. Sources use the same
        /// local-path/file-URL/data-URL contract as user attachments.
        #[serde(default)]
        attachments: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

/// Reserved provider-neutral tool used for schema-constrained final answers.
///
/// Providers expose this as a required function/tool call while the runtime
/// intercepts its arguments as the final assistant value. It deliberately
/// bypasses the ordinary tool registry: it is response framing, not workspace
/// authority.
pub const STRUCTURED_OUTPUT_TOOL_NAME: &str = "StructuredOutput";

#[must_use]
pub fn structured_output_tool(schema: &Value) -> ToolDefinition {
    let mut input_schema = schema.clone();
    if let Some(object) = input_schema.as_object_mut() {
        // Provider tool schemas do not need (and Gemini rejects) the draft URI.
        object.remove("$schema");
    }
    ToolDefinition {
        name: STRUCTURED_OUTPUT_TOOL_NAME.into(),
        description: "Submit the final response as JSON matching the required schema. Call this only when the answer is complete.".into(),
        input_schema,
    }
}

#[derive(Debug, Clone)]
pub struct ProviderRequest {
    pub model: String,
    pub system: String,
    pub messages: Vec<ProviderMessage>,
    pub tools: Vec<ToolDefinition>,
    pub reasoning_effort: Option<String>,
    /// When present, providers must offer `StructuredOutput` and require a
    /// tool call. A successful call is emitted as `ProviderEvent::StructuredOutput`
    /// instead of entering ordinary tool execution.
    pub output_schema: Option<Value>,
    /// Sampling limits and transport extras chosen by request hooks
    /// (`chat.params`, `chat.headers`). Providers apply what their wire
    /// protocol supports and keep their defaults otherwise.
    pub parameters: RequestParameters,
}

/// Provider-independent request knobs. `None` keeps the provider default.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RequestParameters {
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub top_k: Option<u32>,
    pub max_output_tokens: Option<u64>,
    /// Extra HTTP headers for HTTP transports (OpenAI-compatible, Anthropic,
    /// Gemini and OpenAI). Signed transports such as Bedrock ignore them.
    pub headers: BTreeMap<String, String>,
    /// Extra JSON body fields merged into OpenAI-compatible requests.
    pub options: serde_json::Map<String, Value>,
    /// Stable id of the conversation. `OpenAI` sends it as `prompt_cache_key`:
    /// without it the `ChatGPT` backend caches nothing between rounds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_key: Option<String>,
    /// How long the provider may stay silent, from its configuration. Not part
    /// of the request on the wire.
    #[serde(skip)]
    pub limits: crate::StreamLimits,
    /// No later request reads this one's prefix (a compaction summary):
    /// providers that mark prompt-cache breakpoints leave them out, so no
    /// cache entry is written and paid for. Not part of the request on the
    /// wire.
    #[serde(skip)]
    pub uncached: bool,
}

#[derive(Debug, Clone)]
pub enum ProviderEvent {
    TextDelta(String),
    ReasoningDelta(String),
    /// A note the model wrote for the person just before a tool call, which
    /// Claude sends as a thinking block of its own (its signature says which
    /// kind of block it is). It is stored as reply text marked a note; the
    /// block itself goes back to the model with the call, as any thinking
    /// does. `text` is the block's text as written.
    /// `streamed_as_reasoning` is set when the block ran past the time or
    /// length its text waits to be told apart, so the text already went out
    /// as `ReasoningDelta`s: the runtime takes it back off the reasoning.
    Note {
        text: String,
        streamed_as_reasoning: bool,
    },
    ToolCall {
        call_id: String,
        name: String,
        arguments: Value,
        provider_metadata: Value,
    },
    StructuredOutput(Value),
    /// The response began content the adapter holds back until it is whole:
    /// a tool call's arguments, structured output, or the start of a thinking
    /// block that may turn out to be a note. Only the request's first-token
    /// clock reads it; nothing is stored or shown, and it does not count as
    /// an answer for the retry rules.
    ContentStarted,
    /// One request's token counts. `input_tokens` is the whole prompt, cache reads and writes included (`OpenAI`'s
    /// convention; Anthropic and Bedrock adapters add their separate cache counters in), so it measures the context
    /// for compaction and the context meter. `cache_read_tokens` and `cache_write_tokens` say how much of it was
    /// read from or written to the provider's cache, for pricing.
    Usage {
        input_tokens: u64,
        output_tokens: u64,
        cache_read_tokens: u64,
        cache_write_tokens: u64,
    },
    /// What the provider charged for this request, in US dollars, when it
    /// says so (OpenRouter's `usage.cost`). It replaces the price-table
    /// estimate, which a router that picks the model per request has none of.
    Cost {
        usd: f64,
    },
    Finished {
        reason: String,
    },
}

impl ProviderEvent {
    /// Classify incomplete and failed responses while retaining ordinary
    /// stop/length/tool finishes. Policy blocks must never trigger retries:
    /// Anthropic's `refusal`, Bedrock's `content_filtered` and
    /// `guardrail_intervened`, and the content filters of the others.
    pub fn finish_error(reason: &str) -> Option<CoreError> {
        let normalized = reason.to_ascii_lowercase().replace('-', "_");
        match normalized.as_str() {
            "content_filter"
            | "content_filtered"
            | "guardrail_intervened"
            | "refusal"
            | "safety"
            | "recitation"
            | "blocklist"
            | "prohibited_content"
            | "spii"
            | "image_safety"
            | "image_prohibited_content" => Some(CoreError::ProviderBlocked(reason.to_owned())),
            // Gemini's dropped calls (see `dropped_tool_call`) are incomplete
            // responses too, not finished ones with an empty answer.
            ""
            | "unknown"
            | "other"
            | "incomplete"
            | "malformed_function_call"
            | "unexpected_tool_call" => Some(CoreError::ProviderIncomplete(reason.to_owned())),
            "error" | "failed" => Some(CoreError::Provider(
                "provider ended the response with an error".into(),
            )),
            _ => None,
        }
    }

    /// Gemini drops a function call it cannot parse, or one naming a tool it
    /// was not offered, and ends the response with `MALFORMED_FUNCTION_CALL`
    /// or `UNEXPECTED_TOOL_CALL`, often right after valid parallel calls. The
    /// response is incomplete rather than failed: the valid calls can run and
    /// the model can issue the dropped one again.
    pub fn dropped_tool_call(reason: &str) -> bool {
        matches!(
            reason.to_ascii_lowercase().replace('-', "_").as_str(),
            "malformed_function_call" | "unexpected_tool_call"
        )
    }
}

pub type ProviderStream = Pin<Box<dyn Stream<Item = CoreResult<ProviderEvent>> + Send>>;

/// How many images, and how many bytes of them, one request to a provider
/// may carry, and, where the provider states it, how many bytes of every
/// attachment and text together. Past any of these, the runtime replaces the
/// oldest attachments of the request with a short note (see
/// [`ModelProvider::image_limits`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageLimits {
    /// Base64 bytes of the request's images, leaving the rest of the
    /// provider's request size to the text.
    pub bytes: usize,
    /// Images in one request, where the provider documents a number.
    pub count: Option<usize>,
    /// Bytes of the request's media (images, PDFs, audio, video, as base64)
    /// and its messages' text together, where the provider states what it
    /// takes in one request: that, less room for the system prompt and the
    /// tools ([`REQUEST_ALLOWANCE`]). `None` cuts nothing for it: a request
    /// the provider refuses for its size is compacted for instead.
    pub request: Option<usize>,
}

/// Room a request leaves for its system prompt, tool definitions and
/// framing, which the media budget does not see.
pub const REQUEST_ALLOWANCE: usize = 1024 * 1024;

impl Default for ImageLimits {
    /// 25 MiB of images: most providers take 32 MB or more in a request.
    fn default() -> Self {
        Self {
            bytes: 25 * 1024 * 1024,
            count: None,
            request: None,
        }
    }
}

/// What a provider said about an API key that is about to be stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyCheck {
    /// The provider accepted the key.
    Accepted,
    /// The provider refused the key, with its own reason when it gave one.
    Rejected(Option<String>),
    /// The key could not be checked: the provider was unreachable, slow, a
    /// gateway in front of it refused the check, or it failed for another
    /// reason. Says why, in a few words.
    Unchecked(String),
    /// The provider has no cheap request that tells.
    Unsupported,
}

#[async_trait]
pub trait ModelProvider: Send + Sync {
    fn id(&self) -> &str;
    fn info(&self) -> ProviderInfo;
    /// Keep provider-specific schemas while dropping the requirement that a
    /// side question produce structured output. This grants no tool execution.
    fn prepare_side_question(&self, request: &mut ProviderRequest) {
        if let Some(schema) = request.output_schema.take() {
            let tool = structured_output_tool(&schema);
            request.tools.retain(|entry| entry.name != tool.name);
            request.tools.push(tool);
        }
    }
    /// Revalidate model availability and metadata without interrupting active requests.
    async fn refresh_models(&self, _force: bool) {}
    /// Whether the account behind this provider can pay for a request now, as
    /// far as the provider knows. Only a provider that sells metered credits
    /// (Haarness Cloud) says no, for an account with no credit that can pay:
    /// a new chat's automatic model then comes from another connected
    /// provider. A model someone chose or configured is kept regardless.
    fn can_pay(&self) -> bool {
        true
    }
    /// Ask the provider whether it accepts `key`, without storing or using it
    /// for anything else: one cheap authenticated request, where there is one.
    async fn check_api_key(&self, _key: &str) -> KeyCheck {
        KeyCheck::Unsupported
    }
    /// Who can read the prompt cache for `model`, when this provider writes
    /// it explicitly (Anthropic `cache_control` breakpoints). Such an entry is
    /// readable only once the response to the request that wrote it begins,
    /// so the runtime holds back concurrent sibling requests until then. The
    /// value fingerprints the endpoint and credentials and must not contain a
    /// secret. `None`, the default: the provider caches automatically or not
    /// at all.
    fn explicit_prompt_cache_scope(&self, _model: &str) -> Option<String> {
        None
    }
    /// The media one request for `model` may carry. The default holds the
    /// images to 25 MiB, counts no images and states no size for the whole
    /// request.
    fn image_limits(&self, _model: &str) -> ImageLimits {
        ImageLimits::default()
    }
    async fn stream(
        &self,
        request: ProviderRequest,
        cancel: CancellationToken,
    ) -> CoreResult<ProviderStream>;
}

pub trait ProviderRegistry: Send + Sync {
    fn get(&self, id: &str) -> Option<Arc<dyn ModelProvider>>;
    fn list(&self) -> Vec<ProviderInfo>;
    fn models(&self, provider: &str) -> Vec<ModelInfo> {
        self.get(provider)
            .map_or_else(Vec::new, |provider| provider.info().models)
    }
}

#[derive(Clone)]
pub struct ToolContext {
    pub execution: crate::ExecutionSettings,
    pub thread_id: ThreadId,
    pub turn_id: TurnId,
    pub workspace: PathBuf,
    /// Exact canonical external paths authorized for this one tool call.
    /// The runtime populates this only after `external_directory` resolves to
    /// allow (by rule or by an interactive once/always reply).
    pub authorized_external_paths: Vec<PathBuf>,
    pub cancel: CancellationToken,
    /// Re-enter the active turn's ordinary tool boundary. Composite tools use
    /// this instead of calling a registry directly, so hooks, permissions,
    /// snapshots, cancellation, and workspace availability remain in force.
    pub invoker: Option<Arc<dyn ToolInvoker>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolOutput {
    pub text: String,
    pub metadata: Value,
}

#[async_trait]
pub trait ToolInvoker: Send + Sync {
    fn parallel_safe(&self, _name: &str, _arguments: &Value) -> bool {
        false
    }
    fn activate_skill_permissions(&self, _execution: &haarness_protocol::DefinitionExecution) {}
    fn workspace(&self) -> Option<String> {
        None
    }
    /// Agents a command template may hand work to through `@name`: visible
    /// custom agents whose mode is `subagent` or `all`.
    fn delegable_agents(&self) -> Vec<String> {
        Vec::new()
    }
    /// Resolve a provider namespace before policy checks or composite planning.
    fn resolve_name(&self, name: &str) -> String {
        name.to_owned()
    }
    /// The rules this call's agent reads files under, so a search can leave
    /// out a file a `read` rule denies instead of returning its lines or name.
    fn read_rules(&self) -> Option<crate::PermissionEngine> {
        None
    }
    /// The rules a search (`grep`, `glob`) leaves files out by: the read
    /// rules, with what an active skill or command's `disallowed-tools`
    /// denies reading. Unlike [`Self::read_rules`], which also judges the
    /// definition's own `@` references, they hold for every search of the
    /// turn after it starts.
    fn search_read_rules(&self) -> Option<crate::PermissionEngine> {
        self.read_rules()
    }
    /// The rules this call's agent fetches pages under, so a fetch judges a
    /// redirect on the address it asked for by the same rules as the address
    /// itself (see [`crate::webfetch_redirect_verdict`]).
    fn webfetch_rules(&self) -> Option<crate::PermissionEngine> {
        None
    }
    /// The nested instruction files this call's model can already see, for
    /// `read` to attach each one only while it is out of view. `None`
    /// outside an agent's turn, where the tool keeps its own record.
    fn instructions_in_context(&self) -> Option<crate::instructions::InContext> {
        None
    }
    /// What Stop cancels for the turn this call runs in, when it runs in
    /// one: work the call does outside a tool ends with it.
    fn stop_token(&self) -> Option<CancellationToken> {
        None
    }
    /// How many approvals of this server wait for a person now, in any chat:
    /// a click on a terminal's text could answer one shown there.
    fn approvals_waiting(&self) -> usize {
        0
    }
    async fn invoke(&self, name: &str, arguments: Value) -> CoreResult<ToolOutput>;
    /// A batch step refused before it starts still takes its number, so the
    /// call ids of the steps after it (`<batch call id>:N`) stay their place
    /// in the batch, which is how clients pair a delegation with its step.
    fn skip_call(&self) {}
    /// Runs a definition's `!` snippet in the agent's shell. Permissions,
    /// hooks and the approval card see `shown`, the snippet with its folders
    /// filled in; the shell runs `run`, which keeps the placeholders as
    /// written, with `env` (the values they stand for) in its environment.
    /// An invoker without its own shell runs `shown`.
    async fn definition_shell(
        &self,
        shown: String,
        _run: String,
        _env: std::collections::BTreeMap<String, String>,
    ) -> CoreResult<ToolOutput> {
        self.invoke("bash", serde_json::json!({"command":shown}))
            .await
    }
    fn side_effectful_for(&self, name: &str, arguments: &Value) -> CoreResult<bool>;
}

#[async_trait]
pub trait Tool: Send + Sync {
    /// Opt-in for observations that can run beside other observations. Local
    /// snapshot classification alone is insufficient (MCP may mutate remotely).
    fn parallel_safe(&self, _arguments: &Value) -> bool {
        false
    }
    fn definition(&self) -> ToolDefinition;
    /// Execution contract. A native tool may retain documented legacy inputs
    /// while advertising only the preferred shape to new model calls.
    fn validation_schema(&self) -> Value {
        self.definition().input_schema
    }
    fn validate_arguments(&self, arguments: &Value) -> CoreResult<()> {
        let listed = self.definition();
        let mut definition = listed.clone();
        definition.input_schema = self.validation_schema();
        crate::tool_validation::validate_listing(&definition, arguments, &listed)
    }
    /// A model's arguments whose only faults are values written as strings
    /// (`"timeout": "0"`, `"labels": "bug"` for a list), as the validation
    /// schema's types; `None` for any other arguments (see
    /// `tool_validation::coerced_arguments`).
    fn coerced_arguments(&self, arguments: &Value) -> Option<Value> {
        let mut definition = self.definition();
        definition.input_schema = self.validation_schema();
        crate::tool_validation::coerced_arguments(&definition, arguments)
    }
    /// The arguments inside a call a model wrote into this tool's arguments
    /// (`{"function": "read", "arguments": {...}}`), or why they cannot be
    /// read so (see `tool_validation::unwrapped_call`); `None` for any other
    /// arguments.
    fn unwrapped_call(&self, arguments: &Value) -> Option<CoreResult<Value>> {
        let mut definition = self.definition();
        definition.input_schema = self.validation_schema();
        crate::tool_validation::unwrapped_call(&definition, arguments)
    }
    /// A model's arguments with fields named the way other coding agents
    /// name them given this tool's names, and a call's `description` the
    /// tool does not take left out, when that is their only fault (see
    /// `tool_validation::with_field_aliases`); `None` for any other
    /// arguments.
    fn aliased_arguments(&self, arguments: &Value) -> Option<Value> {
        let mut definition = self.definition();
        definition.input_schema = self.validation_schema();
        crate::tool_validation::with_field_aliases(&definition, arguments)
    }
    /// A model's arguments to a tool that changes nothing, with the fields
    /// the tool does not take left out, and their names, when that is their
    /// only fault (see `tool_validation::without_unknown_fields`); `None` for
    /// any other arguments, and for every tool that changes something.
    fn without_unknown_fields(&self, arguments: &Value) -> Option<(Value, Vec<String>)> {
        if self.side_effectful() {
            return None;
        }
        let mut definition = self.definition();
        definition.input_schema = self.validation_schema();
        crate::tool_validation::without_unknown_fields(&definition, arguments)
    }
    fn side_effectful(&self) -> bool;
    /// Whether the registry lists this tool now. A tool that depends on a
    /// setting the person can switch (computer use) leaves the list while it
    /// is off; the runtime then neither offers nor runs it. Must be cheap: it
    /// is asked every time the list is built.
    fn offered(&self) -> bool {
        true
    }
    /// Why `thread` can't use this tool now, or `None` when it can. A tool
    /// that needs something attached to the chat (a browser tool needs a
    /// browser that can serve it) leaves that chat's list while it is
    /// missing, and a call the model makes anyway is answered with these
    /// words. Must be cheap: it is asked every time a chat's list is built.
    fn unavailable_to(&self, _thread: ThreadId) -> Option<String> {
        None
    }
    /// Whether this concrete call can mutate the local workspace. Most tools
    /// use their static classification; tools such as a shell may recognize a
    /// deliberately tiny set of provably inert invocations so unrelated
    /// read/wait-only subagents are not serialized behind snapshot epochs.
    fn side_effectful_for(&self, arguments: &Value) -> bool {
        let _ = arguments;
        self.side_effectful()
    }
    /// Resolve live resource identities before permission evaluation. Implementations must
    /// only inspect metadata here, and bind execution to the captured identity afterwards.
    async fn prepare_arguments(
        &self,
        arguments: Value,
        _thread: ThreadId,
        _cancel: CancellationToken,
    ) -> CoreResult<Value> {
        Ok(arguments)
    }
    /// [`Self::prepare_arguments`], also told the chat at the root of the conversation (`root`, the chat itself
    /// unless a child agent calls), for a tool whose approvals belong to the whole conversation.
    async fn prepare_arguments_in(
        &self,
        arguments: Value,
        thread: ThreadId,
        _root: ThreadId,
        cancel: CancellationToken,
    ) -> CoreResult<Value> {
        self.prepare_arguments(arguments, thread, cancel).await
    }
    /// A live, tool-owned policy may tighten normal permissions but never loosen them.
    /// Ask constraints must still prompt when hooks or session rules pre-approve a tool.
    fn permission_constraint(
        &self,
        _arguments: &Value,
        _operation: &str,
    ) -> Option<crate::PermissionDecision> {
        None
    }
    /// An operation only a person may approve, such as a site in the user's
    /// own Chrome. Configured rules may deny it but never allow it; only an
    /// answer given in this chat satisfies it, and Auto mode, `--yolo` and
    /// hooks never answer it.
    fn explicit_approval(&self, _arguments: &Value, _operation: &str) -> bool {
        false
    }
    /// An operation only a person may approve ([`Self::explicit_approval`])
    /// that Auto's reviewer answers all the same, in a chat in Auto with the
    /// reviewer on: computer use, apart from apps set to ask every time.
    /// Configured allow rules and hooks still never answer it, a run nobody
    /// watches still refuses it, and with the reviewer off it waits for a
    /// person.
    fn reviewer_may_answer(&self, _arguments: &Value, _operation: &str) -> bool {
        false
    }
    /// A request only a person answers, or one that asks every time, that
    /// Yolo answers all the same, as it does everything else: computer use,
    /// where choosing Yolo is the person handing over the Mac. Auto's
    /// reviewer and hooks still never answer it.
    fn yolo_answers(&self, _arguments: &Value, _operation: &str) -> bool {
        false
    }
    async fn execute(&self, arguments: Value, context: ToolContext) -> CoreResult<ToolOutput>;
}

pub trait ToolRegistry: Send + Sync {
    fn get(&self, name: &str) -> Option<Arc<dyn Tool>>;
    fn list(&self) -> Vec<ToolDefinition>;
    /// The tools `thread` can use now: [`Self::list`] without those a tool
    /// says are unavailable to it ([`Tool::unavailable_to`]).
    fn list_for(&self, thread: ThreadId) -> Vec<ToolDefinition> {
        let _ = thread;
        self.list()
    }
    /// The connected MCP servers that declare resources, for the resource
    /// tools' reach (see [`McpRegistry::resource_servers`]).
    fn resource_servers(&self) -> Vec<String> {
        Vec::new()
    }
    /// The MCP server that offers tool `name`, as its configuration names it.
    fn tool_server(&self, _name: &str) -> Option<String> {
        None
    }
    /// Completes once the tools still being set up when it is asked (MCP
    /// servers on their first start, see [`McpRegistry::starting`]) are in
    /// the list; `None` when none are. A turn waits for it before its first
    /// request.
    fn starting(&self) -> Option<futures::future::BoxFuture<'static, ()>> {
        None
    }

    /// Exact registrations win. Repair only unambiguous capitalization or the
    /// known function namespace; never guess spellings or choose by permission.
    fn resolve_name(&self, name: &str) -> String {
        if self.get(name).is_some() {
            return name.to_owned();
        }
        crate::tool_validation::resolve_name(name, self.list().into_iter().map(|tool| tool.name))
    }
}

/// Workspace file snapshots backing undo/redo. Implementations own their
/// storage; the runtime only captures and restores.
#[async_trait]
pub trait SnapshotStore: Send + Sync {
    async fn capture(&self, thread: ThreadId) -> CoreResult<SnapshotInfo>;
    /// Legacy full-tree restore, retained for persisted pre-delta snapshots.
    /// Implementations must never follow workspace symlinks outside the root.
    async fn restore(&self, snapshot_id: &str) -> CoreResult<Vec<String>>;
    /// Restore only paths whose state differs between `expected_snapshot_id`
    /// and `desired_snapshot_id`. Every live path must still match `expected`;
    /// otherwise fail before writing so human/later edits are not clobbered.
    /// A path whose content one side could not keep (a file over the size
    /// limit) is left as it is and named in [`DeltaRestore::skipped`].
    async fn restore_delta(
        &self,
        expected_snapshot_id: &str,
        desired_snapshot_id: &str,
    ) -> CoreResult<DeltaRestore>;
    /// One step of the pending undo whose backup checkpoint is `backup`:
    /// [`Self::restore_delta`], except that a file over the size limit is
    /// handled too where it can be. Before such a file is changed, a copy of
    /// it is kept in the store's own folder (within its bounds), and one the
    /// step wants back is taken from those copies, so undo and redo bring
    /// the folder to the checkpoint as they do any other file. What cannot be
    /// handled so is left as it is, or taken where the last redo takes it
    /// (see [`UndoStep`]), and named in [`DeltaRestore::skipped`]. The
    /// default is [`Self::restore_delta`], which keeps no copies.
    async fn restore_step(
        &self,
        _backup_snapshot_id: &str,
        expected_snapshot_id: &str,
        desired_snapshot_id: &str,
        _kind: UndoStep,
    ) -> CoreResult<DeltaRestore> {
        self.restore_delta(expected_snapshot_id, desired_snapshot_id)
            .await
    }
    /// Drop the copies [`Self::restore_step`] kept for the undo backed up by
    /// `backup_snapshot_id`, once it is confirmed, abandoned or fully redone.
    async fn release_copies(&self, _backup_snapshot_id: &str) -> CoreResult<()> {
        Ok(())
    }
    /// Of `changed`, the files a restore from `expected_snapshot_id` to
    /// `desired_snapshot_id` leaves as they are because neither checkpoint
    /// holds them: outside the folder, or left out of every checkpoint (an
    /// ignored file). A file made since and gone again is not one. Each is
    /// named relative to the folder, as manifests name it, or by its absolute
    /// path when outside. The default names none, so external snapshot
    /// adapters stay compatible.
    async fn left_out(
        &self,
        _expected_snapshot_id: &str,
        _desired_snapshot_id: &str,
        _changed: Vec<ChangedFile>,
    ) -> CoreResult<Vec<UnrestoredFile>> {
        Ok(Vec::new())
    }
    /// Compare one checkpoint with the live workspace for Last turn `/diff`.
    async fn diff_live(&self, snapshot_id: &str) -> CoreResult<Vec<haarness_protocol::FileDiff>>;
    /// Stable diff between a pre-mutation and completion checkpoint.
    async fn diff_snapshots(
        &self,
        before_snapshot_id: &str,
        after_snapshot_id: &str,
    ) -> CoreResult<Vec<haarness_protocol::FileDiff>>;
    /// Whether two checkpoints record any different file. The default keeps
    /// external snapshot adapters compatible.
    async fn snapshots_differ(
        &self,
        before_snapshot_id: &str,
        after_snapshot_id: &str,
    ) -> CoreResult<bool> {
        Ok(!self
            .diff_snapshots(before_snapshot_id, after_snapshot_id)
            .await?
            .is_empty())
    }
    /// Review metadata or one file. The default keeps external snapshot adapters compatible.
    async fn diff_review(
        &self,
        before: &str,
        after: Option<&str>,
        summary: bool,
        path: Option<&str>,
    ) -> CoreResult<Vec<haarness_protocol::FileDiff>> {
        let files = match after {
            Some(after) => self.diff_snapshots(before, after).await?,
            None => self.diff_live(before).await?,
        };
        Ok(files
            .into_iter()
            .filter(|file| path.is_none_or(|path| file.file == path))
            .map(|mut file| {
                if summary {
                    file.patch = None;
                    file.before = None;
                    file.after = None;
                }
                file
            })
            .collect())
    }
}

/// Snapshot stores for chats that work in a folder of their own
/// ([`Thread::directory`]): each folder is checkpointed by itself, so Undo
/// in one chat never touches another chat's files.
pub trait SnapshotFolders: Send + Sync {
    /// The store for `folder`, a canonical folder inside the project.
    fn open(&self, folder: &std::path::Path) -> CoreResult<Arc<dyn SnapshotStore>>;
}

#[derive(Debug, Clone)]
pub struct SnapshotInfo {
    pub id: String,
    pub file_count: u64,
}

/// What [`SnapshotStore::restore_delta`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeltaRestore {
    /// Paths written or removed.
    pub touched: Vec<String>,
    /// Paths left as they are because neither a checkpoint nor a kept copy
    /// holds the content needed: files over the size limit.
    pub skipped: Vec<String>,
    /// Paths that differ between the two checkpoints but were already as
    /// the desired one has them, so needed nothing.
    pub settled: Vec<String>,
}

/// Which way [`SnapshotStore::restore_step`] goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UndoStep {
    /// Back one step. A file an earlier step of the same undo left is
    /// handled as if it were as expected while it is still as that step left
    /// it; changed since in any way (rewritten, deleted, put back by hand),
    /// it is a conflict, as any later edit is. Also how a redo step that
    /// could not be recorded is put back.
    Undo,
    /// Forward one step. A file an earlier undo step left is left so until a
    /// step finds it as that step wants it, and so is a large one whose
    /// content at this step's checkpoint no copy holds: it goes to where the
    /// last redo takes it, as the backup has it. Both are named until then;
    /// the last redo takes every such file to the backup's content. A step
    /// refuses before anything is written only when no redo could bring a
    /// large file back, its copy being gone.
    Redo,
    /// Putting an undo step that could not be recorded back as it was: like
    /// [`Self::Redo`], but it never refuses.
    PutBack,
}

/// A file the agent's file tools changed, for [`SnapshotStore::left_out`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedFile {
    /// Absolute, as the tools resolved it.
    pub path: PathBuf,
    /// Its first change made it, so it was not there before.
    pub created: bool,
}

/// The files one undo step left as they are, as
/// [`Repository::set_revert_state_unrestored`] records them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoStepFiles {
    /// At most [`haarness_protocol::MAX_UNRESTORED`], sorted.
    pub files: Vec<UnrestoredFile>,
    /// How many there are in all.
    pub count: u64,
}

impl UndoStepFiles {
    /// `files`, each path once with its most pressing reason, the ones left
    /// for their size first and each reason's paths in order, kept to
    /// [`haarness_protocol::MAX_UNRESTORED`].
    #[must_use]
    pub fn new(files: impl IntoIterator<Item = UnrestoredFile>) -> Self {
        let mut reasons = BTreeMap::new();
        for file in files {
            reasons
                .entry(file.path)
                .and_modify(|reason: &mut UnrestoredReason| *reason = (*reason).min(file.reason))
                .or_insert(file.reason);
        }
        let mut files = reasons
            .into_iter()
            .map(|(path, reason)| UnrestoredFile { path, reason })
            .collect::<Vec<_>>();
        files.sort_by_key(|file| file.reason);
        let count = u64::try_from(files.len()).unwrap_or(u64::MAX);
        files.truncate(haarness_protocol::MAX_UNRESTORED);
        Self { files, count }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }
}

/// Durable secret storage. Implemented by the CLI over owner-only auth.json;
/// used by provider adapters to persist refreshed OAuth credentials.
#[async_trait]
pub trait CredentialStore: Send + Sync {
    async fn get(&self, namespace: &str, key: &str) -> CoreResult<Option<String>>;
    async fn set(&self, namespace: &str, key: &str, value: &str) -> CoreResult<()>;
    async fn remove(&self, namespace: &str, key: &str) -> CoreResult<()>;
}

/// The outcome of a lifecycle hook run: hooks can block an action, force a
/// permission decision, and inject extra context.
#[derive(Debug, Default, Clone)]
pub struct HookDecision {
    /// The hook could not answer (an extension's handler threw): why. Its
    /// request is refused all the same, never as the hook's own decision.
    pub failure: Option<String>,
    /// Block the action with this reason. After a tool already ran
    /// ([`HookPort::post_tool_use`]) nothing is left to block: the reason is
    /// the hook's feedback, which the model reads after the tool's result.
    pub block: Option<String>,
    /// Extra context appended to the tool result / prompt.
    pub context: Option<String>,
    /// Force the permission outcome (bypasses or forces the prompt).
    pub permission: Option<crate::PermissionDecision>,
    /// Why the hook decided `permission`, as it said it
    /// (`permissionDecisionReason`): an ask's card shows it.
    pub reason: Option<String>,
    /// Replacement tool input returned by a PreToolUse hook.
    pub updated_input: Option<Value>,
    /// A `PermissionRequest` allow that answers Always: the runtime
    /// remembers what Always in the prompt remembers, where the request
    /// offered it to hooks.
    pub always: bool,
}

/// Whom a lifecycle hook runs for: the chat, the agent acting in it, and
/// the folder of its own the chat works in.
#[derive(Debug, Clone)]
pub struct HookCall {
    pub thread: ThreadId,
    /// The agent acting: the chat's agent when it starts, the one a prompt,
    /// tool call or permission request runs on. `None` for other events.
    pub agent: Option<String>,
    /// The chat's own folder (a chat created with a `directory`, as every
    /// chat of the chat home is): its hooks run there and get it as their
    /// `cwd`. `None` for a chat of the project folder.
    pub folder: Option<PathBuf>,
    /// Whether `folder` is also the project folder the hooks are told about
    /// (`CLAUDE_PROJECT_DIR` and its spellings): on the chat home, where a
    /// chat's folder is the only project it has. Elsewhere they get the
    /// server's project folder, where its hook scripts are.
    pub folder_is_project: bool,
}

impl HookCall {
    /// A call for chat `thread`, with no agent, run in the project folder.
    #[must_use]
    pub fn new(thread: ThreadId) -> Self {
        Self {
            thread,
            agent: None,
            folder: None,
            folder_is_project: false,
        }
    }
}

/// Claude-Code-compatible lifecycle hooks. Implemented by the composition
/// root from configuration; the core only invokes them.
#[async_trait]
pub trait HookPort: Send + Sync {
    /// Trusted adapters may append system context and adjust provider options.
    /// Durable transcript and runtime tool/permission selection stay unchanged.
    async fn prepare_request(
        &self,
        _thread: ThreadId,
        _request: &mut ProviderRequest,
    ) -> CoreResult<()> {
        Ok(())
    }
    async fn pre_tool_use(&self, call: &HookCall, tool: &str, arguments: &Value) -> HookDecision;
    /// A tool finished (`is_error`: it failed). Only `context` and `block`
    /// count: both reach the model after the tool's own result.
    async fn post_tool_use(
        &self,
        call: &HookCall,
        tool: &str,
        arguments: &Value,
        output: &str,
        is_error: bool,
    ) -> HookDecision;
    async fn user_prompt_submit(&self, call: &HookCall, prompt: &str) -> HookDecision;
    /// A prompt is about to be shown for `permission` and the `patterns` it
    /// asks about. `detail` is the tool's arguments; when a pattern names
    /// where a file path really leads (a link's target), the runtime asks
    /// about it alone, with the arguments' path replaced by it. `always` is
    /// what an Always answer would remember, given only when the hook may
    /// answer Always for this request (see [`HookDecision::always`]).
    async fn permission_request(
        &self,
        call: &HookCall,
        permission: &str,
        patterns: &[String],
        always: Option<&[String]>,
        detail: &Value,
    ) -> HookDecision;
    /// A root turn has nothing left to do and is about to end (`Stop`).
    /// `active` says hooks already kept this turn going and nothing the
    /// person sent came since (`stop_hook_active`). A hook that blocks the
    /// end answers with its feedback, which the model reads in a message of
    /// the hook's before the turn goes on; `None` lets the turn end.
    async fn stop(&self, _call: &HookCall, _active: bool) -> Option<String> {
        None
    }
    /// Observes only a committed compaction, never a discarded summary.
    async fn post_compact(&self, _call: &HookCall, _trigger: &str, _item: &Item) {}
    /// Observes a terminal failure once, after automatic recovery is exhausted.
    async fn stop_failure(&self, _call: &HookCall, _turn: TurnId, _detail: &Value) {}
    /// A thread was created (`SessionStart` / `session.start`), with its
    /// agent in `call`.
    async fn session_start(&self, _call: &HookCall) {}
    /// A thread was archived (`SessionEnd` / `session.end`).
    async fn session_end(&self, _call: &HookCall, _reason: &str) {}
    /// A root turn completed, once, after the last `stop` let it end
    /// (`TurnEnd` / `chat.turn.end`). `detail` carries `turnId`, `agent`, `provider`, `model` and `finishReason`.
    async fn turn_end(&self, _call: &HookCall, _turn: TurnId, _detail: &Value) {}
    /// Attention-worthy moments: a pending permission prompt or a completed
    /// turn (`Notification`). Observational only; never awaited on the hot path.
    async fn notification(&self, _call: &HookCall, _kind: &str, _message: &str) {}
    /// A notification about a shell command (`command_moved`,
    /// `command_time_limit`) with its `detail` fields (`command_id`,
    /// `reason`, `elapsed_ms`); never its text or output.
    async fn command_notification(
        &self,
        call: &HookCall,
        kind: &str,
        message: &str,
        _detail: &Value,
    ) {
        self.notification(call, kind, message).await;
    }
    /// A new configuration generation became active (`ConfigChange`).
    async fn config_change(&self, _detail: &Value) {}
    /// A slash command is about to expand (`command.execute.before`). A block
    /// aborts the command before its template runs; context joins the turn.
    async fn command_execute_before(
        &self,
        _call: &HookCall,
        _command: &str,
        _arguments: &str,
    ) -> HookDecision {
        HookDecision::default()
    }
    /// Extra environment variables for one shell tool invocation (`shell.env`).
    async fn shell_env(&self, _thread: ThreadId, _cwd: &Path) -> BTreeMap<String, String> {
        BTreeMap::new()
    }
}

#[async_trait]
pub trait McpRegistry: Send + Sync {
    fn tool_snapshot(&self) -> Vec<ToolDefinition>;
    async fn list(&self) -> CoreResult<Vec<McpServerInfo>>;
    async fn configure(&self, name: &str, config: McpConfigureRequest)
    -> CoreResult<McpServerInfo>;
    async fn reconnect(&self, name: &str) -> CoreResult<McpServerInfo>;
    async fn disconnect(&self, name: &str) -> CoreResult<McpServerInfo>;
    async fn tools(&self, name: &str) -> CoreResult<Vec<ToolDefinition>>;
    async fn call(&self, name: &str, tool: &str, arguments: Value) -> CoreResult<ToolOutput>;
    /// The server that offers tool `tool` (`mcp__<server>__<tool>`). By
    /// default what comes before the first `__` after `mcp__`, for
    /// registries that keep no map of their tools.
    fn tool_server(&self, tool: &str) -> Option<String> {
        let rest = tool.strip_prefix("mcp__")?;
        Some(
            rest.split_once("__")
                .map_or(rest, |(server, _)| server)
                .to_owned(),
        )
    }
    /// Connected servers that declare the resources capability, by name.
    /// The model's resource tools are offered only while there is one.
    fn resource_servers(&self) -> Vec<String> {
        Vec::new()
    }
    /// Completes once every server still on its first start (the start
    /// Haarness began for its configuration, when it started or on a
    /// reload) has connected or failed; `None` when none is. Haarness
    /// answers before its MCP servers have started, so a turn begun
    /// meanwhile waits for this and is offered the tools one begun a moment
    /// later would be.
    fn starting(&self) -> Option<futures::future::BoxFuture<'static, ()>> {
        None
    }
    async fn resources(&self, name: &str) -> CoreResult<Vec<Value>>;
    async fn resource_templates(&self, name: &str) -> CoreResult<Vec<Value>>;
    async fn read_resource(&self, name: &str, uri: &str) -> CoreResult<Value>;
    async fn prompts(&self, name: &str) -> CoreResult<Vec<Value>>;
    async fn get_prompt(&self, name: &str, prompt: &str, arguments: Value) -> CoreResult<Value>;
}

#[async_trait]
pub trait SkillRegistry: Send + Sync {
    async fn discover(&self) -> CoreResult<Vec<SkillInfo>>;
    async fn load(&self, name: &str) -> CoreResult<String>;
    async fn describe(&self, name: &str) -> CoreResult<SkillInfo> {
        self.discover()
            .await?
            .into_iter()
            .find(|s| s.name == name)
            .ok_or_else(|| crate::CoreError::NotFound(format!("skill {name}")))
    }
    /// The skill `name` names and its file's text, read at once and without
    /// counting it as loaded, for an agent that starts with it (see
    /// [`crate::definitions::preload_skills`]). `None` when no skill has that
    /// name, it is turned off, or it is a project's skill and the project's
    /// files are not trusted; a registry that cannot answer at once has none.
    fn peek(&self, _name: &str) -> Option<(SkillInfo, String)> {
        None
    }
}

/// Explicit grants shared by linked worktrees of one local Git repository.
/// Implementations persist atomically and reload on each tool boundary.
pub trait RepositoryApprovalStore: Send + Sync {
    fn identity(&self) -> &str;
    fn load(&self) -> CoreResult<Vec<crate::PermissionRule>>;
    fn save(&self, rules: &[crate::PermissionRule]) -> CoreResult<()>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gemini_dropped_calls_finish_incomplete_not_complete_or_failed() {
        for reason in [
            "MALFORMED_FUNCTION_CALL",
            "malformed_function_call",
            "UNEXPECTED_TOOL_CALL",
        ] {
            assert!(ProviderEvent::dropped_tool_call(reason), "{reason}");
            assert!(
                matches!(
                    ProviderEvent::finish_error(reason),
                    Some(CoreError::ProviderIncomplete(kept)) if kept == reason
                ),
                "{reason}"
            );
        }
        for reason in ["STOP", "tool_calls", "OTHER", "SAFETY", "error"] {
            assert!(!ProviderEvent::dropped_tool_call(reason), "{reason}");
        }
    }
}

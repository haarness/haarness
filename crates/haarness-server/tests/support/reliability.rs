use super::*;
use haarness_core::{CustomAgent, HookCall, HookDecision, HookPort};
use haarness_protocol::{Item, ItemData, TurnId};
use std::path::PathBuf;
use std::sync::{
    Mutex,
    atomic::{AtomicUsize, Ordering},
};

struct Script {
    authenticated: bool,
    rounds: Vec<Vec<CoreResult<ProviderEvent>>>,
    calls: AtomicUsize,
    requests: Mutex<Vec<ProviderRequest>>,
}
#[async_trait]
impl ModelProvider for Script {
    fn id(&self) -> &str {
        "echo"
    }
    fn info(&self) -> ProviderInfo {
        let mut info = Echo.info();
        info.models[0].tools = true;
        // A release named the way Claude Code agent files write it.
        let mut claude = info.models[0].clone();
        claude.id = "claude-sonnet-5-5".into();
        info.models.push(claude);
        info.authenticated = self.authenticated;
        info
    }
    async fn stream(
        &self,
        request: ProviderRequest,
        _: CancellationToken,
    ) -> CoreResult<ProviderStream> {
        if let Some(title) = title_fixture(&request) {
            return title;
        }
        self.requests.lock().unwrap().push(request);
        let index = self
            .calls
            .fetch_add(1, Ordering::SeqCst)
            .min(self.rounds.len() - 1);
        Ok(Box::pin(stream::iter(self.rounds[index].clone())))
    }
}
#[derive(Default)]
struct Hooks {
    failures: Mutex<Vec<Value>>,
    compacted: Mutex<Vec<String>>,
    failure_gate: Option<(tokio::sync::Notify, tokio::sync::Notify)>,
}
#[async_trait]
impl HookPort for Hooks {
    async fn pre_tool_use(&self, _: &HookCall, _: &str, _: &Value) -> HookDecision {
        HookDecision::default()
    }
    async fn post_tool_use(
        &self,
        _: &HookCall,
        _: &str,
        _: &Value,
        _: &str,
        _: bool,
    ) -> HookDecision {
        HookDecision::default()
    }
    async fn user_prompt_submit(&self, _: &HookCall, _: &str) -> HookDecision {
        HookDecision::default()
    }
    async fn permission_request(
        &self,
        _: &HookCall,
        _: &str,
        _: &[String],
        _: Option<&[String]>,
        _: &Value,
    ) -> HookDecision {
        HookDecision::default()
    }
    async fn post_compact(&self, _: &HookCall, trigger: &str, _: &Item) {
        self.compacted.lock().unwrap().push(trigger.into());
    }
    async fn stop_failure(&self, _: &HookCall, _: TurnId, detail: &Value) {
        self.failures.lock().unwrap().push(detail.clone());
        if let Some((entered, release)) = &self.failure_gate {
            entered.notify_one();
            release.notified().await;
        }
    }
}
fn finish(reason: &str) -> ProviderEvent {
    ProviderEvent::Finished {
        reason: reason.into(),
    }
}
fn text(value: &str) -> ProviderEvent {
    ProviderEvent::TextDelta(value.into())
}
fn usage() -> ProviderEvent {
    ProviderEvent::Usage {
        input_tokens: 12,
        output_tokens: 4,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
    }
}
fn setup(
    rounds: Vec<Vec<ProviderEvent>>,
    config: RuntimeConfig,
) -> (PathBuf, AgentRuntime, Arc<Script>, Arc<Hooks>) {
    setup_authenticated(rounds, config, true)
}
fn setup_authenticated(
    rounds: Vec<Vec<ProviderEvent>>,
    config: RuntimeConfig,
    authenticated: bool,
) -> (PathBuf, AgentRuntime, Arc<Script>, Arc<Hooks>) {
    let rounds = rounds
        .into_iter()
        .map(|round| round.into_iter().map(Ok).collect())
        .collect();
    setup_streams(rounds, config, authenticated)
}
/// Rounds whose streams can also end in an error, as a connection that
/// breaks partway does.
fn setup_streams(
    rounds: Vec<Vec<CoreResult<ProviderEvent>>>,
    config: RuntimeConfig,
    authenticated: bool,
) -> (PathBuf, AgentRuntime, Arc<Script>, Arc<Hooks>) {
    let directory =
        std::env::temp_dir().join(format!("haarness-reliability-{}", uuid::Uuid::now_v7()));
    std::fs::create_dir_all(&directory).unwrap();
    let provider = Arc::new(Script {
        authenticated,
        rounds,
        calls: AtomicUsize::new(0),
        requests: Mutex::new(vec![]),
    });
    let hooks = Arc::new(Hooks::default());
    let runtime = AgentRuntime::with_config(
        Arc::new(SqliteStore::in_memory().unwrap()),
        Arc::new(StaticProviderRegistry::new(vec![
            provider.clone() as Arc<dyn ModelProvider>
        ])),
        Arc::new(NativeToolRegistry::new(directory.clone())),
        EventBus::new(128),
        directory.clone(),
        String::new(),
        config,
    )
    .with_hooks(hooks.clone());
    (directory, runtime, provider, hooks)
}
async fn settled(runtime: &AgentRuntime, turn: &Turn) -> Turn {
    let finished = wait_done(runtime, turn).await;
    wait_idle(runtime, turn.thread_id).await;
    finished
}

#[tokio::test]
async fn reliability_recovers_missing_and_unknown_finishes_preserving_output_and_usage() {
    for reason in [None, Some("unknown"), Some("other")] {
        let mut first = vec![text("partial answer"), usage()];
        if let Some(reason) = reason {
            first.push(finish(reason));
        }
        let (directory, runtime, provider, hooks) = setup(
            vec![
                first,
                vec![text("continued answer"), usage(), finish("completed")],
            ],
            RuntimeConfig::default(),
        );
        let thread = echo_thread(&runtime).await;
        let turn = runtime
            .start_turn(thread.id, turn_request("recover"))
            .await
            .unwrap();
        assert_eq!(settled(&runtime, &turn).await.status, TurnStatus::Completed);
        assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
        let items = runtime.items(thread.id, None).await.unwrap();
        assert_eq!(
            items
                .iter()
                .filter(|item| matches!(
                    &item.data,
                    ItemData::Usage {
                        input_tokens: 12,
                        ..
                    }
                ))
                .count(),
            2
        );
        assert!(items.iter().any(|item| matches!(&item.data, ItemData::AssistantMessage {text, .. } if text == "partial answer")));
        assert!(provider.requests.lock().unwrap()[1].messages.iter().any(|message| matches!(message, ProviderMessage::Text {content,..} if content.contains("Continue from the saved partial response"))));
        assert!(hooks.failures.lock().unwrap().is_empty());
        std::fs::remove_dir_all(directory).unwrap();
    }
}

#[tokio::test]
async fn reliability_empty_retry_is_bounded_and_failure_hook_fires_once() {
    let (directory, runtime, provider, hooks) =
        setup(vec![vec![usage()]], RuntimeConfig::default());
    let thread = echo_thread(&runtime).await;
    let turn = runtime
        .start_turn(thread.id, turn_request("recover"))
        .await
        .unwrap();
    assert_eq!(settled(&runtime, &turn).await.status, TurnStatus::Failed);
    assert_eq!(provider.calls.load(Ordering::SeqCst), 4);
    assert_eq!(hooks.failures.lock().unwrap().len(), 1);
    assert_eq!(hooks.failures.lock().unwrap()[0]["error"], "incomplete");
    let requests = provider.requests.lock().unwrap();
    assert_eq!(
        serde_json::to_value(&requests[0].messages).unwrap(),
        serde_json::to_value(&requests[1].messages).unwrap()
    );
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn reliability_explicit_error_preserves_text_without_retry() {
    let (directory, runtime, provider, hooks) = setup(
        vec![vec![text("partial"), usage(), finish("error")]],
        RuntimeConfig::default(),
    );
    let thread = echo_thread(&runtime).await;
    let turn = runtime
        .start_turn(thread.id, turn_request("error"))
        .await
        .unwrap();
    assert_eq!(settled(&runtime, &turn).await.status, TurnStatus::Failed);
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    assert_eq!(hooks.failures.lock().unwrap().len(), 1);
    assert!(runtime.items(thread.id, None).await.unwrap().iter().any(
        |item| matches!(&item.data, ItemData::AssistantMessage {text, .. } if text == "partial")
    ));
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn reliability_cancellation_stops_recovery_without_failure_hook() {
    let (directory, runtime, provider, hooks) =
        setup(vec![vec![finish("unknown")]], RuntimeConfig::default());
    let thread = echo_thread(&runtime).await;
    let turn = runtime
        .start_turn(thread.id, turn_request("cancel"))
        .await
        .unwrap();
    while provider.calls.load(Ordering::SeqCst) == 0 {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    runtime.interrupt(turn.id).await.unwrap();
    assert_eq!(
        settled(&runtime, &turn).await.status,
        TurnStatus::Interrupted
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    assert!(hooks.failures.lock().unwrap().is_empty());
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn reliability_incomplete_tool_calls_are_closed_without_execution() {
    let call = ProviderEvent::ToolCall {
        call_id: "unfinished".into(),
        name: "write".into(),
        arguments: serde_json::json!({"path":"must-not-exist","content":"bad"}),
        provider_metadata: Value::Null,
    };
    let (directory, runtime, provider, _) = setup(
        vec![
            vec![call, finish("unknown")],
            vec![text("recovered"), finish("completed")],
        ],
        RuntimeConfig::default(),
    );
    let thread = echo_thread(&runtime).await;
    let turn = runtime
        .start_turn(thread.id, turn_request("recover tool"))
        .await
        .unwrap();
    assert_eq!(settled(&runtime, &turn).await.status, TurnStatus::Completed);
    assert!(!directory.join("must-not-exist").exists());
    assert!(provider.requests.lock().unwrap()[1].messages.iter().any(|message| matches!(message, ProviderMessage::ToolResult {call_id,..} if call_id == "unfinished")));
    std::fs::remove_dir_all(directory).unwrap();
}

/// How a connection that breaks partway through a response reaches the
/// runtime: reqwest's body errors with their causes, and a Haarness router's
/// words for an upstream that fell silent or broke off.
const CUTS: [&str; 4] = [
    "request or response body error: connection reset by peer (os error 54)",
    "error decoding response body: connection closed before message completed",
    "upstream stream became idle",
    "upstream stream failed: error decoding response body",
];

fn cut(message: &str) -> CoreResult<ProviderEvent> {
    Err(CoreError::Provider(message.into()))
}

fn recovery_note(request: &ProviderRequest) -> bool {
    request.messages.iter().any(|message| matches!(message, ProviderMessage::Text {content,..} if content.contains("Continue from the saved partial response")))
}

#[tokio::test]
async fn reliability_connection_cut_after_output_continues_from_the_partial_answer() {
    for message in CUTS {
        let (directory, runtime, provider, hooks) = setup_streams(
            vec![
                vec![Ok(text("partial answer")), Ok(usage()), cut(message)],
                vec![Ok(text("rest of it")), Ok(usage()), Ok(finish("completed"))],
            ],
            RuntimeConfig::default(),
            true,
        );
        let thread = echo_thread(&runtime).await;
        let turn = runtime
            .start_turn(thread.id, turn_request("cut"))
            .await
            .unwrap();
        let finished = settled(&runtime, &turn).await;
        assert_eq!(
            finished.status,
            TurnStatus::Completed,
            "{message}: {:?}",
            finished.error
        );
        assert_eq!(provider.calls.load(Ordering::SeqCst), 2, "{message}");
        let items = runtime.items(thread.id, None).await.unwrap();
        let answers = items
            .iter()
            .filter_map(|item| match &item.data {
                ItemData::AssistantMessage { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(answers, ["partial answer", "rest of it"], "{message}");
        assert!(
            !items
                .iter()
                .any(|item| matches!(item.data, ItemData::Error { .. })),
            "{message}"
        );
        assert!(recovery_note(&provider.requests.lock().unwrap()[1]));
        assert!(hooks.failures.lock().unwrap().is_empty(), "{message}");
        std::fs::remove_dir_all(directory).unwrap();
    }
}

#[tokio::test]
async fn reliability_connection_cut_after_a_tool_call_closes_it_without_running_it() {
    let call = ProviderEvent::ToolCall {
        call_id: "cut-call".into(),
        name: "write".into(),
        arguments: serde_json::json!({"path":"must-not-exist","content":"bad"}),
        provider_metadata: Value::Null,
    };
    let (directory, runtime, provider, _) = setup_streams(
        vec![
            vec![Ok(call), cut(CUTS[0])],
            vec![Ok(text("recovered")), Ok(finish("completed"))],
        ],
        RuntimeConfig::default(),
        true,
    );
    let thread = echo_thread(&runtime).await;
    let turn = runtime
        .start_turn(thread.id, turn_request("cut tool"))
        .await
        .unwrap();
    assert_eq!(settled(&runtime, &turn).await.status, TurnStatus::Completed);
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    assert!(!directory.join("must-not-exist").exists());
    assert!(
        provider.requests.lock().unwrap()[1]
            .messages
            .iter()
            .any(|message| matches!(message,
        ProviderMessage::ToolResult {call_id,is_error:true,..} if call_id == "cut-call"))
    );
    // What the model reads, and the person sees on the call, in plain words.
    assert!(runtime.items(thread.id, None).await.unwrap().iter().any(|item| matches!(&item.data,
        ItemData::ToolResult {call_id,output,is_error:true,..} if call_id == "cut-call"
            && output == "The connection to Echo broke off before this call ran, so it did not run.")));
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn reliability_connection_cut_before_any_output_sends_the_request_again() {
    let (directory, runtime, provider, hooks) = setup_streams(
        vec![
            // What a chunked body that ends early reads as, which nothing
            // retried before.
            vec![
                Ok(ProviderEvent::ContentStarted),
                cut("error decoding response body: unexpected EOF during chunk size line"),
            ],
            vec![Ok(text("answered")), Ok(finish("stop"))],
        ],
        RuntimeConfig::default(),
        true,
    );
    let thread = echo_thread(&runtime).await;
    let turn = runtime
        .start_turn(thread.id, turn_request("cut first"))
        .await
        .unwrap();
    let finished = settled(&runtime, &turn).await;
    assert_eq!(
        finished.status,
        TurnStatus::Completed,
        "{:?}",
        finished.error
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    {
        let requests = provider.requests.lock().unwrap();
        // Nothing reached the person, so the same request is sent again.
        assert!(!recovery_note(&requests[1]));
        assert_eq!(
            serde_json::to_value(&requests[0].messages).unwrap(),
            serde_json::to_value(&requests[1].messages).unwrap()
        );
    }
    let items = runtime.items(thread.id, None).await.unwrap();
    assert!(
        !items
            .iter()
            .any(|item| matches!(item.data, ItemData::Error { .. }))
    );
    assert!(hooks.failures.lock().unwrap().is_empty());
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn reliability_connection_cut_after_the_response_finished_loses_nothing() {
    // A text answer: one request, nothing to continue.
    let (directory, runtime, provider, hooks) = setup_streams(
        vec![vec![
            Ok(text("whole answer")),
            Ok(usage()),
            Ok(finish("stop")),
            cut(CUTS[0]),
        ]],
        RuntimeConfig::default(),
        true,
    );
    let thread = echo_thread(&runtime).await;
    let turn = runtime
        .start_turn(thread.id, turn_request("finished then cut"))
        .await
        .unwrap();
    let finished = settled(&runtime, &turn).await;
    assert_eq!(
        finished.status,
        TurnStatus::Completed,
        "{:?}",
        finished.error
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    let items = runtime.items(thread.id, None).await.unwrap();
    assert!(items.iter().any(
        |item| matches!(&item.data, ItemData::AssistantMessage {text, .. } if text == "whole answer")
    ));
    assert!(
        !items
            .iter()
            .any(|item| matches!(item.data, ItemData::Error { .. }))
    );
    assert!(hooks.failures.lock().unwrap().is_empty());
    std::fs::remove_dir_all(directory).unwrap();

    // A finished response's tool calls run as usual.
    let call = ProviderEvent::ToolCall {
        call_id: "finished-call".into(),
        name: "bash".into(),
        arguments: serde_json::json!({"command":"printf ran >> ran.txt"}),
        provider_metadata: Value::Null,
    };
    let (directory, runtime, provider, _) = setup_streams(
        vec![
            vec![Ok(call), Ok(finish("tool_calls")), cut(CUTS[1])],
            vec![Ok(text("after the call")), Ok(finish("stop"))],
        ],
        RuntimeConfig::default(),
        true,
    );
    let thread = echo_thread(&runtime).await;
    let turn = runtime
        .start_turn(thread.id, turn_request("finished call then cut"))
        .await
        .unwrap();
    let finished = settled(&runtime, &turn).await;
    assert_eq!(
        finished.status,
        TurnStatus::Completed,
        "{:?}",
        finished.error
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        std::fs::read_to_string(directory.join("ran.txt")).unwrap(),
        "ran"
    );
    let requests = provider.requests.lock().unwrap();
    assert!(requests[1].messages.iter().any(|message| matches!(message,
        ProviderMessage::ToolResult {call_id,is_error:false,..} if call_id == "finished-call")));
    assert!(!recovery_note(&requests[1]));
    drop(requests);
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn reliability_connection_cut_every_time_fails_after_the_recoveries() {
    let (directory, runtime, provider, hooks) = setup_streams(
        vec![vec![Ok(text("partial")), cut(CUTS[0])]],
        RuntimeConfig::default(),
        true,
    );
    let thread = echo_thread(&runtime).await;
    let turn = runtime
        .start_turn(thread.id, turn_request("cut always"))
        .await
        .unwrap();
    let finished = settled(&runtime, &turn).await;
    assert_eq!(finished.status, TurnStatus::Failed);
    assert_eq!(provider.calls.load(Ordering::SeqCst), 4);
    // Plain words, never the transport's: the turn's error is what every
    // client shows, and the error row says the same.
    let plain = "The connection to Echo kept breaking off mid-answer. Check the network connection, then send a message to continue.";
    assert_eq!(finished.error.as_deref(), Some(plain));
    assert!(
        runtime
            .items(thread.id, None)
            .await
            .unwrap()
            .iter()
            .any(|item| matches!(&item.data, ItemData::Error { message, .. } if message == plain))
    );
    assert_eq!(hooks.failures.lock().unwrap().len(), 1);
    assert_eq!(hooks.failures.lock().unwrap()[0]["error"], "incomplete");
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn reliability_error_the_provider_sends_after_output_is_not_retried() {
    for message in [
        r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#,
        "invalid SSE JSON: EOF while parsing an object at line 1 column 12",
    ] {
        let (directory, runtime, provider, hooks) = setup_streams(
            vec![
                vec![Ok(text("partial")), cut(message)],
                vec![Ok(text("must not be asked")), Ok(finish("completed"))],
            ],
            RuntimeConfig::default(),
            true,
        );
        let thread = echo_thread(&runtime).await;
        let turn = runtime
            .start_turn(thread.id, turn_request("explicit"))
            .await
            .unwrap();
        assert_eq!(
            settled(&runtime, &turn).await.status,
            TurnStatus::Failed,
            "{message}"
        );
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1, "{message}");
        assert_eq!(hooks.failures.lock().unwrap()[0]["error"], "provider");
        assert!(runtime.items(thread.id, None).await.unwrap().iter().any(
            |item| matches!(&item.data, ItemData::AssistantMessage {text, .. } if text == "partial")
        ));
        std::fs::remove_dir_all(directory).unwrap();
    }
}

#[tokio::test]
async fn reliability_manual_compaction_observes_committed_item_once() {
    let (directory, runtime, _, hooks) = setup(
        vec![vec![text("summary"), finish("completed")]],
        RuntimeConfig::default(),
    );
    let thread = echo_thread(&runtime).await;
    runtime
        .compact(
            thread.id,
            haarness_protocol::CompactRequest {
                summary: Some("summary".into()),
                files_touched: vec![],
                outstanding: vec![],
                todo_checkpoint: None,
                tail_start_sequence: None,
                kept_sequences: Vec::new(),
                tool_output_chars: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(*hooks.compacted.lock().unwrap(), vec!["manual"]);
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn reliability_configured_missing_model_falls_back_and_reports_in_foreground_result() {
    let call = ProviderEvent::ToolCall {
        call_id: "child".into(),
        name: "task".into(),
        arguments: serde_json::json!({"prompt":"child request","description":"child","agent":"reviewer"}),
        provider_metadata: Value::Null,
    };
    let mut config = RuntimeConfig::default();
    config.custom_agents.push(CustomAgent {
        id: "reviewer".into(),
        mode: Some("subagent".into()),
        model: Some("echo/retired-model".into()),
        ..CustomAgent::default()
    });
    let (directory, runtime, provider, _) = setup(
        vec![
            vec![call, finish("completed")],
            vec![text("child response"), finish("completed")],
        ],
        config,
    );
    let thread = echo_thread(&runtime).await;
    let turn = runtime
        .start_turn(thread.id, turn_request("delegate"))
        .await
        .unwrap();
    assert_eq!(settled(&runtime, &turn).await.status, TurnStatus::Completed);
    assert!(
        provider
            .requests
            .lock()
            .unwrap()
            .iter()
            .all(|request| request.model == "echo-1")
    );
    assert!(runtime.items(thread.id,None).await.unwrap().iter().any(|item| matches!(&item.data, ItemData::ToolResult {output,..} if output.contains("Configured model") && output.contains("echo/echo-1") && output.contains("child response"))));
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn reliability_failed_summary_preserves_transcript_and_does_not_fire_compaction_hook() {
    for reason in [None, Some("unknown"), Some("error"), Some("content_filter")] {
        let mut summary = vec![text("truncated summary")];
        if let Some(reason) = reason {
            summary.push(finish(reason));
        }
        let (directory, runtime, _, hooks) = setup(
            vec![vec![text("original"), finish("done")], summary],
            RuntimeConfig::default(),
        );
        let thread = echo_thread(&runtime).await;
        let turn = runtime
            .start_turn(thread.id, turn_request("original question"))
            .await
            .unwrap();
        settled(&runtime, &turn).await;
        let before = serde_json::to_value(runtime.items(thread.id, None).await.unwrap()).unwrap();
        assert!(runtime.compact_with_llm(thread.id).await.is_err());
        assert_eq!(
            serde_json::to_value(runtime.items(thread.id, None).await.unwrap()).unwrap(),
            before
        );
        assert!(hooks.compacted.lock().unwrap().is_empty());
        std::fs::remove_dir_all(directory).unwrap();
    }
}

#[tokio::test]
async fn reliability_input_arriving_during_failure_hook_starts_a_fresh_turn() {
    let (directory, runtime, _, _) = setup(
        vec![
            vec![finish("error")],
            vec![text("second answer"), finish("done")],
        ],
        RuntimeConfig::default(),
    );
    let hooks = Arc::new(Hooks {
        failure_gate: Some((tokio::sync::Notify::new(), tokio::sync::Notify::new())),
        ..Hooks::default()
    });
    let runtime = Arc::new(runtime.with_hooks(hooks.clone()));
    let thread = echo_thread(&runtime).await;
    let first = runtime
        .start_turn(thread.id, turn_request("fail first"))
        .await
        .unwrap();
    let (entered, release) = hooks.failure_gate.as_ref().unwrap();
    tokio::time::timeout(Duration::from_secs(3), entered.notified())
        .await
        .unwrap();
    let next = tokio::spawn({
        let runtime = runtime.clone();
        async move {
            runtime
                .queue_input(
                    thread.id,
                    haarness_protocol::QueueInputRequest {
                        preview: None,
                        reasoning_effort: None,
                        delivery: haarness_protocol::InputDelivery::Steer,
                        request_id: haarness_protocol::RequestId::new(),
                        text: "follow up during cleanup".into(),
                        attachments: vec![],
                        resources: Vec::new(),
                        synthetic: false,
                        ..Default::default()
                    },
                )
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(!next.is_finished(), "admission waits for failure cleanup");
    release.notify_one();
    let next = tokio::time::timeout(Duration::from_secs(3), next)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let next = next.turn.expect("fresh turn after failure cleanup");
    assert_ne!(first.id, next.id);
    assert_eq!(settled(&runtime, &next).await.status, TurnStatus::Completed);
    assert_eq!(hooks.failures.lock().unwrap().len(), 1);
    let items = runtime.items(thread.id, None).await.unwrap();
    assert!(items.iter().any(|item| matches!(&item.data, ItemData::UserMessage {text,..} if text == "follow up during cleanup")));
    std::fs::remove_dir_all(directory).unwrap();
}

/// A client that reads a turn as ended and sends the chat's next message at
/// once gets a new turn, though the ended turn is still finishing up (here,
/// its failure hook): it is not refused as if a turn still ran.
#[tokio::test]
async fn reliability_a_new_turn_sent_once_the_last_reads_as_ended_starts() {
    let (directory, runtime, _, _) = setup(
        vec![
            vec![text("first answer"), finish("done")],
            vec![finish("error")],
            vec![text("third answer"), finish("done")],
        ],
        RuntimeConfig::default(),
    );
    let hooks = Arc::new(Hooks {
        failure_gate: Some((tokio::sync::Notify::new(), tokio::sync::Notify::new())),
        ..Hooks::default()
    });
    let runtime = Arc::new(runtime.with_hooks(hooks.clone()));
    let thread = echo_thread(&runtime).await;
    let first = runtime
        .start_turn(thread.id, turn_request("first"))
        .await
        .unwrap();
    assert_eq!(
        settled(&runtime, &first).await.status,
        TurnStatus::Completed
    );

    let second = runtime
        .start_turn(thread.id, turn_request("fail second"))
        .await
        .unwrap();
    let (entered, release) = hooks.failure_gate.as_ref().unwrap();
    tokio::time::timeout(Duration::from_secs(3), entered.notified())
        .await
        .unwrap();
    assert_eq!(
        runtime.turn(second.id).await.unwrap().status,
        TurnStatus::Failed,
        "a client reads the turn as ended while its failure hook runs"
    );
    let next = tokio::spawn({
        let runtime = runtime.clone();
        async move {
            runtime
                .start_turn(thread.id, turn_request("sent once it ended"))
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(
        !next.is_finished(),
        "the new turn waits for the ended one to let the chat go"
    );
    release.notify_one();
    let next = tokio::time::timeout(Duration::from_secs(3), next)
        .await
        .unwrap()
        .unwrap()
        .expect("a new turn, not a refusal");
    assert_ne!(next.id, second.id);
    assert_eq!(settled(&runtime, &next).await.status, TurnStatus::Completed);
    std::fs::remove_dir_all(directory).unwrap();
}

/// Hooks whose `StopFailure` holds a failed turn until the test lets it go.
fn gated_hooks() -> Arc<Hooks> {
    Arc::new(Hooks {
        failure_gate: Some((tokio::sync::Notify::new(), tokio::sync::Notify::new())),
        ..Hooks::default()
    })
}

/// Waits until `failed` is held in its `StopFailure` hook: a client reads it
/// as failed while it still holds its chat.
async fn held_as_failed(runtime: &AgentRuntime, hooks: &Hooks, failed: &Turn) {
    let (entered, _) = hooks.failure_gate.as_ref().unwrap();
    tokio::time::timeout(Duration::from_secs(10), entered.notified())
        .await
        .unwrap();
    assert_eq!(
        runtime.turn(failed.id).await.unwrap().status,
        TurnStatus::Failed
    );
}

fn refused_as_busy(result: &CoreResult<Turn>) -> bool {
    matches!(result, Err(CoreError::Conflict(message)) if message == haarness_core::CHAT_BUSY)
}

/// A message queued while a turn ran starts before one sent through `/turns`
/// as that turn ends, which is refused at once rather than overtaking it.
#[tokio::test]
async fn reliability_a_turn_sent_as_the_last_ends_does_not_overtake_a_queued_message() {
    let provider = DeferredGate::default();
    let hooks = gated_hooks();
    let runtime = Arc::new(
        deferred_runtime(
            provider.clone(),
            Arc::new(SqliteStore::in_memory().unwrap()),
        )
        .with_hooks(hooks.clone()),
    );
    let thread = echo_thread(&runtime).await;
    let failing = runtime
        .start_turn(thread.id, turn_request("fail original"))
        .await
        .unwrap();
    provider.wait().await;
    let queued = runtime
        .queue_input(thread.id, deferred_request("queued earlier"))
        .await
        .unwrap();
    assert!(queued.queued);
    provider.next();
    held_as_failed(&runtime, &hooks, &failing).await;
    let late = tokio::spawn({
        let runtime = runtime.clone();
        async move {
            runtime
                .start_turn(thread.id, turn_request("sent after it read as failed"))
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let answered_at_once = late.is_finished();
    hooks.failure_gate.as_ref().unwrap().1.notify_one();
    let late = tokio::time::timeout(Duration::from_secs(10), late)
        .await
        .unwrap()
        .unwrap();
    assert!(refused_as_busy(&late), "{late:?}");
    assert!(answered_at_once, "it has nothing to wait for");
    provider.wait().await;
    let next = provider.requests.lock().unwrap().last().unwrap().clone();
    assert!(next.ends_with("queued earlier"), "{next:?}");
    // This provider fails it too, its history holding the first message.
    provider.next();
    hooks.failure_gate.as_ref().unwrap().1.notify_one();
    wait_idle(&runtime, thread.id).await;
    assert!(
        runtime
            .input_queue(thread.id)
            .await
            .unwrap()
            .items
            .is_empty()
    );
}

/// Goes on after its turn is stopped until the test lets it go, as a command
/// that takes a moment to stop does.
struct SlowToStop {
    started: tokio::sync::Notify,
    let_go: tokio::sync::Notify,
}

#[async_trait]
impl Tool for SlowToStop {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "slow_to_stop".into(),
            description: "Fixture".into(),
            input_schema: serde_json::json!({"type":"object","additionalProperties":false}),
        }
    }

    fn side_effectful(&self) -> bool {
        false
    }

    async fn execute(&self, _: Value, _: ToolContext) -> CoreResult<ToolOutput> {
        self.started.notify_one();
        self.let_go.notified().await;
        Err(CoreError::Cancelled)
    }
}

struct SlowToStopRegistry(Arc<SlowToStop>);

impl ToolRegistry for SlowToStopRegistry {
    fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        (name == "slow_to_stop").then(|| self.0.clone() as Arc<dyn Tool>)
    }

    fn list(&self) -> Vec<ToolDefinition> {
        vec![self.0.definition()]
    }
}

/// A turn stopped with steering it had not answered is followed by the turn
/// that answers it, not by a message sent through `/turns` while the stopped
/// turn, which reads as interrupted at once, still winds down.
#[tokio::test]
async fn reliability_a_turn_sent_as_a_stopped_one_ends_does_not_overtake_its_steering() {
    let tool = Arc::new(SlowToStop {
        started: tokio::sync::Notify::new(),
        let_go: tokio::sync::Notify::new(),
    });
    let mut config = RuntimeConfig {
        approval_mode: haarness_protocol::ApprovalMode::Review,
        ..RuntimeConfig::default()
    };
    config.base_rules.push(haarness_core::PermissionRule {
        pattern: "slow_to_stop:*".into(),
        decision: haarness_core::PermissionDecision::Allow,
    });
    let runtime = Arc::new(AgentRuntime::with_config(
        Arc::new(SqliteStore::in_memory().unwrap()),
        Arc::new(StaticProviderRegistry::new(vec![
            Arc::new(Capturing::default()) as Arc<dyn ModelProvider>,
        ])),
        Arc::new(SlowToStopRegistry(tool.clone())),
        EventBus::new(128),
        std::env::temp_dir(),
        String::new(),
        config,
    ));
    let thread = echo_thread(&runtime).await;
    let turn = runtime
        .start_turn(thread.id, turn_request("!tool slow_to_stop {}"))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), tool.started.notified())
        .await
        .unwrap();
    let mut steer = deferred_request("actually explain the plan");
    steer.delivery = haarness_protocol::InputDelivery::Steer;
    runtime.queue_input(thread.id, steer).await.unwrap();
    let stopped = runtime.interrupt_with(turn.id, true).await.unwrap();
    assert_eq!(stopped.status, TurnStatus::Interrupted);
    let late = tokio::spawn({
        let runtime = runtime.clone();
        async move {
            runtime
                .start_turn(thread.id, turn_request("sent after it read as stopped"))
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    tool.let_go.notify_one();
    let late = tokio::time::timeout(Duration::from_secs(10), late)
        .await
        .unwrap()
        .unwrap();
    assert!(refused_as_busy(&late), "{late:?}");
    tokio::time::timeout(Duration::from_secs(10), async {
        while !runtime
            .items(thread.id, None)
            .await
            .unwrap()
            .iter()
            .any(|item| {
                matches!(&item.data, ItemData::AssistantMessage { text, .. } if text.contains("stopped your previous work"))
            })
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("a turn answers the steering");
    wait_idle(&runtime, thread.id).await;
}

/// Messages sent together while an ended turn holds on to its chat (here, a
/// failure hook that does not let go) each have their answer within the one
/// 10 s wait, not one after the other: the second one's came after 20 s,
/// past the 15 s a client gives a request.
#[tokio::test]
async fn reliability_messages_sent_together_as_a_turn_ends_wait_side_by_side() {
    let (directory, runtime, _, _) = setup(vec![vec![finish("error")]], RuntimeConfig::default());
    let hooks = gated_hooks();
    let runtime = Arc::new(runtime.with_hooks(hooks.clone()));
    let thread = echo_thread(&runtime).await;
    let failing = runtime
        .start_turn(thread.id, turn_request("fail"))
        .await
        .unwrap();
    held_as_failed(&runtime, &hooks, &failing).await;
    let sent = std::time::Instant::now();
    let waiting = ["one", "two", "three"].map(|text| {
        let runtime = runtime.clone();
        tokio::spawn(async move {
            let result = runtime.start_turn(thread.id, turn_request(text)).await;
            (result, sent.elapsed())
        })
    });
    for task in waiting {
        let (result, took) = task.await.unwrap();
        assert!(refused_as_busy(&result), "{result:?}");
        assert!(took < Duration::from_secs(15), "answered after {took:?}");
    }
    hooks.failure_gate.as_ref().unwrap().1.notify_one();
    wait_idle(&runtime, thread.id).await;
    std::fs::remove_dir_all(directory).unwrap();
}

/// Of the messages that wait for one ended turn, one becomes the next turn
/// and the rest are refused, though that turn too reads as ended by the time
/// they look: none was sent after it.
#[tokio::test]
async fn reliability_a_waiting_message_does_not_follow_a_turn_that_started_meanwhile() {
    let (directory, runtime, provider, _) =
        setup(vec![vec![finish("error")]], RuntimeConfig::default());
    let hooks = gated_hooks();
    let runtime = Arc::new(runtime.with_hooks(hooks.clone()));
    let thread = echo_thread(&runtime).await;
    let failing = runtime
        .start_turn(thread.id, turn_request("fail"))
        .await
        .unwrap();
    held_as_failed(&runtime, &hooks, &failing).await;
    let send = |request: StartTurnRequest| {
        let runtime = runtime.clone();
        tokio::spawn(async move { runtime.start_turn(thread.id, request).await })
    };
    let first = turn_request("sent first");
    let repeated = first.clone();
    let first = send(first);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let repeated = send(repeated);
    let other = send(turn_request("sent with it"));
    tokio::time::sleep(Duration::from_millis(50)).await;
    // The next turn fails at once as well, and stays in its own hook.
    hooks.failure_gate.as_ref().unwrap().1.notify_one();
    let answer = async |task: tokio::task::JoinHandle<CoreResult<Turn>>| {
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("it does not wait for the turn that started meanwhile")
            .unwrap()
    };
    let next = answer(first).await.unwrap();
    assert_ne!(next.id, failing.id);
    held_as_failed(&runtime, &hooks, &next).await;
    assert_eq!(answer(repeated).await.unwrap().id, next.id);
    let other = answer(other).await;
    assert!(refused_as_busy(&other), "{other:?}");
    hooks.failure_gate.as_ref().unwrap().1.notify_one();
    wait_idle(&runtime, thread.id).await;
    assert!(!provider.requests.lock().unwrap().iter().any(|request| {
        request.messages.iter().any(
            |message| matches!(message, ProviderMessage::Text { content, .. } if content.contains("sent with it")),
        )
    }));
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn reliability_background_fallback_notice_survives_extension_and_completed_resume() {
    let directory =
        std::env::temp_dir().join(format!("haarness-fallback-{}", uuid::Uuid::now_v7()));
    std::fs::create_dir_all(&directory).unwrap();
    let provider = Capturing::default();
    let mut config = RuntimeConfig::default();
    config.custom_agents.push(CustomAgent {
        id: "reviewer".into(),
        mode: Some("subagent".into()),
        model: Some("echo/retired-model".into()),
        ..CustomAgent::default()
    });
    let runtime = AgentRuntime::with_config(
        Arc::new(SqliteStore::in_memory().unwrap()),
        Arc::new(StaticProviderRegistry::new(vec![
            Arc::new(provider) as Arc<dyn ModelProvider>
        ])),
        Arc::new(NativeToolRegistry::new(directory.clone())),
        EventBus::new(2048),
        directory.clone(),
        String::new(),
        config,
    );
    let thread = echo_thread(&runtime).await;
    let args = serde_json::json!({"prompt":"!tool bash {\"command\":\"sleep 0.3\"}","agent":"reviewer","background":true});
    let turn = runtime
        .start_turn(thread.id, turn_request(&format!("!tool task {args}")))
        .await
        .unwrap();
    settled(&runtime, &turn).await;
    let child = runtime.background_tasks(thread.id).await.unwrap()[0].child_thread_id;
    let args = serde_json::json!({"prompt":"include followup","task_id":child});
    let turn = runtime
        .start_turn(thread.id, turn_request(&format!("!tool task {args}")))
        .await
        .unwrap();
    settled(&runtime, &turn).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if runtime
                .background_tasks(thread.id)
                .await
                .unwrap()
                .is_empty()
                && runtime.active_turn(thread.id).await.unwrap().is_none()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let items = runtime.items(thread.id, None).await.unwrap();
    let notices = items.iter().filter(|item| matches!(&item.data, ItemData::ToolResult {name,output,..} if name == "task" && output.contains("Configured model"))).count();
    assert_eq!(
        notices, 2,
        "launch and active continuation each disclose substitution"
    );
    assert!(items.iter().any(|item| matches!(&item.data, ItemData::UserMessage {text,synthetic:true,..} if text.contains("Configured model") && text.contains("state=\"completed\""))));
    // A fresh run with an explicit override must not inherit the prior run's warning.
    let args = serde_json::json!({"prompt":"new pass","task_id":child,"model":"echo/echo-1"});
    let turn = runtime
        .start_turn(thread.id, turn_request(&format!("!tool task {args}")))
        .await
        .unwrap();
    assert_eq!(settled(&runtime, &turn).await.status, TurnStatus::Completed);
    let items = runtime.items(thread.id, None).await.unwrap();
    assert!(items.iter().filter(|item| item.turn_id == Some(turn.id)).any(|item| matches!(&item.data, ItemData::ToolResult {name,output,is_error:false,..} if name == "task" && !output.contains("Configured model"))));
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn reliability_automatic_and_overflow_compaction_emit_hooks_after_commit() {
    for (provider, provider_id, model) in [
        (
            Arc::new(ModelAwareCompaction::default()) as Arc<dyn ModelProvider>,
            "model-aware",
            "small",
        ),
        (
            Arc::new(OverflowOnce::default()) as Arc<dyn ModelProvider>,
            "overflow",
            "overflow-1",
        ),
    ] {
        let hooks = Arc::new(Hooks::default());
        let store = Arc::new(SqliteStore::in_memory().unwrap());
        let runtime = AgentRuntime::new(
            store.clone(),
            Arc::new(StaticProviderRegistry::new(vec![provider])),
            Arc::new(EmptyToolRegistry),
            EventBus::new(128),
        )
        .with_hooks(hooks.clone());
        let thread = runtime
            .create_thread(CreateThreadRequest {
                title: Some("Compaction lifecycle fixture".into()),
                provider: Some(provider_id.into()),
                model: Some(model.into()),
                ..Default::default()
            })
            .await
            .unwrap();
        store
            .append_item(
                thread.id,
                None,
                ItemData::UserMessage {
                    text: "history ".repeat(600),
                    attachments: vec![],
                    queued: false,
                    synthetic: false,
                    command_line: None,
                    hook: None,
                },
            )
            .await
            .unwrap();
        let turn = runtime
            .start_turn(thread.id, turn_request("continue"))
            .await
            .unwrap();
        assert_eq!(settled(&runtime, &turn).await.status, TurnStatus::Completed);
        let count = runtime
            .items(thread.id, None)
            .await
            .unwrap()
            .iter()
            .filter(|item| matches!(item.data, ItemData::Compaction { .. }))
            .count();
        assert_eq!(count, 1);
        assert_eq!(*hooks.compacted.lock().unwrap(), vec!["automatic"]);
    }
}

#[tokio::test]
async fn reliability_fallback_preserves_explicit_models_and_surfaces_configuration_errors() {
    for (configured, explicit, authenticated, expected) in [
        (
            "missing-provider/model",
            None,
            true,
            Err("Provider missing-provider isn't connected"),
        ),
        ("echo/retired-model", None, false, Err("not authenticated")),
        ("bad-alias", None, true, Err("Unknown model alias")),
        (
            "missing-provider/model",
            Some("echo/manual-model"),
            true,
            Ok("manual-model"),
        ),
        // Claude Code agent files name a release without its provider, or a family.
        ("claude-sonnet-5-5", None, true, Ok("claude-sonnet-5-5")),
        ("sonnet", None, true, Ok("claude-sonnet-5-5")),
    ] {
        let mut args = serde_json::json!({"prompt":"child","agent":"reviewer"});
        if let Some(model) = explicit {
            args["model"] = serde_json::json!(model);
        }
        let call = ProviderEvent::ToolCall {
            call_id: "child".into(),
            name: "task".into(),
            arguments: args,
            provider_metadata: Value::Null,
        };
        let mut config = RuntimeConfig::default();
        config.custom_agents.push(CustomAgent {
            id: "reviewer".into(),
            mode: Some("subagent".into()),
            model: Some(configured.into()),
            ..CustomAgent::default()
        });
        let (directory, runtime, provider, _) = setup_authenticated(
            vec![
                vec![call, finish("done")],
                vec![text("finished"), finish("done")],
            ],
            config,
            authenticated,
        );
        let thread = echo_thread(&runtime).await;
        let turn = runtime
            .start_turn(thread.id, turn_request("delegate"))
            .await
            .unwrap();
        assert_eq!(settled(&runtime, &turn).await.status, TurnStatus::Completed);
        let items = runtime.items(thread.id, None).await.unwrap();
        let (output, is_error) = items
            .iter()
            .find_map(|item| match &item.data {
                ItemData::ToolResult {
                    name,
                    output,
                    is_error,
                    ..
                } if name == "task" => Some((output, *is_error)),
                _ => None,
            })
            .unwrap();
        assert!(
            !output.contains("Configured model"),
            "{configured}: {output}"
        );
        assert_eq!(is_error, expected.is_err(), "{configured}: {output}");
        match expected {
            Err(expected) => assert!(output.contains(expected), "{output}"),
            Ok(model) => assert!(
                provider
                    .requests
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|request| request.model == model),
                "{configured} should run on {model}"
            ),
        }
        std::fs::remove_dir_all(directory).unwrap();
    }
}

#[tokio::test]
async fn reliability_recovery_keeps_completed_tool_results_without_replaying_actions() {
    let call = ProviderEvent::ToolCall {
        call_id: "completed-write".into(),
        name: "bash".into(),
        arguments: serde_json::json!({"command":"printf once >> execution-count.txt"}),
        provider_metadata: Value::Null,
    };
    let (directory, runtime, provider, _) = setup(
        vec![
            vec![call, finish("tool_calls")],
            vec![text("partial after tool"), usage(), finish("incomplete")],
            vec![text("final after recovery"), usage(), finish("done")],
        ],
        RuntimeConfig::default(),
    );
    let thread = echo_thread(&runtime).await;
    let turn = runtime
        .start_turn(thread.id, turn_request("perform one action"))
        .await
        .unwrap();
    assert_eq!(settled(&runtime, &turn).await.status, TurnStatus::Completed);
    assert_eq!(
        std::fs::read_to_string(directory.join("execution-count.txt")).unwrap(),
        "once"
    );
    assert!(
        provider.requests.lock().unwrap()[2]
            .messages
            .iter()
            .any(|message| matches!(message,
        ProviderMessage::ToolResult {call_id,is_error:false,..} if call_id == "completed-write"))
    );
    let items = runtime.items(thread.id, None).await.unwrap();
    assert_eq!(
        items
            .iter()
            .filter(|item| matches!(&item.data, ItemData::ToolCall {name,..} if name == "bash"))
            .count(),
        1
    );
    std::fs::remove_dir_all(directory).unwrap();
}

fn call(id: &str, name: &str, arguments: Value) -> ProviderEvent {
    ProviderEvent::ToolCall {
        call_id: id.into(),
        name: name.into(),
        arguments,
        provider_metadata: Value::Null,
    }
}

fn read_notes(id: &str) -> ProviderEvent {
    call(id, "read", serde_json::json!({"path":"notes.txt"}))
}

#[tokio::test]
async fn reliability_rate_limits_spread_over_tool_rounds_each_get_their_own_retries() {
    // A provider that turns the request away before every round, five times
    // in one turn: more than the four retries one round may spend.
    let refused = || cut("HTTP 429 Too Many Requests: Please retry in 0s.");
    let mut rounds = Vec::new();
    for round in 0..4 {
        rounds.push(vec![refused()]);
        rounds.push(vec![
            Ok(read_notes(&format!("read-{round}"))),
            Ok(finish("tool_use")),
        ]);
    }
    rounds.push(vec![refused()]);
    rounds.push(vec![Ok(text("all rounds done")), Ok(finish("stop"))]);
    let (directory, runtime, provider, hooks) =
        setup_streams(rounds, RuntimeConfig::default(), true);
    std::fs::write(directory.join("notes.txt"), "notes").unwrap();
    let thread = echo_thread(&runtime).await;
    let turn = runtime
        .start_turn(thread.id, turn_request("many rounds"))
        .await
        .unwrap();
    let finished = settled(&runtime, &turn).await;
    assert_eq!(
        finished.status,
        TurnStatus::Completed,
        "{:?}",
        finished.error
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 10);
    assert!(runtime.items(thread.id, None).await.unwrap().iter().any(
        |item| matches!(&item.data, ItemData::AssistantMessage {text, .. } if text == "all rounds done")
    ));
    assert!(hooks.failures.lock().unwrap().is_empty());
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn reliability_cuts_spread_over_tool_rounds_each_get_their_own_recoveries() {
    // Each round is cut once after it began, four times in one turn: more
    // than the three recoveries one round may spend.
    let mut rounds = Vec::new();
    for round in 0..3 {
        rounds.push(vec![Ok(text(&format!("part {round}"))), cut(CUTS[0])]);
        rounds.push(vec![
            Ok(read_notes(&format!("read-{round}"))),
            Ok(finish("tool_use")),
        ]);
    }
    rounds.push(vec![Ok(text("part 3")), cut(CUTS[0])]);
    rounds.push(vec![Ok(text("all rounds done")), Ok(finish("stop"))]);
    let (directory, runtime, provider, hooks) =
        setup_streams(rounds, RuntimeConfig::default(), true);
    std::fs::write(directory.join("notes.txt"), "notes").unwrap();
    let thread = echo_thread(&runtime).await;
    let turn = runtime
        .start_turn(thread.id, turn_request("many rounds"))
        .await
        .unwrap();
    let finished = settled(&runtime, &turn).await;
    assert_eq!(
        finished.status,
        TurnStatus::Completed,
        "{:?}",
        finished.error
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 8);
    assert!(hooks.failures.lock().unwrap().is_empty());
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn reliability_a_turn_ends_once_its_rounds_together_spent_four_rounds_of_recoveries() {
    // A cut in each of fourteen rounds: every round is within its own three
    // recoveries, but the turn has twelve in all, and the one its first
    // eight finished responses gave back.
    let mut rounds = Vec::new();
    for round in 0..13 {
        rounds.push(vec![Ok(text(&format!("part {round}"))), cut(CUTS[0])]);
        rounds.push(vec![
            Ok(read_notes(&format!("read-{round}"))),
            Ok(finish("tool_use")),
        ]);
    }
    rounds.push(vec![Ok(text("part 13")), cut(CUTS[0])]);
    rounds.push(vec![Ok(text("never asked")), Ok(finish("stop"))]);
    let (directory, runtime, provider, hooks) =
        setup_streams(rounds, RuntimeConfig::default(), true);
    std::fs::write(directory.join("notes.txt"), "notes").unwrap();
    let thread = echo_thread(&runtime).await;
    let turn = runtime
        .start_turn(thread.id, turn_request("many rounds"))
        .await
        .unwrap();
    let finished = settled(&runtime, &turn).await;
    assert_eq!(finished.status, TurnStatus::Failed);
    // The same words as when one round's recoveries run out.
    assert_eq!(
        finished.error.as_deref(),
        Some(
            "The connection to Echo kept breaking off mid-answer. Check the network connection, then send a message to continue."
        )
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 27);
    assert_eq!(hooks.failures.lock().unwrap().len(), 1);
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn reliability_an_empty_reply_after_a_failed_tool_is_asked_to_explain_it_once() {
    // The read fails (no such file), then the model's reply is empty.
    let (directory, runtime, provider, hooks) = setup_streams(
        vec![
            vec![Ok(read_notes("missing")), Ok(finish("tool_use"))],
            vec![Ok(usage()), Ok(finish("stop"))],
            vec![
                Ok(text("The file is not there.")),
                Ok(usage()),
                Ok(finish("stop")),
            ],
        ],
        RuntimeConfig::default(),
        true,
    );
    let thread = echo_thread(&runtime).await;
    let turn = runtime
        .start_turn(thread.id, turn_request("read the notes"))
        .await
        .unwrap();
    let finished = settled(&runtime, &turn).await;
    assert_eq!(
        finished.status,
        TurnStatus::Completed,
        "{:?}",
        finished.error
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 3);
    {
        let requests = provider.requests.lock().unwrap();
        // Asked to explain the failure, not to continue a partial answer.
        assert!(explain_note(&requests[2]) && !recovery_note(&requests[2]));
        assert!(!explain_note(&requests[1]));
    }
    let items = runtime.items(thread.id, None).await.unwrap();
    assert!(items.iter().any(|item| matches!(&item.data,
        ItemData::ToolResult {call_id,is_error:true,..} if call_id == "missing")));
    assert!(items.iter().any(|item| matches!(&item.data,
        ItemData::AssistantMessage {text, .. } if text == "The file is not there.")));
    assert!(hooks.failures.lock().unwrap().is_empty());
    std::fs::remove_dir_all(directory).unwrap();

    // Once a turn: a second empty reply ends it.
    let (directory, runtime, provider, _) = setup_streams(
        vec![
            vec![Ok(read_notes("missing")), Ok(finish("tool_use"))],
            vec![Ok(finish("stop"))],
            vec![Ok(finish("stop"))],
            vec![Ok(text("never asked")), Ok(finish("stop"))],
        ],
        RuntimeConfig::default(),
        true,
    );
    let thread = echo_thread(&runtime).await;
    let turn = runtime
        .start_turn(thread.id, turn_request("read the notes"))
        .await
        .unwrap();
    assert_eq!(settled(&runtime, &turn).await.status, TurnStatus::Completed);
    assert_eq!(provider.calls.load(Ordering::SeqCst), 3);
    std::fs::remove_dir_all(directory).unwrap();

    // After a tool that worked, and at the output limit, an empty reply
    // ends the turn as before.
    for (present, last) in [(true, "stop"), (false, "max_tokens")] {
        let (directory, runtime, provider, _) = setup_streams(
            vec![
                vec![Ok(read_notes("notes")), Ok(finish("tool_use"))],
                vec![Ok(finish(last))],
                vec![Ok(text("never asked")), Ok(finish("stop"))],
            ],
            RuntimeConfig::default(),
            true,
        );
        if present {
            std::fs::write(directory.join("notes.txt"), "notes").unwrap();
        }
        let thread = echo_thread(&runtime).await;
        let turn = runtime
            .start_turn(thread.id, turn_request("read the notes"))
            .await
            .unwrap();
        assert_eq!(settled(&runtime, &turn).await.status, TurnStatus::Completed);
        assert_eq!(provider.calls.load(Ordering::SeqCst), 2, "{last}");
        std::fs::remove_dir_all(directory).unwrap();
    }
}

#[tokio::test]
async fn reliability_a_retry_still_asks_the_model_to_explain_the_failure() {
    // The read fails, the reply is empty, and the request to explain meets
    // an overloaded provider: the request sent again still asks.
    let (directory, runtime, provider, hooks) = setup_streams(
        vec![
            vec![Ok(read_notes("missing")), Ok(finish("tool_use"))],
            vec![Ok(usage()), Ok(finish("stop"))],
            vec![cut("HTTP 529: overloaded")],
            vec![
                Ok(text("The file is not there.")),
                Ok(usage()),
                Ok(finish("stop")),
            ],
        ],
        RuntimeConfig::default(),
        true,
    );
    let thread = echo_thread(&runtime).await;
    let turn = runtime
        .start_turn(thread.id, turn_request("read the notes"))
        .await
        .unwrap();
    let finished = settled(&runtime, &turn).await;
    assert_eq!(
        finished.status,
        TurnStatus::Completed,
        "{:?}",
        finished.error
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 4);
    {
        let requests = provider.requests.lock().unwrap();
        assert!(!explain_note(&requests[1]));
        assert!(explain_note(&requests[2]) && explain_note(&requests[3]));
        assert_eq!(
            serde_json::to_value(&requests[2].messages).unwrap(),
            serde_json::to_value(&requests[3].messages).unwrap()
        );
    }
    assert!(
        runtime
            .items(thread.id, None)
            .await
            .unwrap()
            .iter()
            .any(|item| matches!(&item.data,
                ItemData::AssistantMessage {text, .. } if text == "The file is not there."))
    );
    assert!(hooks.failures.lock().unwrap().is_empty());
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn reliability_a_cut_before_any_reply_still_asks_the_model_to_explain_the_failure() {
    // The request to explain is cut off after the provider sent only its
    // usage, as Anthropic's message_start carries it: the request sent
    // again still asks, and the model's answer ends the turn.
    let (directory, runtime, provider, hooks) = setup_streams(
        vec![
            vec![Ok(read_notes("missing")), Ok(finish("tool_use"))],
            vec![Ok(usage()), Ok(finish("stop"))],
            vec![Ok(usage())],
            vec![
                Ok(text("The file is not there.")),
                Ok(usage()),
                Ok(finish("stop")),
            ],
        ],
        RuntimeConfig::default(),
        true,
    );
    let thread = echo_thread(&runtime).await;
    let turn = runtime
        .start_turn(thread.id, turn_request("read the notes"))
        .await
        .unwrap();
    let finished = settled(&runtime, &turn).await;
    assert_eq!(
        finished.status,
        TurnStatus::Completed,
        "{:?}",
        finished.error
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 4);
    {
        let requests = provider.requests.lock().unwrap();
        let notes = requests.iter().map(explain_note).collect::<Vec<_>>();
        assert_eq!(notes, [false, false, true, true]);
        // Nothing arrived to continue from: the same request again.
        assert!(!recovery_note(&requests[3]));
        assert_eq!(
            serde_json::to_value(&requests[2].messages).unwrap(),
            serde_json::to_value(&requests[3].messages).unwrap()
        );
    }
    assert!(
        runtime
            .items(thread.id, None)
            .await
            .unwrap()
            .iter()
            .any(|item| matches!(&item.data,
                ItemData::AssistantMessage {text, .. } if text == "The file is not there."))
    );
    assert!(hooks.failures.lock().unwrap().is_empty());
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn reliability_a_cut_after_only_reasoning_or_blank_text_still_asks_the_model_to_explain() {
    // The reply to the request to explain begins with reasoning, as a
    // thinking model's does, or with a bare line break, and is cut off
    // there: nothing the person can read arrived, so the recovery request
    // still asks, and the model's answer ends the turn.
    for first in [
        ProviderEvent::ReasoningDelta("The read failed because".into()),
        text("\n"),
    ] {
        let label = format!("{first:?}");
        let (directory, runtime, provider, hooks) = setup_streams(
            vec![
                vec![Ok(read_notes("missing")), Ok(finish("tool_use"))],
                vec![Ok(usage()), Ok(finish("stop"))],
                vec![Ok(usage()), Ok(first), cut(CUTS[0])],
                vec![
                    Ok(text("The file is not there.")),
                    Ok(usage()),
                    Ok(finish("stop")),
                ],
            ],
            RuntimeConfig::default(),
            true,
        );
        let thread = echo_thread(&runtime).await;
        let turn = runtime
            .start_turn(thread.id, turn_request("read the notes"))
            .await
            .unwrap();
        let finished = settled(&runtime, &turn).await;
        assert_eq!(
            finished.status,
            TurnStatus::Completed,
            "{label}: {:?}",
            finished.error
        );
        assert_eq!(provider.calls.load(Ordering::SeqCst), 4, "{label}");
        {
            let requests = provider.requests.lock().unwrap();
            let notes = requests.iter().map(explain_note).collect::<Vec<_>>();
            assert_eq!(notes, [false, false, true, true], "{label}");
            // The partial reply is continued from, and the request to
            // explain still comes last.
            assert!(recovery_note(&requests[3]), "{label}");
            assert!(
                matches!(requests[3].messages.last(),
                Some(ProviderMessage::Text {role,content}) if role == "user"
                    && content.starts_with("Your last reply was empty")),
                "{label}"
            );
        }
        let items = runtime.items(thread.id, None).await.unwrap();
        let said = items
            .iter()
            .filter_map(|item| match &item.data {
                ItemData::AssistantMessage { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(said.last(), Some(&"The file is not there."), "{label}");
        assert!(hooks.failures.lock().unwrap().is_empty(), "{label}");
        std::fs::remove_dir_all(directory).unwrap();
    }
}

#[tokio::test]
async fn reliability_words_sent_during_a_retry_wait_go_without_the_request_to_explain() {
    // The request to explain meets an overloaded provider, and the person
    // writes while the turn waits to try again: the request sent next ends
    // with their words, not with the request to explain.
    let (directory, runtime, provider, _) = setup_streams(
        vec![
            vec![Ok(read_notes("missing")), Ok(finish("tool_use"))],
            vec![Ok(usage()), Ok(finish("stop"))],
            vec![cut("HTTP 529: overloaded")],
            vec![Ok(text("Using pnpm.")), Ok(usage()), Ok(finish("stop"))],
        ],
        RuntimeConfig::default(),
        true,
    );
    let thread = echo_thread(&runtime).await;
    let turn = runtime
        .start_turn(thread.id, turn_request("read the notes"))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while provider.calls.load(Ordering::SeqCst) < 3 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the request to explain was never sent");
    let words = "Never mind the notes, use pnpm";
    let queued = runtime
        .queue_input(
            thread.id,
            haarness_protocol::QueueInputRequest {
                preview: None,
                reasoning_effort: None,
                delivery: haarness_protocol::InputDelivery::Steer,
                request_id: haarness_protocol::RequestId::new(),
                text: words.into(),
                attachments: Vec::new(),
                resources: Vec::new(),
                synthetic: false,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(queued.queued, "the words join the waiting turn");
    let finished = settled(&runtime, &turn).await;
    assert_eq!(
        finished.status,
        TurnStatus::Completed,
        "{:?}",
        finished.error
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 4);
    {
        let requests = provider.requests.lock().unwrap();
        assert!(explain_note(&requests[2]));
        assert!(!explain_note(&requests[3]), "{:?}", requests[3].messages);
        assert!(matches!(requests[3].messages.last(),
            Some(ProviderMessage::Text {role,content}) if role == "user" && content.contains(words)));
    }
    std::fs::remove_dir_all(directory).unwrap();
}

fn explain_note(request: &ProviderRequest) -> bool {
    request.messages.iter().any(|message| matches!(message, ProviderMessage::Text {role,content} if role == "user" && content.starts_with("Your last reply was empty")))
}

#[tokio::test]
async fn reliability_an_empty_reply_after_a_person_rejected_the_call_ends_the_turn() {
    let mut config = RuntimeConfig {
        approval_mode: haarness_protocol::ApprovalMode::Review,
        ..RuntimeConfig::default()
    };
    config.base_rules.push(haarness_core::PermissionRule {
        pattern: "write:*".into(),
        decision: haarness_core::PermissionDecision::Ask,
    });
    let (directory, runtime, provider, _) = setup_streams(
        vec![
            vec![
                Ok(call(
                    "asked",
                    "write",
                    serde_json::json!({"path":"rejected.txt","content":"no"}),
                )),
                Ok(finish("tool_use")),
            ],
            vec![Ok(finish("stop"))],
            vec![Ok(text("never asked")), Ok(finish("stop"))],
        ],
        config,
        true,
    );
    let thread = echo_thread(&runtime).await;
    let turn = runtime
        .start_turn(thread.id, turn_request("write it"))
        .await
        .unwrap();
    let permission = wait_permission(&runtime, thread.id).await;
    runtime
        .reply_permission(
            &permission,
            haarness_protocol::PermissionReply {
                decision: haarness_protocol::PermissionReplyDecision::Reject,
                feedback: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(settled(&runtime, &turn).await.status, TurnStatus::Completed);
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    assert!(!directory.join("rejected.txt").exists());
    std::fs::remove_dir_all(directory).unwrap();
}

/// Hooks whose `PreToolUse` blocks every call.
struct BlockingHooks;
#[async_trait]
impl HookPort for BlockingHooks {
    async fn pre_tool_use(&self, _: &HookCall, _: &str, _: &Value) -> HookDecision {
        HookDecision {
            block: Some("not on this branch".into()),
            ..HookDecision::default()
        }
    }
    async fn post_tool_use(
        &self,
        _: &HookCall,
        _: &str,
        _: &Value,
        _: &str,
        _: bool,
    ) -> HookDecision {
        HookDecision::default()
    }
    async fn user_prompt_submit(&self, _: &HookCall, _: &str) -> HookDecision {
        HookDecision::default()
    }
    async fn permission_request(
        &self,
        _: &HookCall,
        _: &str,
        _: &[String],
        _: Option<&[String]>,
        _: &Value,
    ) -> HookDecision {
        HookDecision::default()
    }
}

#[tokio::test]
async fn reliability_an_empty_reply_after_a_hook_blocked_the_call_ends_the_turn() {
    let directory =
        std::env::temp_dir().join(format!("haarness-reliability-{}", uuid::Uuid::now_v7()));
    std::fs::create_dir_all(&directory).unwrap();
    let provider = Arc::new(Script {
        authenticated: true,
        rounds: vec![
            vec![Ok(read_notes("blocked")), Ok(finish("tool_use"))],
            vec![Ok(finish("stop"))],
            vec![Ok(text("never asked")), Ok(finish("stop"))],
        ],
        calls: AtomicUsize::new(0),
        requests: Mutex::new(vec![]),
    });
    let runtime = AgentRuntime::with_config(
        Arc::new(SqliteStore::in_memory().unwrap()),
        Arc::new(StaticProviderRegistry::new(vec![
            provider.clone() as Arc<dyn ModelProvider>
        ])),
        Arc::new(NativeToolRegistry::new(directory.clone())),
        EventBus::new(128),
        directory.clone(),
        String::new(),
        RuntimeConfig::default(),
    )
    .with_hooks(Arc::new(BlockingHooks));
    let thread = echo_thread(&runtime).await;
    let turn = runtime
        .start_turn(thread.id, turn_request("read the notes"))
        .await
        .unwrap();
    assert_eq!(settled(&runtime, &turn).await.status, TurnStatus::Completed);
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    assert!(runtime.items(thread.id, None).await.unwrap().iter().any(|item| matches!(&item.data,
        ItemData::ToolResult {call_id,is_error:true,output,..} if call_id == "blocked" && output.contains("not on this branch"))));
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn reliability_the_step_limit_round_keeps_the_tools_and_closes_a_call_unrun() {
    let config = RuntimeConfig {
        max_rounds: Some(1),
        ..RuntimeConfig::default()
    };
    let (directory, runtime, provider, hooks) = setup_streams(
        vec![
            vec![Ok(read_notes("first")), Ok(finish("tool_use"))],
            // At the limit, the model sums up and calls a tool anyway.
            vec![
                Ok(text("Here is where things stand.")),
                Ok(call(
                    "past-limit",
                    "write",
                    serde_json::json!({"path":"must-not-exist","content":"bad"}),
                )),
                Ok(finish("tool_use")),
            ],
            vec![Ok(text("never asked")), Ok(finish("stop"))],
        ],
        config,
        true,
    );
    std::fs::write(directory.join("notes.txt"), "notes").unwrap();
    let thread = echo_thread(&runtime).await;
    let turn = runtime
        .start_turn(thread.id, turn_request("work until the limit"))
        .await
        .unwrap();
    let finished = settled(&runtime, &turn).await;
    assert_eq!(
        finished.status,
        TurnStatus::Completed,
        "{:?}",
        finished.error
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    assert!(!directory.join("must-not-exist").exists());
    {
        let requests = provider.requests.lock().unwrap();
        // The prompt prefix the turn's earlier rounds cached stays as it was.
        assert!(!requests[1].tools.is_empty());
        assert_eq!(
            serde_json::to_value(&requests[0].tools).unwrap(),
            serde_json::to_value(&requests[1].tools).unwrap()
        );
        assert_eq!(requests[0].system, requests[1].system);
        assert!(requests[1].messages.iter().any(|message| matches!(message,
            ProviderMessage::Text {role,content}
                if role == "user" && content.starts_with("The configured maximum number of tool steps"))));
    }
    let items = runtime.items(thread.id, None).await.unwrap();
    assert!(items.iter().any(|item| matches!(&item.data,
        ItemData::AssistantMessage {text, .. } if text == "Here is where things stand.")));
    // Marked as never run, so nothing reads it back as the call's outcome.
    assert!(items.iter().any(|item| matches!(&item.data,
        ItemData::ToolResult {call_id,is_error:true,metadata,..}
            if call_id == "past-limit" && metadata["notRun"] == true)));
    assert!(
        !items
            .iter()
            .any(|item| matches!(item.data, ItemData::Error { .. }))
    );
    assert!(hooks.failures.lock().unwrap().is_empty());
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn reliability_tool_calls_alone_at_the_step_limit_are_asked_once_more_for_a_summary() {
    let past_limit = |id: &str| {
        Ok(call(
            id,
            "write",
            serde_json::json!({"path":"must-not-exist","content":"bad"}),
        ))
    };
    // The model sums up when asked again; or calls tools again, and the
    // turn ends there.
    for summarises in [true, false] {
        let last = if summarises {
            vec![Ok(text("Here is the summary.")), Ok(finish("stop"))]
        } else {
            vec![past_limit("again"), Ok(finish("tool_use"))]
        };
        let (directory, runtime, provider, hooks) = setup_streams(
            vec![
                vec![Ok(read_notes("first")), Ok(finish("tool_use"))],
                vec![past_limit("only-calls"), Ok(finish("tool_use"))],
                last,
                vec![Ok(text("never asked")), Ok(finish("stop"))],
            ],
            RuntimeConfig {
                max_rounds: Some(1),
                ..RuntimeConfig::default()
            },
            true,
        );
        std::fs::write(directory.join("notes.txt"), "notes").unwrap();
        let thread = echo_thread(&runtime).await;
        let turn = runtime
            .start_turn(thread.id, turn_request("work until the limit"))
            .await
            .unwrap();
        let finished = settled(&runtime, &turn).await;
        assert_eq!(
            finished.status,
            TurnStatus::Completed,
            "{:?}",
            finished.error
        );
        assert_eq!(provider.calls.load(Ordering::SeqCst), 3, "{summarises}");
        assert!(!directory.join("must-not-exist").exists());
        {
            let requests = provider.requests.lock().unwrap();
            // The asking again is a limit request too: the closed call, then
            // the notice, with the tools as before.
            let again = &requests[2];
            assert!(
                again.messages.iter().any(|message| matches!(message,
                ProviderMessage::ToolResult {call_id,is_error:true,..} if call_id == "only-calls"))
            );
            assert!(
                matches!(again.messages.last(), Some(ProviderMessage::Text {role,content})
                if role == "user" && content.starts_with("The configured maximum number of tool steps"))
            );
            assert_eq!(
                serde_json::to_value(&again.tools).unwrap(),
                serde_json::to_value(&requests[0].tools).unwrap()
            );
        }
        let items = runtime.items(thread.id, None).await.unwrap();
        assert!(items.iter().any(|item| matches!(&item.data,
            ItemData::ToolResult {call_id,metadata,..}
                if call_id == "only-calls" && metadata["notRun"] == true)));
        assert_eq!(
            items.iter().any(|item| matches!(&item.data,
                ItemData::AssistantMessage {text, .. } if text == "Here is the summary.")),
            summarises
        );
        assert!(
            !items
                .iter()
                .any(|item| matches!(item.data, ItemData::Error { .. }))
        );
        assert!(hooks.failures.lock().unwrap().is_empty());
        std::fs::remove_dir_all(directory).unwrap();
    }
}

#[tokio::test]
async fn reliability_an_explained_failure_still_leaves_the_step_limit_its_summary() {
    // A failed read and an empty reply use the one request to explain; the
    // step limit later still asks once more for the summary.
    let (directory, runtime, provider, _) = setup_streams(
        vec![
            vec![Ok(read_notes("missing")), Ok(finish("tool_use"))],
            vec![Ok(finish("stop"))],
            vec![Ok(read_notes("explained")), Ok(finish("tool_use"))],
            vec![
                Ok(call(
                    "only-calls",
                    "write",
                    serde_json::json!({"path":"must-not-exist","content":"bad"}),
                )),
                Ok(finish("tool_use")),
            ],
            vec![Ok(text("Here is the summary.")), Ok(finish("stop"))],
            vec![Ok(text("never asked")), Ok(finish("stop"))],
        ],
        RuntimeConfig {
            max_rounds: Some(2),
            ..RuntimeConfig::default()
        },
        true,
    );
    let thread = echo_thread(&runtime).await;
    let turn = runtime
        .start_turn(thread.id, turn_request("read, then sum up"))
        .await
        .unwrap();
    let finished = settled(&runtime, &turn).await;
    assert_eq!(
        finished.status,
        TurnStatus::Completed,
        "{:?}",
        finished.error
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 5);
    assert!(!directory.join("must-not-exist").exists());
    assert!(
        runtime
            .items(thread.id, None)
            .await
            .unwrap()
            .iter()
            .any(|item| matches!(&item.data,
        ItemData::AssistantMessage {text, .. } if text == "Here is the summary."))
    );
    std::fs::remove_dir_all(directory).unwrap();
}

/// Groq checks the model's tool calls itself and refuses a reply whose call
/// does not match its tool, with a 400 before anything streams.
const REFUSED_CALL: &str = "HTTP 400 Bad Request: [tool_use_failed] Tool call validation failed: tool call validation failed: parameters for tool apply_patch did not match schema: errors: [missing properties: 'input', additionalProperties 'patch' not allowed]";

fn correction_note(request: &ProviderRequest) -> bool {
    request.messages.iter().any(|message| matches!(message, ProviderMessage::Text {role, content} if role == "user" && content.contains("did not match the tool's definition") && content.contains("missing properties: 'input'")))
}

#[tokio::test]
async fn reliability_a_tool_call_the_provider_refused_is_corrected_by_the_model() {
    let (directory, runtime, provider, hooks) = setup_streams(
        vec![
            vec![cut(REFUSED_CALL)],
            vec![Ok(text("corrected")), Ok(finish("stop"))],
        ],
        RuntimeConfig::default(),
        true,
    );
    let thread = echo_thread(&runtime).await;
    let turn = runtime
        .start_turn(thread.id, turn_request("patch it"))
        .await
        .unwrap();
    let finished = settled(&runtime, &turn).await;
    assert_eq!(
        finished.status,
        TurnStatus::Completed,
        "{:?}",
        finished.error
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    {
        let requests = provider.requests.lock().unwrap();
        assert!(!correction_note(&requests[0]));
        assert!(correction_note(&requests[1]), "{:?}", requests[1].messages);
    }
    assert!(hooks.failures.lock().unwrap().is_empty());
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn reliability_tool_calls_the_provider_keeps_refusing_end_the_turn_in_plain_words() {
    let (directory, runtime, provider, _hooks) = setup_streams(
        vec![vec![cut(REFUSED_CALL)]],
        RuntimeConfig::default(),
        true,
    );
    let thread = echo_thread(&runtime).await;
    let turn = runtime
        .start_turn(thread.id, turn_request("patch it"))
        .await
        .unwrap();
    assert_eq!(settled(&runtime, &turn).await.status, TurnStatus::Failed);
    // Asked twice to correct it, then the turn ends.
    assert_eq!(provider.calls.load(Ordering::SeqCst), 3);
    let items = runtime.items(thread.id, None).await.unwrap();
    let error = items
        .iter()
        .find_map(|item| match &item.data {
            ItemData::Error { message, .. } => Some(message.clone()),
            _ => None,
        })
        .unwrap();
    assert!(
        error
            .contains("refused the model's tool calls, which did not match the tools' definitions")
            && !error.contains("HTTP 400"),
        "{error}"
    );
    std::fs::remove_dir_all(directory).unwrap();
}

/// Groq streams the model's reasoning first, then refuses the reply in the
/// stream: the reasoning stays and the model is asked again.
#[tokio::test]
async fn reliability_a_tool_call_refused_after_the_reasoning_streamed_is_corrected() {
    let refused = "Tool call validation failed: tool call validation failed: parameters for tool apply_patch did not match schema: errors: [missing properties: 'input', additionalProperties 'patch' not allowed]";
    let (directory, runtime, provider, hooks) = setup_streams(
        vec![
            vec![
                Ok(ProviderEvent::ReasoningDelta("Patch the file.".into())),
                cut(refused),
            ],
            vec![Ok(text("corrected")), Ok(finish("stop"))],
        ],
        RuntimeConfig::default(),
        true,
    );
    let thread = echo_thread(&runtime).await;
    let turn = runtime
        .start_turn(thread.id, turn_request("patch it"))
        .await
        .unwrap();
    let finished = settled(&runtime, &turn).await;
    assert_eq!(
        finished.status,
        TurnStatus::Completed,
        "{:?}",
        finished.error
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    assert!(correction_note(&provider.requests.lock().unwrap()[1]));
    let items = runtime.items(thread.id, None).await.unwrap();
    assert!(items.iter().any(
        |item| matches!(&item.data, ItemData::Reasoning { text, .. } if text == "Patch the file.")
    ));
    assert!(hooks.failures.lock().unwrap().is_empty());
    std::fs::remove_dir_all(directory).unwrap();
}

/// Groq's free tier allows 8,000 tokens a minute for most models, and
/// refuses a request with more at once (a 413, no wait helps). Haarness's
/// request with every tool was over it after a few rounds.
const OVER_THE_MINUTE: &str = "HTTP 413 Payload Too Large: Request too large for model `echo-1` in organization `org_1` service tier `on_demand` on tokens per minute (TPM): Limit 8000, Requested 8421, please reduce your message size and try again. Need more tokens? Upgrade to Dev Tier today at https://console.groq.com/settings/billing";

fn tool_names(request: &ProviderRequest) -> Vec<String> {
    let mut names: Vec<_> = request.tools.iter().map(|tool| tool.name.clone()).collect();
    names.sort();
    names
}

#[tokio::test]
async fn reliability_a_request_over_the_accounts_tokens_a_minute_goes_again_with_the_projects_tools()
 {
    let (directory, runtime, provider, hooks) = setup_streams(
        vec![
            vec![cut(OVER_THE_MINUTE)],
            vec![Ok(text("fixed")), Ok(finish("stop"))],
        ],
        RuntimeConfig::default(),
        true,
    );
    let thread = echo_thread(&runtime).await;
    let turn = runtime
        .start_turn(thread.id, turn_request("fix the failing test"))
        .await
        .unwrap();
    let finished = settled(&runtime, &turn).await;
    assert_eq!(
        finished.status,
        TurnStatus::Completed,
        "{:?}",
        finished.error
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    let size = |request: &ProviderRequest| serde_json::to_vec(&request.tools).unwrap().len();
    {
        let requests = provider.requests.lock().unwrap();
        let every = tool_names(&requests[0]);
        for name in ["task", "todowrite", "question", "webfetch", "bash_output"] {
            assert!(every.contains(&name.to_owned()), "{name} in {every:?}");
        }
        // Sent again at once with the tools that read, search, change and
        // run the project, and the loader that finds the others.
        let lean = tool_names(&requests[1]);
        assert_eq!(
            lean,
            [
                "bash",
                "edit",
                "glob",
                "grep",
                "list",
                "load_tool",
                "read",
                "write"
            ],
            "{lean:?}"
        );
        assert!(
            size(&requests[1]) * 2 < size(&requests[0]),
            "{} of {} bytes",
            size(&requests[1]),
            size(&requests[0])
        );
        // The chat itself is sent whole.
        assert_eq!(requests[0].messages, requests[1].messages);
        assert!(requests[1].system.contains(haarness_core::LOAD_TOOL_NAME));
    }
    // Another chat with the same model starts within the account's ceiling.
    let second = echo_thread(&runtime).await;
    let turn = runtime
        .start_turn(second.id, turn_request("and this one"))
        .await
        .unwrap();
    assert_eq!(settled(&runtime, &turn).await.status, TurnStatus::Completed);
    assert_eq!(provider.calls.load(Ordering::SeqCst), 3);
    assert_eq!(
        tool_names(&provider.requests.lock().unwrap()[2]),
        [
            "bash",
            "edit",
            "glob",
            "grep",
            "list",
            "load_tool",
            "read",
            "write"
        ]
    );
    assert!(hooks.failures.lock().unwrap().is_empty());
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn reliability_a_request_still_over_the_accounts_tokens_a_minute_fails_once_in_plain_words() {
    let (directory, runtime, provider, _hooks) = setup_streams(
        vec![vec![cut(OVER_THE_MINUTE)]],
        RuntimeConfig::default(),
        true,
    );
    let thread = echo_thread(&runtime).await;
    let turn = runtime
        .start_turn(thread.id, turn_request("fix the failing test"))
        .await
        .unwrap();
    assert_eq!(settled(&runtime, &turn).await.status, TurnStatus::Failed);
    // Once as it was, once within the ceiling: no wait, no third request.
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    let items = runtime.items(thread.id, None).await.unwrap();
    let error = items
        .iter()
        .find_map(|item| match &item.data {
            ItemData::Error { message, .. } => Some(message.clone()),
            _ => None,
        })
        .unwrap();
    assert!(
        error.contains("allows this account 8,000 tokens a minute, and this request needs 8,421")
            && !error.contains("org_1"),
        "{error}"
    );
    std::fs::remove_dir_all(directory).unwrap();
}

/// Groq also counts the reply it expects against a model's output tokens a
/// minute (1,000 for Qwen on the free tier), and says to ask for less.
#[tokio::test]
async fn reliability_a_reply_over_the_accounts_output_a_minute_is_asked_for_within_it() {
    let refused = "HTTP 429 Too Many Requests: Request too large for model `echo-1` in organization `org_1` service tier `on_demand` on output tokens per minute (OTPM): Limit 1000, Requested 1404. The request's expected output tokens exceed the enforced limit; reduce max_tokens (or the request's expected output) and try again. Need more tokens? Upgrade to Dev Tier today at https://console.groq.com/settings/billing";
    let (directory, runtime, provider, _hooks) = setup_streams(
        vec![
            vec![cut(refused)],
            vec![Ok(text("fixed")), Ok(finish("stop"))],
        ],
        RuntimeConfig::default(),
        true,
    );
    let thread = echo_thread(&runtime).await;
    let turn = runtime
        .start_turn(thread.id, turn_request("fix the failing test"))
        .await
        .unwrap();
    let finished = settled(&runtime, &turn).await;
    assert_eq!(
        finished.status,
        TurnStatus::Completed,
        "{:?}",
        finished.error
    );
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].parameters.max_output_tokens, None);
    assert_eq!(requests[1].parameters.max_output_tokens, Some(1_000));
    // Only the reply was too long: the tools stay.
    assert_eq!(tool_names(&requests[0]), tool_names(&requests[1]));
    drop(requests);
    std::fs::remove_dir_all(directory).unwrap();
}

/// Groq's rate limit that asks for a wait names the same tokens a minute: the
/// request after the wait is the smaller one, so more fit in each minute.
#[tokio::test]
async fn reliability_a_wait_for_the_accounts_tokens_a_minute_is_followed_by_the_smaller_request() {
    let wait = "HTTP 429 Too Many Requests: [rate_limit_exceeded] Rate limit reached for model `echo-1` in organization `org_1` service tier `on_demand` on tokens per minute (TPM): Limit 8000, Used 5410, Requested 5380. Please try again in 0.05s. Need more tokens? Upgrade to Dev Tier today at https://console.groq.com/settings/billing";
    let (directory, runtime, provider, _hooks) = setup_streams(
        vec![vec![cut(wait)], vec![Ok(text("fixed")), Ok(finish("stop"))]],
        RuntimeConfig::default(),
        true,
    );
    let thread = echo_thread(&runtime).await;
    let turn = runtime
        .start_turn(thread.id, turn_request("fix the failing test"))
        .await
        .unwrap();
    let finished = settled(&runtime, &turn).await;
    assert_eq!(
        finished.status,
        TurnStatus::Completed,
        "{:?}",
        finished.error
    );
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(tool_names(&requests[0]).contains(&"task".to_owned()));
    assert_eq!(
        tool_names(&requests[1]),
        [
            "bash",
            "edit",
            "glob",
            "grep",
            "list",
            "load_tool",
            "read",
            "write"
        ]
    );
    drop(requests);
    std::fs::remove_dir_all(directory).unwrap();
}

/// What the Ollama provider says when Ollama ended a reply over a tool call
/// its parser could not read: gpt-oss's call written with a bad escape.
fn unreadable(reason: &str) -> String {
    format!("{}{reason}", haarness_core::UNREADABLE_TOOL_CALL)
}

fn note_says(request: &ProviderRequest, words: &str) -> bool {
    request.messages.iter().any(|message| matches!(message, ProviderMessage::Text {role, content} if role == "user" && content.contains(words)))
}

/// gpt-oss on Ollama reasons, then writes a call whose arguments Ollama can't
/// parse, and Ollama ends the stream with an error: the reasoning stays and
/// the model is asked to write the call again, with the reason.
#[tokio::test]
async fn reliability_a_tool_call_ollama_could_not_read_is_written_again() {
    let (directory, runtime, provider, hooks) = setup_streams(
        vec![
            vec![
                Ok(ProviderEvent::ReasoningDelta("Write the parser.".into())),
                cut(&unreadable(
                    "error parsing tool call: invalid character 'd' in string escape code",
                )),
            ],
            vec![Ok(text("written")), Ok(finish("stop"))],
        ],
        RuntimeConfig::default(),
        true,
    );
    let thread = echo_thread(&runtime).await;
    let turn = runtime
        .start_turn(thread.id, turn_request("write parse.py"))
        .await
        .unwrap();
    let finished = settled(&runtime, &turn).await;
    assert_eq!(
        finished.status,
        TurnStatus::Completed,
        "{:?}",
        finished.error
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    {
        let requests = provider.requests.lock().unwrap();
        assert!(!note_says(&requests[0], "couldn't be read"));
        assert!(
            note_says(&requests[1], "a tool call that couldn't be read")
                && note_says(&requests[1], "invalid character 'd' in string escape code"),
            "{:?}",
            requests[1].messages
        );
    }
    let items = runtime.items(thread.id, None).await.unwrap();
    assert!(items.iter().any(
        |item| matches!(&item.data, ItemData::Reasoning { text, .. } if text == "Write the parser.")
    ));
    assert!(hooks.failures.lock().unwrap().is_empty());
    std::fs::remove_dir_all(directory).unwrap();
}

/// A call that ended before its arguments did (Ollama's "unexpected end of
/// JSON input": gpt-oss broke one off, or the reply filled the context) is
/// asked for again in full, or in smaller calls when long. When that keeps
/// happening, the turn ends in plain words, without Ollama's.
#[tokio::test]
async fn reliability_a_tool_call_broken_off_is_asked_for_in_full_or_in_smaller_calls() {
    let cut_off = unreadable("error parsing tool call: unexpected end of JSON input");
    let (directory, runtime, provider, _hooks) =
        setup_streams(vec![vec![cut(&cut_off)]], RuntimeConfig::default(), true);
    let thread = echo_thread(&runtime).await;
    let turn = runtime
        .start_turn(thread.id, turn_request("write snake.py"))
        .await
        .unwrap();
    assert_eq!(settled(&runtime, &turn).await.status, TurnStatus::Failed);
    // Asked twice, then the turn ends.
    assert_eq!(provider.calls.load(Ordering::SeqCst), 3);
    {
        let requests = provider.requests.lock().unwrap();
        assert!(note_says(&requests[1], "ended partway through a tool call"));
        assert!(note_says(&requests[1], "make smaller calls"));
    }
    let error = runtime
        .items(thread.id, None)
        .await
        .unwrap()
        .iter()
        .find_map(|item| match &item.data {
            ItemData::Error { message, .. } => Some(message.clone()),
            _ => None,
        })
        .unwrap();
    assert!(
        error.contains("tool calls kept breaking off before they ended") && !error.contains("JSON"),
        "{error}"
    );
    std::fs::remove_dir_all(directory).unwrap();
}

/// A model that answers a summary request with a call to a tool it was not
/// offered, as gpt-oss on Ollama calls its own `repo_browser.open_file` or
/// `container.exec`, `refusals` times, then with a summary. Its window is
/// small, so a chat with some history compacts before its next request.
struct ToolCallingSummarizer {
    refusals: usize,
    /// The first request of the chat is refused as longer than the window.
    overflow_first: bool,
    summaries: AtomicUsize,
    rounds: AtomicUsize,
    requests: Mutex<Vec<ProviderRequest>>,
}

impl ToolCallingSummarizer {
    fn new(refusals: usize, overflow_first: bool) -> Arc<Self> {
        Arc::new(Self {
            refusals,
            overflow_first,
            summaries: AtomicUsize::new(0),
            rounds: AtomicUsize::new(0),
            requests: Mutex::new(Vec::new()),
        })
    }
}

#[async_trait]
impl ModelProvider for ToolCallingSummarizer {
    fn id(&self) -> &str {
        "summarizer"
    }
    fn info(&self) -> ProviderInfo {
        ProviderInfo {
            id: "summarizer".into(),
            name: "Summarizer fixture".into(),
            authenticated: true,
            models: vec![ModelInfo {
                id: "small".into(),
                display_name: "Small".into(),
                reasoning: false,
                reasoning_efforts: Vec::new(),
                images: false,
                video: false,
                tools: true,
                context_window: Some(1_000),
                max_output_tokens: Some(200),
                pricing: None,
            }],
        }
    }
    async fn stream(
        &self,
        request: ProviderRequest,
        _: CancellationToken,
    ) -> CoreResult<ProviderStream> {
        if let Some(title) = title_fixture(&request) {
            return title;
        }
        let compacting = is_compaction_request(&request);
        self.requests.lock().unwrap().push(request);
        let events = if compacting {
            if self.summaries.fetch_add(1, Ordering::SeqCst) < self.refusals {
                vec![
                    Ok(ProviderEvent::ReasoningDelta("Open the file first.".into())),
                    Ok(ProviderEvent::ToolCall {
                        call_id: "call_1".into(),
                        name: "repo_browser.open_file".into(),
                        arguments: serde_json::json!({"path": "src/lib.rs"}),
                        provider_metadata: Value::Null,
                    }),
                    Ok(finish("tool_calls")),
                ]
            } else {
                vec![
                    Ok(text("The person is reading the stream code.")),
                    Ok(finish("stop")),
                ]
            }
        } else if self.overflow_first && self.rounds.fetch_add(1, Ordering::SeqCst) == 0 {
            vec![cut(
                "HTTP 400 Bad Request: request (1342 tokens) exceeds the available context size (1000 tokens), try increasing it",
            )]
        } else {
            vec![Ok(text("normal response")), Ok(finish("stop"))]
        };
        Ok(Box::pin(stream::iter(events)))
    }
}

/// A runtime with `provider` and a chat on it holding more history than
/// its window's threshold.
async fn long_chat(provider: Arc<ToolCallingSummarizer>) -> (AgentRuntime, Thread) {
    let store = Arc::new(SqliteStore::in_memory().unwrap());
    let runtime = AgentRuntime::new(
        store.clone(),
        Arc::new(StaticProviderRegistry::new(vec![
            provider as Arc<dyn ModelProvider>,
        ])),
        Arc::new(EmptyToolRegistry),
        EventBus::new(128),
    );
    let thread = runtime
        .create_thread(CreateThreadRequest {
            title: Some("Long chat".into()),
            provider: Some("summarizer".into()),
            model: Some("small".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    store
        .append_item(
            thread.id,
            None,
            ItemData::UserMessage {
                text: "history ".repeat(600),
                attachments: vec![],
                queued: false,
                synthetic: false,
                command_line: None,
                hook: None,
            },
        )
        .await
        .unwrap();
    store
        .append_item(
            thread.id,
            None,
            ItemData::AssistantMessage {
                text: "Read it all.".into(),
                note: false,
            },
        )
        .await
        .unwrap();
    (runtime, thread)
}

/// The person's message that starts the turn after a long chat.
const NEXT: &str = "Now read src/lib.rs and say what it does.";

fn summary_requests(provider: &ToolCallingSummarizer) -> Vec<ProviderRequest> {
    provider
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| is_compaction_request(request))
        .cloned()
        .collect()
}

fn compactions(items: &[Item]) -> usize {
    items
        .iter()
        .filter(|item| matches!(item.data, ItemData::Compaction { .. }))
        .count()
}

/// The chat's second message started with a compaction whose summary
/// request gpt-oss answered with a tool call, and the turn failed with
/// "compaction model returned an empty summary". It is asked once more,
/// told that no tool can run, and its summary compacts the chat.
#[tokio::test]
async fn reliability_a_summary_answered_with_a_tool_call_is_asked_for_again() {
    let provider = ToolCallingSummarizer::new(1, false);
    let (runtime, thread) = long_chat(provider.clone()).await;
    let turn = runtime
        .start_turn(thread.id, turn_request(NEXT))
        .await
        .unwrap();
    let finished = settled(&runtime, &turn).await;
    assert_eq!(
        finished.status,
        TurnStatus::Completed,
        "{:?}",
        finished.error
    );
    let summaries = summary_requests(&provider);
    assert_eq!(summaries.len(), 2);
    assert!(!note_says(&summaries[0], "none can run here"));
    assert!(
        note_says(&summaries[1], "called a tool instead of giving the summary")
            && note_says(&summaries[1], "none can run here"),
        "{:?}",
        summaries[1].messages.last()
    );
    // The person's new message is kept word for word after the summary, so
    // the summary isn't asked of it: a model asked to summarize a chat that
    // ends on a request carries it out.
    assert!(summaries.iter().all(|summary| {
        !serde_json::to_string(&summary.messages)
            .unwrap()
            .contains(NEXT)
    }));
    let main = provider
        .requests
        .lock()
        .unwrap()
        .iter()
        .rfind(|request| !is_compaction_request(request))
        .cloned()
        .unwrap();
    assert!(
        serde_json::to_string(&main.messages)
            .unwrap()
            .contains(NEXT)
    );
    let items = runtime.items(thread.id, None).await.unwrap();
    assert_eq!(compactions(&items), 1);
    assert!(items.iter().any(|item| matches!(&item.data, ItemData::AssistantMessage { text, .. } if text == "normal response")));
}

/// When even the second request brings no summary, the chat is near its
/// threshold, not over its window: the turn goes on without compacting
/// instead of failing, and doesn't ask for a summary again.
#[tokio::test]
async fn reliability_an_automatic_compaction_without_a_summary_does_not_fail_the_turn() {
    let provider = ToolCallingSummarizer::new(usize::MAX, false);
    let (runtime, thread) = long_chat(provider.clone()).await;
    let turn = runtime
        .start_turn(thread.id, turn_request(NEXT))
        .await
        .unwrap();
    let finished = settled(&runtime, &turn).await;
    assert_eq!(
        finished.status,
        TurnStatus::Completed,
        "{:?}",
        finished.error
    );
    assert_eq!(summary_requests(&provider).len(), 2);
    let items = runtime.items(thread.id, None).await.unwrap();
    assert_eq!(compactions(&items), 0);
    assert!(items.iter().any(|item| matches!(&item.data, ItemData::AssistantMessage { text, .. } if text == "normal response")));
}

/// A chat the provider refuses as longer than the window can't go on
/// without a summary: the turn ends saying so in plain words.
#[tokio::test]
async fn reliability_a_chat_over_its_window_without_a_summary_ends_in_plain_words() {
    let provider = ToolCallingSummarizer::new(usize::MAX, true);
    let (runtime, thread) = long_chat(provider.clone()).await;
    let turn = runtime
        .start_turn(thread.id, turn_request(NEXT))
        .await
        .unwrap();
    assert_eq!(settled(&runtime, &turn).await.status, TurnStatus::Failed);
    let error = runtime
        .items(thread.id, None)
        .await
        .unwrap()
        .iter()
        .find_map(|item| match &item.data {
            ItemData::Error { message, .. } => Some(message.clone()),
            _ => None,
        })
        .unwrap();
    assert!(
        error.contains("didn't write a summary of this chat")
            && !error.contains("compaction model"),
        "{error}"
    );
}

/// Claude 5.5's round: its thinking, the note it wrote for the person (a
/// thinking block of its own, told apart by the provider), and the call they
/// both go back with. `note` is how the provider passed the note on.
fn noted_round(note: Vec<ProviderEvent>) -> Vec<ProviderEvent> {
    let mut round = vec![ProviderEvent::ReasoningDelta(
        "Checking the failing test.".into(),
    )];
    round.extend(note);
    round.extend([
        ProviderEvent::ToolCall {
            call_id: "noted-call".into(),
            name: "bash".into(),
            arguments: serde_json::json!({"command":"printf ok"}),
            provider_metadata: serde_json::json!({"anthropic_thinking":[
                {"type":"thinking","thinking":"Checking the failing test.","signature":"thinking-signature"},
                {"type":"thinking","thinking":"I'll run the tests now.","signature":"note-signature"},
            ]}),
        },
        usage(),
        finish("tool_use"),
    ]);
    round
}

/// Runs the noted round then a reply, and gives the turn's items and the
/// second request.
async fn noted_turn(note: Vec<ProviderEvent>) -> (Vec<Item>, ProviderRequest) {
    let (directory, runtime, provider, _) = setup(
        vec![
            noted_round(note),
            vec![text("All tests pass."), usage(), finish("end_turn")],
        ],
        RuntimeConfig::default(),
    );
    let thread = echo_thread(&runtime).await;
    let turn = runtime
        .start_turn(thread.id, turn_request("the tests fail"))
        .await
        .unwrap();
    let finished = settled(&runtime, &turn).await;
    assert_eq!(
        finished.status,
        TurnStatus::Completed,
        "{:?}",
        finished.error
    );
    let items = runtime.items(thread.id, None).await.unwrap();
    let request = provider.requests.lock().unwrap()[1].clone();
    std::fs::remove_dir_all(directory).unwrap();
    (items, request)
}

fn shown(items: &[Item]) -> Vec<(&'static str, String)> {
    items
        .iter()
        .filter_map(|item| match &item.data {
            ItemData::Reasoning { text, .. } => Some(("reasoning", text.clone())),
            ItemData::AssistantMessage { text, note: true } => Some(("note", text.clone())),
            ItemData::AssistantMessage { text, note: false } => Some(("reply", text.clone())),
            ItemData::ToolCall { name, .. } => Some(("call", name.clone())),
            _ => None,
        })
        .collect()
}

/// The note shows as reply text between the thinking and the call, the
/// reply after the call is the answer, and the model's next request is the
/// one it was before notes were told apart: the note goes back only inside
/// its thinking block, with the call.
#[tokio::test]
async fn a_note_is_reply_text_the_model_gets_back_only_as_its_thinking_block() {
    let note = |streamed_as_reasoning| ProviderEvent::Note {
        text: "I'll run the tests now.".into(),
        streamed_as_reasoning,
    };
    let (items, request) = noted_turn(vec![note(false)]).await;
    assert_eq!(
        shown(&items),
        [
            ("reasoning", "Checking the failing test.".into()),
            ("note", "I'll run the tests now.".into()),
            ("call", "bash".into()),
            ("reply", "All tests pass.".into()),
        ]
    );
    // A long note first streamed as reasoning: it leaves the thought.
    let (moved, moved_request) = noted_turn(vec![
        ProviderEvent::ReasoningDelta("\n\nI'll run the tests now.".into()),
        note(true),
    ])
    .await;
    assert_eq!(shown(&moved), shown(&items));
    // Before notes were told apart, the note was the end of the thought.
    let (before, before_request) = noted_turn(vec![ProviderEvent::ReasoningDelta(
        "\n\nI'll run the tests now.".into(),
    )])
    .await;
    assert_eq!(
        shown(&before)[0],
        (
            "reasoning",
            "Checking the failing test.\n\nI'll run the tests now.".into()
        )
    );
    assert_eq!(request.messages, before_request.messages);
    assert_eq!(moved_request.messages, before_request.messages);
    let replayed: Vec<_> = request
        .messages
        .iter()
        .filter(|message| format!("{message:?}").contains("I'll run the tests now."))
        .collect();
    assert!(
        matches!(replayed.as_slice(), [ProviderMessage::ToolCall { .. }]),
        "{replayed:?}"
    );
}

/// A note followed by words and no call (the call never came) is shown, and
/// the next turn's request is the one it was before notes were told apart:
/// with no call to carry its block, nothing of the note goes back.
#[tokio::test]
async fn a_note_without_its_call_is_not_sent_back() {
    async fn next_request(first: Vec<ProviderEvent>) -> (Vec<Item>, ProviderRequest) {
        let (directory, runtime, provider, _) = setup(
            vec![
                first,
                vec![text("Second answer."), usage(), finish("end_turn")],
            ],
            RuntimeConfig::default(),
        );
        let thread = echo_thread(&runtime).await;
        for prompt in ["check the config", "and now?"] {
            let turn = runtime
                .start_turn(thread.id, turn_request(prompt))
                .await
                .unwrap();
            assert_eq!(settled(&runtime, &turn).await.status, TurnStatus::Completed);
        }
        let items = runtime.items(thread.id, None).await.unwrap();
        let request = provider.requests.lock().unwrap()[1].clone();
        std::fs::remove_dir_all(directory).unwrap();
        (items, request)
    }
    let words = || [text("The config is fine."), usage(), finish("end_turn")];
    let mut noted = vec![
        ProviderEvent::ReasoningDelta("Checking.".into()),
        ProviderEvent::Note {
            text: "I'll check the config.".into(),
            streamed_as_reasoning: false,
        },
    ];
    noted.extend(words());
    let mut before = vec![ProviderEvent::ReasoningDelta(
        "Checking.\n\nI'll check the config.".into(),
    )];
    before.extend(words());
    let (items, request) = next_request(noted).await;
    assert_eq!(
        shown(&items)[..3],
        [
            ("reasoning", "Checking.".into()),
            ("note", "I'll check the config.".into()),
            ("reply", "The config is fine.".into()),
        ]
    );
    let (_, before_request) = next_request(before).await;
    assert_eq!(request.messages, before_request.messages);
    assert!(
        !format!("{:?}", request.messages).contains("I'll check the config."),
        "{:?}",
        request.messages
    );
}

//! Model lists follow the providers' catalogs as they are now: a chat with
//! no model named gets one from them, and a chat on a model a provider has
//! retired is told so, with models it lists now.
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A provider that lists two models and refuses every other as unknown, as
/// providers answer a model they have retired.
struct Retiring;
#[async_trait]
impl ModelProvider for Retiring {
    fn id(&self) -> &str {
        "acme"
    }
    fn info(&self) -> ProviderInfo {
        let model = |id: &str, name: &str| ModelInfo {
            id: id.into(),
            display_name: name.into(),
            reasoning: false,
            reasoning_efforts: Vec::new(),
            images: false,
            video: false,
            tools: true,
            context_window: Some(128_000),
            max_output_tokens: None,
            pricing: None,
        };
        ProviderInfo {
            id: "acme".into(),
            name: "Acme AI".into(),
            authenticated: true,
            models: vec![
                model("acme-9", "Acme 9"),
                model("acme-9-mini", "Acme 9 Mini"),
            ],
        }
    }
    async fn stream(
        &self,
        request: ProviderRequest,
        cancel: CancellationToken,
    ) -> CoreResult<ProviderStream> {
        if self
            .info()
            .models
            .iter()
            .any(|model| model.id == request.model)
        {
            return Echo.stream(request, cancel).await;
        }
        Err(CoreError::Provider(format!(
            "HTTP 404 Not Found: The model `{}` does not exist or you do not have access to it.",
            request.model
        )))
    }
}

fn runtime() -> AgentRuntime {
    AgentRuntime::new(
        Arc::new(SqliteStore::in_memory().unwrap()),
        Arc::new(StaticProviderRegistry::new(vec![
            Arc::new(Retiring) as Arc<dyn ModelProvider>
        ])),
        Arc::new(EmptyToolRegistry),
        EventBus::new(64),
    )
}

#[tokio::test]
async fn a_chat_with_no_model_named_gets_one_its_providers_list_now() {
    let runtime = runtime();
    let thread = runtime
        .create_thread(CreateThreadRequest::default())
        .await
        .unwrap();
    assert_eq!(
        (thread.provider.as_str(), thread.model.as_str()),
        ("acme", "acme-9")
    );
    let named = runtime
        .create_thread(CreateThreadRequest {
            provider: Some("acme".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(named.model, "acme-9");
}

#[tokio::test]
async fn a_chat_on_a_retired_model_is_offered_the_models_listed_now() {
    let runtime = runtime();
    // A stored chat's model the provider no longer lists still sends: the
    // provider decides.
    let thread = runtime
        .create_thread(CreateThreadRequest {
            provider: Some("acme".into()),
            model: Some("acme-7".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(thread.model, "acme-7");
    let turn = runtime
        .start_turn(thread.id, turn_request("hello"))
        .await
        .unwrap();
    let finished = wait_done(&runtime, &turn).await;
    assert_eq!(finished.status, TurnStatus::Failed);
    assert_eq!(
        finished.error.as_deref(),
        Some(
            "Acme AI no longer offers acme-7. Choose another model for this chat, such as Acme 9 or Acme 9 Mini."
        )
    );
}

/// A provider whose list still has a model it has stopped serving, until the
/// list is read again: what a fresh start has, with the list built into it.
struct Stale {
    reread: AtomicUsize,
    /// Whether reading the list again ever answers.
    answers: bool,
}
#[async_trait]
impl ModelProvider for Stale {
    fn id(&self) -> &str {
        "acme"
    }
    fn info(&self) -> ProviderInfo {
        let mut info = Retiring.info();
        if self.reread.load(Ordering::SeqCst) == 0 {
            info.models.truncate(1);
            info.models[0].id = "acme-7".into();
            info.models[0].display_name = "Acme 7".into();
        }
        info
    }
    async fn refresh_models(&self, force: bool) {
        assert!(force, "a list read a moment ago is read again too");
        if !self.answers {
            std::future::pending::<()>().await;
        }
        self.reread.fetch_add(1, Ordering::SeqCst);
    }
    async fn stream(
        &self,
        request: ProviderRequest,
        cancel: CancellationToken,
    ) -> CoreResult<ProviderStream> {
        if request.model != "acme-7" {
            return Retiring.stream(request, cancel).await;
        }
        Err(CoreError::Provider(
            "HTTP 410 Gone: The model 'acme-7' has reached its end of life on 2026-10-03T09:00:00Z and is no longer available.".into(),
        ))
    }
}

/// Sends one message on the retired model: how the turn failed, and how many
/// times the list was read again.
async fn refused_on_the_retired_model(answers: bool) -> (AgentRuntime, String, usize) {
    let provider = Arc::new(Stale {
        reread: AtomicUsize::new(0),
        answers,
    });
    let runtime = AgentRuntime::new(
        Arc::new(SqliteStore::in_memory().unwrap()),
        Arc::new(StaticProviderRegistry::new(vec![
            provider.clone() as Arc<dyn ModelProvider>
        ])),
        Arc::new(EmptyToolRegistry),
        EventBus::new(64),
    );
    let thread = runtime
        .create_thread(CreateThreadRequest::default())
        .await
        .unwrap();
    assert_eq!(thread.model, "acme-7", "the list at hand names it");
    let turn = runtime
        .start_turn(thread.id, turn_request("hello"))
        .await
        .unwrap();
    let finished = wait_done(&runtime, &turn).await;
    assert_eq!(finished.status, TurnStatus::Failed);
    let reread = provider.reread.load(Ordering::SeqCst);
    (runtime, finished.error.unwrap(), reread)
}

#[tokio::test]
async fn a_model_refused_as_retired_has_the_list_read_again_before_it_is_worded() {
    let (runtime, error, reread) = refused_on_the_retired_model(true).await;
    assert_eq!(
        error,
        "Acme AI no longer offers acme-7. Choose another model for this chat, such as Acme 9 or Acme 9 Mini."
    );
    assert_eq!(reread, 1);
    // The next chat starts on a model that answers.
    let thread = runtime
        .create_thread(CreateThreadRequest::default())
        .await
        .unwrap();
    assert_eq!(thread.model, "acme-9");
}

#[tokio::test]
async fn a_list_that_never_answers_does_not_hold_the_failed_turn() {
    let (_, error, reread) = refused_on_the_retired_model(false).await;
    assert!(
        error.starts_with("Acme AI no longer offers Acme 7."),
        "{error}"
    );
    assert_eq!(reread, 0);
}

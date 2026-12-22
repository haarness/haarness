//! Provider-specific cloud transports which reuse Haarness's native wire
//! parsers after applying each service's endpoint and authentication contract.

use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

use async_trait::async_trait;
use futures::StreamExt as _;
use haarness_core::{
    CoreError, CoreResult, KeyCheck, ModelProvider, ProviderMessage, ProviderRequest,
    ProviderStream,
};
use haarness_protocol::{ModelInfo, ProviderInfo};
use secrecy::{ExposeSecret as _, SecretString};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::{
    CompatibleInstance, CompatibleModelDefaults, CredentialStore, GeminiProvider, NativeInstance,
    OpenAiCompatibleProvider, ProviderHeaders,
};

enum CloudCredential {
    ApiKey(String),
    Bearer(String),
}

fn stored_credential(store: Option<&Arc<CredentialStore>>, id: &str) -> Option<CloudCredential> {
    let credential = store?.get(id).ok()??;
    if let Some(key) = credential.api_key() {
        return Some(CloudCredential::ApiKey(key.to_owned()));
    }
    credential
        .oauth_parts()
        .map(|oauth| CloudCredential::Bearer(oauth.access.to_owned()))
}

fn configured_models(
    instance: &NativeInstance,
    fallback: &[&str],
    catalog_provider: &str,
) -> Vec<ModelInfo> {
    let ids: Vec<_> = if instance.models.is_empty() {
        fallback.iter().map(|id| (*id).to_owned()).collect()
    } else {
        instance.models.clone()
    };
    ids.into_iter()
        .map(|id| {
            let defaults = instance.model_defaults;
            // A deployment named after a model reasons as that model does;
            // the version is read from the name, so a new one needs no change.
            let known_reasoning = match catalog_provider {
                "openai" => crate::openai::openai_reasons(&id),
                "gemini" => id.starts_with("gemini-2.5") || crate::gemini::uses_thinking_level(&id),
                _ => false,
            };
            let known_efforts = match catalog_provider {
                "openai" => crate::openai::openai_reasoning_efforts(&id),
                "gemini" => crate::gemini::gemini_reasoning_efforts(&id),
                _ => Vec::new(),
            };
            let mut model = ModelInfo {
                display_name: id.clone(),
                id,
                reasoning: defaults.reasoning.unwrap_or(known_reasoning),
                reasoning_efforts: Vec::new(),
                images: defaults
                    .images
                    .unwrap_or(matches!(catalog_provider, "openai" | "gemini")),
                video: defaults.video.unwrap_or(catalog_provider == "gemini"),
                tools: defaults.tools.unwrap_or(true),
                context_window: defaults.context_window,
                max_output_tokens: defaults.max_output_tokens,
                pricing: None,
            };
            if model.reasoning {
                model.reasoning_efforts = if known_efforts.is_empty() {
                    vec!["low", "medium", "high"]
                } else {
                    known_efforts
                }
                .into_iter()
                .map(str::to_owned)
                .collect();
            }
            let mut model = crate::catalog::annotate(catalog_provider, model);
            // An output limit of 0 asks for none: no limit is listed, and the
            // Chat Completions requests carry none.
            if defaults.max_output_tokens == Some(0) {
                model.max_output_tokens = None;
            }
            model
        })
        .collect()
}

fn headers_with(
    base: &ProviderHeaders,
    additions: impl IntoIterator<Item = (&'static str, String)>,
) -> CoreResult<ProviderHeaders> {
    let mut headers: BTreeMap<String, String> = base
        .map()
        .iter()
        .filter_map(|(name, value)| {
            value
                .to_str()
                .ok()
                .map(|value| (name.to_string(), value.to_owned()))
        })
        .collect();
    headers.extend(
        additions
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value)),
    );
    ProviderHeaders::parse(headers).map_err(CoreError::Provider)
}

fn env_first(names: &[&str]) -> Option<String> {
    names
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()))
}

fn native_instance(
    id: &str,
    name: &str,
    base_url: String,
    api_key: Option<String>,
    models: &[&str],
) -> NativeInstance {
    NativeInstance {
        id: id.into(),
        name: name.into(),
        base_url,
        api_key,
        models: models.iter().map(|model| (*model).into()).collect(),
        discover_models: false,
        model_defaults: CompatibleModelDefaults::default(),
        assume_authenticated: false,
        headers: ProviderHeaders::default(),
    }
}

/// The deployments assumed when none are configured. Azure's own model list
/// names the models a resource could deploy, not the deployments a request
/// can name, so it cannot replace these; deployments are usually named after
/// their model.
const AZURE_FALLBACK: &[&str] = &["gpt-5.5", "gpt-5.4-mini"];

pub struct AzureProvider {
    client: reqwest::Client,
    instance: NativeInstance,
    auth_store: Option<Arc<CredentialStore>>,
    models: Vec<ModelInfo>,
    /// Kept across the transport each request makes (see
    /// [`crate::notes::NoteHold::remembering`]).
    unsigned_routes: crate::notes::UnsignedRoutes,
    /// Whether the Azure CLI's sign-in may be asked for a token.
    ambient: bool,
}

impl AzureProvider {
    pub fn from_environment(auth_store: Option<Arc<CredentialStore>>) -> Self {
        let resource = std::env::var("AZURE_RESOURCE_NAME").ok();
        let base_url = std::env::var("AZURE_OPENAI_BASE_URL").unwrap_or_else(|_| {
            resource.map_or_else(String::new, |resource| {
                format!("https://{resource}.openai.azure.com/openai/v1")
            })
        });
        Self::new(
            native_instance(
                "azure",
                "Azure OpenAI",
                base_url,
                env_first(&["AZURE_OPENAI_API_KEY", "AZURE_API_KEY"]),
                AZURE_FALLBACK,
            ),
            auth_store,
        )
    }

    pub fn new(instance: NativeInstance, auth_store: Option<Arc<CredentialStore>>) -> Self {
        let models = configured_models(&instance, AZURE_FALLBACK, "openai");
        Self {
            client: reqwest::Client::new(),
            instance,
            auth_store,
            models,
            unsigned_routes: crate::notes::UnsignedRoutes::default(),
            ambient: true,
        }
    }

    /// Send requests through `client`: for a provider a project defines, one
    /// that follows no redirect off its server (see [`crate::CredentialFence`]).
    #[must_use]
    pub(crate) fn with_http_client(mut self, client: reqwest::Client) -> Self {
        self.client = client;
        self
    }

    /// Never ask the Azure CLI for a token: the provider is defined where
    /// that sign-in does not belong (see [`crate::own_cloud_address`]).
    #[must_use]
    pub fn without_ambient_credentials(mut self) -> Self {
        self.ambient = false;
        self
    }

    async fn credential(&self) -> CoreResult<CloudCredential> {
        if let Some(key) = &self.instance.api_key {
            return Ok(CloudCredential::ApiKey(key.clone()));
        }
        if let Some(credential) = stored_credential(self.auth_store.as_ref(), &self.instance.id) {
            return Ok(credential);
        }
        if !self.ambient {
            return Err(CoreError::ProviderUnavailable(format!(
                "{} has no key of its own here, and your Azure sign-in goes only to Azure's addresses. To use the sign-in at this address, define {} in your global configuration.",
                self.instance.name, self.instance.name
            )));
        }
        let output = Command::new("az")
            .args([
                "account",
                "get-access-token",
                "--scope",
                "https://cognitiveservices.azure.com/.default",
                "--output",
                "json",
            ])
            .output()
            .await
            .map_err(|_| CoreError::Provider("Azure is not authenticated; set AZURE_OPENAI_API_KEY, run `haarness auth login azure`, or sign in with `az login`".into()))?;
        if !output.status.success() {
            return Err(CoreError::Provider(
                "Azure CLI could not obtain an access token; run `az login`".into(),
            ));
        }
        let value: serde_json::Value = serde_json::from_slice(&output.stdout).map_err(|error| {
            CoreError::Provider(format!("invalid Azure CLI token response: {error}"))
        })?;
        let token = value
            .get("accessToken")
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| CoreError::Provider("Azure CLI returned no access token".into()))?;
        Ok(CloudCredential::Bearer(token.to_owned()))
    }
}

#[async_trait]
impl ModelProvider for AzureProvider {
    fn id(&self) -> &str {
        &self.instance.id
    }

    fn info(&self) -> ProviderInfo {
        ProviderInfo {
            id: self.instance.id.clone(),
            name: self.instance.name.clone(),
            authenticated: self.instance.api_key.is_some()
                || stored_credential(self.auth_store.as_ref(), &self.instance.id).is_some(),
            models: self.models.clone(),
        }
    }

    async fn stream(
        &self,
        request: ProviderRequest,
        cancel: CancellationToken,
    ) -> CoreResult<ProviderStream> {
        if self.instance.base_url.is_empty() {
            return Err(CoreError::Provider(
                "Azure endpoint is not configured; set AZURE_RESOURCE_NAME or AZURE_OPENAI_BASE_URL"
                    .into(),
            ));
        }
        let credential = self.credential().await?;
        let (api_key, headers) = match credential {
            CloudCredential::ApiKey(key) => (
                None,
                headers_with(&self.instance.headers, [("api-key", key)])?,
            ),
            CloudCredential::Bearer(token) => (Some(token), self.instance.headers.clone()),
        };
        OpenAiCompatibleProvider::new(CompatibleInstance {
            id: self.instance.id.clone(),
            name: self.instance.name.clone(),
            base_url: self.instance.base_url.clone(),
            api_key,
            models: self.models.iter().map(|model| model.id.clone()).collect(),
            discover_models: false,
            server_output_limit: false,
            replay_observed_reasoning: false,
            model_defaults: self.instance.model_defaults,
            assume_authenticated: true,
            headers,
        })
        .with_http_client(self.client.clone())
        .with_model_info(self.models.clone())
        .with_unsigned_routes(Arc::clone(&self.unsigned_routes))
        .stream(request, cancel)
        .await
    }
}

pub struct CopilotProvider {
    client: reqwest::Client,
    instance: NativeInstance,
    auth_store: Option<Arc<CredentialStore>>,
    models: Vec<ModelInfo>,
    live_models: crate::live_models::LiveModels,
    /// The API each discovered model speaks. A model missing here (catalog
    /// not loaded, or configured by hand) goes to Chat Completions.
    wires: std::sync::RwLock<HashMap<String, CopilotWire>>,
    /// Copilot sends Claude's thinking without signatures: kept across the
    /// transport each request makes (see
    /// [`crate::notes::NoteHold::remembering`]).
    unsigned_routes: crate::notes::UnsignedRoutes,
}

/// Which Copilot API a model answers on, from its catalog entry's
/// `supported_endpoints`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CopilotWire {
    Chat,
    Responses,
}

impl CopilotProvider {
    pub fn from_environment(auth_store: Option<Arc<CredentialStore>>) -> Self {
        let base_url = std::env::var("GITHUB_COPILOT_BASE_URL").unwrap_or_else(|_| {
            std::env::var("GITHUB_ENTERPRISE_URL").map_or_else(
                |_| "https://api.githubcopilot.com".into(),
                |enterprise| {
                    let domain = enterprise
                        .trim()
                        .trim_start_matches("https://")
                        .trim_start_matches("http://")
                        .trim_end_matches('/');
                    format!("https://copilot-api.{domain}")
                },
            )
        });
        let mut instance = native_instance(
            "github-copilot",
            "GitHub Copilot",
            base_url,
            env_first(&["GITHUB_COPILOT_TOKEN", "GH_TOKEN", "GITHUB_TOKEN"]),
            &["gpt-4.1", "gpt-4o", "gpt-4o-mini"],
        );
        instance.discover_models = true;
        Self::new(instance, auth_store)
    }

    pub fn new(instance: NativeInstance, auth_store: Option<Arc<CredentialStore>>) -> Self {
        let models = configured_models(&instance, &["gpt-4.1", "gpt-4o", "gpt-4o-mini"], "openai");
        Self {
            client: reqwest::Client::new(),
            instance,
            auth_store,
            models,
            live_models: crate::live_models::LiveModels::default(),
            wires: std::sync::RwLock::default(),
            unsigned_routes: crate::notes::UnsignedRoutes::default(),
        }
    }

    /// Send requests through `client`: for a provider a project defines, one
    /// that follows no redirect off its server (see [`crate::CredentialFence`]).
    #[must_use]
    pub(crate) fn with_http_client(mut self, client: reqwest::Client) -> Self {
        self.client = client;
        self
    }

    fn token(&self) -> CoreResult<String> {
        if let Some(token) = &self.instance.api_key {
            return Ok(token.clone());
        }
        match stored_credential(self.auth_store.as_ref(), &self.instance.id) {
            Some(CloudCredential::ApiKey(token) | CloudCredential::Bearer(token)) => Ok(token),
            None => Err(CoreError::Provider(
                "GitHub Copilot is not authenticated; run `haarness auth login github-copilot` or set GITHUB_COPILOT_TOKEN".into(),
            )),
        }
    }

    /// `initiator` is `agent` for a request that only carries tool results
    /// back: GitHub counts a premium request for each `user` one.
    fn request_headers(&self, vision: bool, initiator: &str) -> CoreResult<ProviderHeaders> {
        let mut additions = vec![
            (
                "User-Agent",
                format!("haarness/{}", env!("CARGO_PKG_VERSION")),
            ),
            ("X-GitHub-Api-Version", "2026-08-01".into()),
            ("Openai-Intent", "conversation-edits".into()),
            ("x-initiator", initiator.into()),
        ];
        if vision {
            additions.push(("Copilot-Vision-Request", "true".into()));
        }
        headers_with(&self.instance.headers, additions)
    }

    /// GitHub's Copilot model catalog lists the endpoints each model answers
    /// on. Models with Chat Completions use it; models that only speak
    /// Responses (the GPT-5 and later, Grok and similar families) use that.
    pub async fn discover_models(self) -> Self {
        self.refresh_models(true).await;
        self
    }
    async fn fetch_models(&self) -> Option<Vec<ModelInfo>> {
        if !self.instance.discover_models {
            return None;
        }
        let Ok(token) = self.token() else {
            return None;
        };
        let Ok(headers) = self.request_headers(false, "user") else {
            return None;
        };
        let response = self
            .client
            .get(format!(
                "{}/models",
                self.instance.base_url.trim_end_matches('/')
            ))
            .headers(headers.map())
            .bearer_auth(token)
            .timeout(std::time::Duration::from_secs(3))
            .send()
            .await
            .ok()
            .and_then(|response| response.error_for_status().ok());
        if let Some(response) = response
            && let Ok(body) = response.json::<serde_json::Value>().await
        {
            let entries = body
                .get("data")
                .and_then(serde_json::Value::as_array)
                .or_else(|| body.as_array())?;
            let (discovered, wires): (Vec<_>, HashMap<_, _>) = entries
                .iter()
                .filter_map(copilot_model)
                .map(|(mut model, wire)| {
                    // An output limit of 0 asks for none: the list agrees
                    // with the requests, which carry none.
                    if self.instance.model_defaults.max_output_tokens == Some(0) {
                        model.max_output_tokens = None;
                    }
                    let id = model.id.clone();
                    (model, (id, wire))
                })
                .unzip();
            *self.wires.write().unwrap() = wires;
            return Some(discovered);
        }
        None
    }
}

#[async_trait]
impl ModelProvider for CopilotProvider {
    async fn refresh_models(&self, force: bool) {
        self.live_models
            .refresh(force, || self.fetch_models())
            .await;
    }
    fn id(&self) -> &str {
        &self.instance.id
    }

    fn info(&self) -> ProviderInfo {
        ProviderInfo {
            id: self.instance.id.clone(),
            name: self.instance.name.clone(),
            authenticated: self.instance.api_key.is_some()
                || stored_credential(self.auth_store.as_ref(), &self.instance.id).is_some(),
            models: self.live_models.get(&self.models),
        }
    }

    async fn stream(
        &self,
        request: ProviderRequest,
        cancel: CancellationToken,
    ) -> CoreResult<ProviderStream> {
        let vision = request
            .messages
            .iter()
            .any(|message| matches!(message, ProviderMessage::Media { .. }));
        let initiator = if matches!(
            request.messages.last(),
            Some(ProviderMessage::ToolResult { .. })
        ) {
            "agent"
        } else {
            "user"
        };
        let headers = self.request_headers(vision, initiator)?;
        let wire = self.wires.read().unwrap().get(&request.model).copied();
        if wire == Some(CopilotWire::Responses) {
            let mut request = request;
            for (name, value) in &headers.map() {
                if let Ok(value) = value.to_str() {
                    // A hook's own header for the same name wins.
                    request
                        .parameters
                        .headers
                        .entry(name.to_string())
                        .or_insert_with(|| value.to_owned());
                }
            }
            let endpoint = format!("{}/responses", self.instance.base_url.trim_end_matches('/'));
            return crate::OpenAiProvider::for_endpoint(endpoint, self.token()?)
                .with_http_client(self.client.clone())
                .stream(request, cancel)
                .await;
        }
        OpenAiCompatibleProvider::new(CompatibleInstance {
            id: self.instance.id.clone(),
            name: self.instance.name.clone(),
            base_url: self.instance.base_url.clone(),
            api_key: Some(self.token()?),
            models: self
                .live_models
                .get(&self.models)
                .iter()
                .map(|model| model.id.clone())
                .collect(),
            discover_models: false,
            server_output_limit: false,
            replay_observed_reasoning: false,
            model_defaults: self.instance.model_defaults,
            assume_authenticated: false,
            headers,
        })
        .with_http_client(self.client.clone())
        .with_model_info(self.live_models.get(&self.models))
        .with_unsigned_routes(Arc::clone(&self.unsigned_routes))
        .stream(request, cancel)
        .await
    }
}

fn copilot_model(entry: &serde_json::Value) -> Option<(ModelInfo, CopilotWire)> {
    if entry
        .get("model_picker_enabled")
        .and_then(serde_json::Value::as_bool)
        == Some(false)
        || entry
            .pointer("/policy/state")
            .and_then(serde_json::Value::as_str)
            == Some("disabled")
    {
        return None;
    }
    let endpoints = entry
        .get("supported_endpoints")
        .or_else(|| entry.pointer("/capabilities/supported_endpoints"))
        .and_then(serde_json::Value::as_array);
    // An entry without the list is an older chat model.
    let wire = match endpoints {
        None => CopilotWire::Chat,
        Some(endpoints) => {
            let lists = |wanted: fn(&str) -> bool| {
                endpoints
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .any(wanted)
            };
            if lists(|endpoint| endpoint == "chat" || endpoint.contains("chat/completions")) {
                CopilotWire::Chat
            } else if lists(|endpoint| endpoint == "/responses" || endpoint == "responses") {
                CopilotWire::Responses
            } else {
                return None;
            }
        }
    };
    let id = entry.get("id")?.as_str()?.to_owned();
    let supports = entry.pointer("/capabilities/supports");
    // Current catalogs list the efforts a model takes; older ones said
    // true or nothing.
    let listed: Vec<String> = supports
        .and_then(|value| value.get("reasoning_effort"))
        .and_then(serde_json::Value::as_array)
        .map(|efforts| {
            efforts
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let reasoning = !listed.is_empty()
        || crate::openai::openai_reasons(&id)
        || supports
            .and_then(|value| value.get("reasoning_effort"))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
    let reasoning_efforts = if !listed.is_empty() {
        listed
    } else if reasoning {
        ["low", "medium", "high"].map(str::to_owned).to_vec()
    } else {
        Vec::new()
    };
    let model = ModelInfo {
        display_name: entry
            .get("name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or(&id)
            .to_owned(),
        id,
        reasoning,
        reasoning_efforts,
        images: supports
            .and_then(|value| value.get("vision"))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
        video: false,
        tools: supports
            .and_then(|value| value.get("tool_calls"))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true),
        context_window: copilot_window(entry),
        max_output_tokens: entry
            .pointer("/capabilities/limits/max_output_tokens")
            .and_then(serde_json::Value::as_u64),
        pricing: None,
    };
    Some((model, wire))
}

/// The context window a Copilot model can use: the one its entry lists, but
/// no more than the prompt Copilot takes (`max_prompt_tokens`) and the reply
/// together. Copilot often holds a model to a prompt far below its window
/// (64,000 tokens of GPT-4o's or GPT-4.1's 128,000) and refuses a longer one
/// ("prompt token count of 105923 exceeds the limit of 64000"), so a chat
/// compacts before it gets there: a twentieth below it, since Copilot counts
/// the prompt with its own tokenizer. A listed 0 says nothing about the model.
fn copilot_window(entry: &serde_json::Value) -> Option<u64> {
    let limit = |name: &str| {
        entry
            .pointer(&format!("/capabilities/limits/{name}"))
            .and_then(serde_json::Value::as_u64)
            .filter(|tokens| *tokens > 0)
    };
    let window = limit("max_context_window_tokens");
    let usable = limit("max_prompt_tokens").map(|prompt| {
        (prompt - prompt / 20).saturating_add(limit("max_output_tokens").unwrap_or(0))
    });
    match (window, usable) {
        (Some(window), Some(usable)) => Some(window.min(usable)),
        (window, usable) => window.or(usable),
    }
}

/// The models assumed when none are configured: current Gemini models served
/// through Vertex, the cheapest Gemini 4 model first, as a new chat starts on
/// the first.
const VERTEX_FALLBACK: &[&str] = &[
    "gemini-4-hydrogen",
    "gemini-4-neon",
    "gemini-4-carbon",
    "gemini-4-argon",
    "gemini-3.8-flash",
];

/// Vertex's global endpoint for publisher models, which an API key reaches
/// without naming a project: the key belongs to one.
const VERTEX_KEY_BASE_URL: &str = "https://aiplatform.googleapis.com/v1/publishers/google";

/// The location used when none is set. Current Gemini models, the fallback
/// ones included, are served from the global endpoint and from few regions.
const VERTEX_DEFAULT_LOCATION: &str = "global";

/// A project's publisher-model endpoint in `location`; the global location
/// has no regional host.
fn vertex_project_url(project: &str, location: &str) -> String {
    let host = if location == "global" {
        "aiplatform.googleapis.com".into()
    } else {
        format!("{location}-aiplatform.googleapis.com")
    };
    format!("https://{host}/v1/projects/{project}/locations/{location}/publishers/google")
}

/// The endpoint of the project an API key belongs to, at the global location,
/// read from Google's refusal of a request to [`VERTEX_KEY_BASE_URL`]. Google
/// answers that endpoint from one of the project's regional locations
/// (asia-southeast1 for a key tried on 2026-11-19), where Gemini 4 Neon,
/// Hydrogen and Carbon are not served: "Publisher model
/// `projects/235…/locations/asia-southeast1/publishers/google/models/gemini-4-neon`
/// was not found or your project does not have access to it". The same key
/// reaches them at the project's global location.
fn key_project_base_url(key_base_url: &str, refusal: &str) -> Option<String> {
    const NAMED: &str = "Publisher model `projects/";
    let rest = &refusal[refusal.find(NAMED)? + NAMED.len()..];
    let (project, rest) = rest.split_once('/')?;
    let location = rest.strip_prefix("locations/")?.split('/').next()?;
    let project_like = !project.is_empty()
        && project
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-');
    if !project_like || location == VERTEX_DEFAULT_LOCATION {
        return None;
    }
    let root = key_base_url.strip_suffix("/publishers/google")?;
    Some(format!(
        "{root}/projects/{project}/locations/{VERTEX_DEFAULT_LOCATION}/publishers/google"
    ))
}

/// Google API keys (`AIza…`, and `AQ.…` for keys bound to a service account)
/// travel in `x-goog-api-key`; anything else is an OAuth access token.
fn is_google_api_key(credential: &str) -> bool {
    credential.starts_with("AIza") || credential.starts_with("AQ.")
}

/// Google's answer to an API key that the API does not take, which is also
/// its answer to a mistyped or unknown `AIza…` key.
fn google_refuses_keys(reason: &str) -> bool {
    reason
        .to_ascii_lowercase()
        .contains("api keys are not supported by this api")
}

pub struct VertexProvider {
    client: reqwest::Client,
    instance: NativeInstance,
    auth_store: Option<Arc<CredentialStore>>,
    models: Vec<ModelInfo>,
    token: Option<SecretString>,
    /// Whether `gcloud` may be asked for an access token.
    ambient: bool,
    /// Where a key goes without a project: [`VERTEX_KEY_BASE_URL`].
    key_base_url: String,
    /// The global endpoint of each key's project, once Google named it (see
    /// [`key_project_base_url`]).
    key_projects: std::sync::Mutex<HashMap<String, String>>,
}

impl VertexProvider {
    pub fn from_environment(auth_store: Option<Arc<CredentialStore>>) -> Self {
        let project = env_first(&[
            "GOOGLE_VERTEX_PROJECT",
            "GOOGLE_CLOUD_PROJECT",
            "GCP_PROJECT",
            "GCLOUD_PROJECT",
        ]);
        let location = env_first(&[
            "GOOGLE_VERTEX_LOCATION",
            "GOOGLE_CLOUD_LOCATION",
            "VERTEX_LOCATION",
        ])
        .unwrap_or_else(|| VERTEX_DEFAULT_LOCATION.into());
        let base_url = std::env::var("GOOGLE_VERTEX_BASE_URL").unwrap_or_else(|_| {
            project.map_or_else(String::new, |project| {
                vertex_project_url(&project, &location)
            })
        });
        Self::new(
            native_instance(
                "google-vertex",
                "Google Vertex AI",
                base_url,
                env_first(&[
                    "GOOGLE_OAUTH_ACCESS_TOKEN",
                    "GOOGLE_ACCESS_TOKEN",
                    "GOOGLE_VERTEX_API_KEY",
                ]),
                VERTEX_FALLBACK,
            ),
            auth_store,
        )
    }

    pub fn new(mut instance: NativeInstance, auth_store: Option<Arc<CredentialStore>>) -> Self {
        let token = instance.api_key.take().map(SecretString::from);
        let models = configured_models(&instance, VERTEX_FALLBACK, "gemini");
        Self {
            client: reqwest::Client::new(),
            instance,
            auth_store,
            models,
            token,
            ambient: true,
            key_base_url: VERTEX_KEY_BASE_URL.to_owned(),
            key_projects: std::sync::Mutex::default(),
        }
    }

    #[cfg(test)]
    fn with_key_base_url(mut self, key_base_url: String) -> Self {
        self.key_base_url = key_base_url;
        self
    }

    fn key_project(&self, key: &str) -> Option<String> {
        self.key_projects
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(key)
            .cloned()
    }

    fn remember_key_project(&self, key: String, base_url: String) {
        tracing::info!(
            provider = %self.instance.id,
            "Vertex answered the key's project from a regional location; requests now go to the project's global location"
        );
        self.key_projects
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(key, base_url);
    }

    /// The key's project, read from Google's refusal of a token count with
    /// `model` at the endpoint without a project.
    async fn learn_key_project(&self, key: &str, model: &str) -> Option<String> {
        let headers =
            headers_with(&self.instance.headers, [("x-goog-api-key", key.to_owned())]).ok()?;
        let response = self
            .client
            .post(format!("{}/models/{model}:countTokens", self.key_base_url))
            .headers(headers.map())
            .json(&serde_json::json!({"contents":[{"role":"user","parts":[{"text":"hi"}]}]}))
            .timeout(std::time::Duration::from_secs(10))
            .send()
            .await
            .ok()?;
        if response.status() != reqwest::StatusCode::NOT_FOUND {
            return None;
        }
        let refusal = response.text().await.ok()?;
        let base_url = key_project_base_url(&self.key_base_url, &refusal)?;
        self.remember_key_project(key.to_owned(), base_url.clone());
        Some(base_url)
    }

    fn gemini(&self, base_url: String, auth: (&'static str, String)) -> CoreResult<GeminiProvider> {
        let headers = headers_with(&self.instance.headers, [auth])?;
        Ok(GeminiProvider::new(NativeInstance {
            id: self.instance.id.clone(),
            name: self.instance.name.clone(),
            base_url,
            api_key: None,
            models: self.models.iter().map(|model| model.id.clone()).collect(),
            discover_models: false,
            model_defaults: self.instance.model_defaults,
            assume_authenticated: true,
            headers,
        })
        .with_http_client(self.client.clone()))
    }

    /// Send requests through `client`: for a provider a project defines, one
    /// that follows no redirect off its server (see [`crate::CredentialFence`]).
    #[must_use]
    pub(crate) fn with_http_client(mut self, client: reqwest::Client) -> Self {
        self.client = client;
        self
    }

    /// Never ask `gcloud` for an access token: the provider is defined where
    /// that sign-in does not belong (see [`crate::own_cloud_address`]).
    #[must_use]
    pub fn without_ambient_credentials(mut self) -> Self {
        self.ambient = false;
        self
    }

    async fn token(&self) -> CoreResult<String> {
        if let Some(token) = &self.token {
            return Ok(token.expose_secret().to_owned());
        }
        if let Some(CloudCredential::ApiKey(token) | CloudCredential::Bearer(token)) =
            stored_credential(self.auth_store.as_ref(), &self.instance.id)
        {
            return Ok(token);
        }
        if !self.ambient {
            return Err(CoreError::ProviderUnavailable(format!(
                "{} has no key of its own here, and your Google Cloud sign-in goes only to Google's addresses. To use the sign-in at this address, define {} in your global configuration.",
                self.instance.name, self.instance.name
            )));
        }
        for args in [
            ["auth", "application-default", "print-access-token"].as_slice(),
            ["auth", "print-access-token"].as_slice(),
        ] {
            if let Ok(output) = Command::new("gcloud").args(args).output().await
                && output.status.success()
            {
                let token = String::from_utf8_lossy(&output.stdout).trim().to_owned();
                if !token.is_empty() {
                    return Ok(token);
                }
            }
        }
        Err(CoreError::Provider(
            "Vertex AI is not authenticated; run `gcloud auth application-default login`, run `haarness auth login google-vertex`, or set GOOGLE_VERTEX_API_KEY or GOOGLE_OAUTH_ACCESS_TOKEN".into(),
        ))
    }

    /// Where requests made with `credential` go, and the header carrying it:
    /// an API key goes in `x-goog-api-key` and reaches the global endpoint
    /// when no project is set; an access token is a bearer token and needs
    /// the project's endpoint.
    fn endpoint(&self, credential: String) -> CoreResult<(String, (&'static str, String))> {
        let api_key = is_google_api_key(&credential);
        let base_url = match (self.instance.base_url.as_str(), api_key) {
            ("", true) => self
                .key_project(&credential)
                .unwrap_or_else(|| self.key_base_url.clone()),
            ("", false) => {
                return Err(CoreError::Provider(
                    "Vertex endpoint is not configured; set GOOGLE_VERTEX_PROJECT or GOOGLE_VERTEX_BASE_URL"
                        .into(),
                ));
            }
            (configured, _) => configured.to_owned(),
        };
        let auth = if api_key {
            ("x-goog-api-key", credential)
        } else {
            ("Authorization", format!("Bearer {credential}"))
        };
        Ok((base_url, auth))
    }
}

#[async_trait]
impl ModelProvider for VertexProvider {
    fn id(&self) -> &str {
        &self.instance.id
    }

    fn info(&self) -> ProviderInfo {
        ProviderInfo {
            id: self.instance.id.clone(),
            name: self.instance.name.clone(),
            authenticated: self.token.is_some()
                || stored_credential(self.auth_store.as_ref(), &self.instance.id).is_some(),
            models: self.models.clone(),
        }
    }

    /// Counting the tokens of a one-word prompt is free and needs the same
    /// credential as a chat, so Vertex's answer says whether it takes the
    /// key. Vertex lists no models for an API key, so a listing cannot tell.
    async fn check_api_key(&self, key: &str) -> KeyCheck {
        let (Ok((base_url, auth)), Some(model)) =
            (self.endpoint(key.trim().to_owned()), self.models.first())
        else {
            return KeyCheck::Unsupported;
        };
        let Ok(headers) = headers_with(&self.instance.headers, [auth]) else {
            return KeyCheck::Rejected(Some("The key holds characters a key cannot".into()));
        };
        let request = self
            .client
            .post(format!(
                "{}/models/{}:countTokens",
                base_url.trim_end_matches('/'),
                model.id
            ))
            .headers(headers.map())
            .json(&serde_json::json!({"contents":[{"role":"user","parts":[{"text":"hi"}]}]}));
        let mut checked = crate::key_check::check(&self.instance.name, request).await;
        // A model the key's project serves only at its global location is
        // not found where Google answers a key without a project: count
        // there instead.
        if checked == KeyCheck::Unsupported
            && base_url == self.key_base_url
            && let Some(project_url) = self.learn_key_project(key.trim(), &model.id).await
            && let Ok(headers) = headers_with(
                &self.instance.headers,
                [("x-goog-api-key", key.trim().to_owned())],
            )
        {
            let request = self
                .client
                .post(format!("{project_url}/models/{}:countTokens", model.id))
                .headers(headers.map())
                .json(&serde_json::json!({"contents":[{"role":"user","parts":[{"text":"hi"}]}]}));
            checked = crate::key_check::check(&self.instance.name, request).await;
        }
        match checked {
            // Google says this of any key Vertex does not take, a mistyped
            // one included: it reads as if keys were not allowed at all.
            KeyCheck::Rejected(Some(reason)) if google_refuses_keys(&reason) => {
                KeyCheck::Rejected(None)
            }
            other => other,
        }
    }

    async fn stream(
        &self,
        request: ProviderRequest,
        cancel: CancellationToken,
    ) -> CoreResult<ProviderStream> {
        let credential = self.token().await?;
        let (base_url, auth) = self.endpoint(credential.clone())?;
        if base_url != self.key_base_url {
            return self.gemini(base_url, auth)?.stream(request, cancel).await;
        }
        // A key without a project: a model its project serves only at the
        // global location is refused before any reply, so the first event
        // says whether to go there instead.
        let mut events = self
            .gemini(base_url, auth.clone())?
            .stream(request.clone(), cancel.clone())
            .await?;
        let first = events.next().await;
        if let Some(Err(CoreError::Provider(refusal))) = &first
            && let Some(project_url) = key_project_base_url(&self.key_base_url, refusal)
        {
            self.remember_key_project(credential, project_url.clone());
            return self
                .gemini(project_url, auth)?
                .stream(request, cancel)
                .await;
        }
        Ok(Box::pin(futures::stream::iter(first).chain(events)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Json, Router,
        extract::State,
        http::{HeaderMap, header::CONTENT_TYPE},
        routing::post,
    };
    use haarness_core::{ProviderEvent, ProviderMessage};
    use parking_lot::Mutex;
    use serde_json::{Value, json};
    use tokio::net::TcpListener;

    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<(HeaderMap, Value)>>>);

    async fn openai_fixture(
        State(capture): State<Capture>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> ([(axum::http::HeaderName, &'static str); 1], String) {
        capture.0.lock().push((headers, body));
        (
            [(CONTENT_TYPE, "text/event-stream")],
            "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":1}}\n\ndata: [DONE]\n\n".into(),
        )
    }

    async fn vertex_fixture(
        State(capture): State<Capture>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> ([(axum::http::HeaderName, &'static str); 1], String) {
        capture.0.lock().push((headers, body));
        (
            [(CONTENT_TYPE, "text/event-stream")],
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"hello\"}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":2,\"candidatesTokenCount\":1}}\n\n".into(),
        )
    }

    fn instance(id: &str, base_url: String, token: &str) -> NativeInstance {
        NativeInstance {
            id: id.into(),
            name: id.into(),
            base_url,
            api_key: Some(token.into()),
            models: vec!["test-model".into()],
            discover_models: false,
            model_defaults: CompatibleModelDefaults {
                reasoning: Some(true),
                tools: Some(true),
                ..Default::default()
            },
            assume_authenticated: false,
            headers: ProviderHeaders::default(),
        }
    }

    fn request() -> ProviderRequest {
        ProviderRequest {
            model: "test-model".into(),
            system: "system".into(),
            messages: vec![ProviderMessage::Text {
                role: "user".into(),
                content: "hi".into(),
            }],
            tools: Vec::new(),
            reasoning_effort: None,
            parameters: haarness_core::RequestParameters::default(),
            output_schema: None,
        }
    }

    async fn collect_text(provider: &dyn ModelProvider) -> Vec<ProviderEvent> {
        collect_text_with(provider, request()).await
    }

    async fn collect_text_with(
        provider: &dyn ModelProvider,
        request: ProviderRequest,
    ) -> Vec<ProviderEvent> {
        provider
            .stream(request, CancellationToken::new())
            .await
            .unwrap()
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    }

    #[test]
    fn provider_specific_headers_preserve_custom_values() {
        let base = ProviderHeaders::parse(BTreeMap::from([("x-company".into(), "fixture".into())]))
            .unwrap();
        let headers = headers_with(&base, [("api-key", "secret".into())]).unwrap();
        assert_eq!(headers.map()["x-company"], "fixture");
        assert_eq!(headers.map()["api-key"], "secret");
    }

    #[test]
    fn deployments_named_after_a_new_model_get_its_reasoning() {
        let mut azure = instance("azure", "https://example.test".into(), "key");
        azure.model_defaults = CompatibleModelDefaults::default();
        azure.models = ["gpt-7", "o5-mini", "gpt-5.5", "team-deployment"]
            .map(str::to_owned)
            .to_vec();
        let models = AzureProvider::new(azure, None).info().models;
        let efforts = |id: &str| {
            let model = models.iter().find(|model| model.id == id).unwrap();
            (model.reasoning, model.reasoning_efforts.clone())
        };
        assert_eq!(
            efforts("gpt-7"),
            (
                true,
                ["low", "medium", "high", "xhigh", "max"]
                    .map(str::to_owned)
                    .to_vec()
            )
        );
        assert_eq!(
            efforts("o5-mini"),
            (true, ["low", "medium", "high"].map(str::to_owned).to_vec())
        );
        assert_eq!(
            efforts("gpt-5.5").1,
            ["none", "low", "medium", "high", "xhigh"]
        );
        assert_eq!(efforts("team-deployment"), (false, Vec::new()));
        // Unconfigured, the fallbacks are current models.
        let mut vertex = instance("google-vertex", "https://example.test".into(), "token");
        vertex.models.clear();
        let models = VertexProvider::new(vertex, None).info().models;
        assert_eq!(models[0].id, VERTEX_FALLBACK[0]);
        assert_eq!(models[0].id, "gemini-4-hydrogen");
        assert_eq!(
            models[0].reasoning_efforts,
            ["low", "medium", "high", "xhigh"]
        );
        assert_eq!(models[2].id, "gemini-4-carbon");
        assert_eq!(models[2].reasoning_efforts, ["low", "medium", "high"]);
    }

    #[test]
    fn copilot_catalog_routes_each_model_and_maps_capabilities() {
        let model = |entry: Value| copilot_model(&entry);
        assert!(
            model(serde_json::json!({"id":"messages-only","supported_endpoints":["/v1/messages"]}))
                .is_none()
        );
        assert!(
            model(serde_json::json!({"id":"off","policy":{"state":"disabled"}})).is_none(),
            "a model the account's policy turns off is not offered"
        );
        let (chat, wire) = model(serde_json::json!({
            "id":"gpt-5-test",
            "name":"GPT 5 Test",
            "supported_endpoints":["/chat/completions"],
            "capabilities":{
                "supports":{"vision":true,"tool_calls":true},
                "limits":{"max_context_window_tokens":200_000,"max_output_tokens":32_000}
            }
        }))
        .unwrap();
        assert_eq!(wire, CopilotWire::Chat);
        assert!(chat.reasoning);
        assert!(chat.images);
        assert_eq!(chat.context_window, Some(200_000));
        assert_eq!(chat.max_output_tokens, Some(32_000));
        let (both, wire) = model(serde_json::json!({
            "id":"claude-test",
            "supported_endpoints":["/v1/messages","/chat/completions"],
            "capabilities":{"supports":{"reasoning_effort":["low","high","max"]}}
        }))
        .unwrap();
        assert_eq!(wire, CopilotWire::Chat, "Chat Completions wins when listed");
        assert!(both.reasoning, "a listed effort means reasoning");
        assert_eq!(both.reasoning_efforts, ["low", "high", "max"]);
        let (responses, wire) = model(serde_json::json!({
            "id":"gpt-6-test",
            "supported_endpoints":["/responses","ws:/responses"],
            "capabilities":{"supports":{"reasoning_effort":["none","low","xhigh"]}}
        }))
        .unwrap();
        assert_eq!(wire, CopilotWire::Responses);
        assert_eq!(responses.reasoning_efforts, ["none", "low", "xhigh"]);
        let (unknown, wire) = model(serde_json::json!({
            "id":"gpt-4o",
            "capabilities":{"limits":{"max_context_window_tokens":0}}
        }))
        .unwrap();
        assert_eq!(
            wire,
            CopilotWire::Chat,
            "an entry without endpoints is a chat model"
        );
        assert_eq!(unknown.context_window, None, "a listed 0 is no window");
        // Copilot's own entry for GPT-4o (2026-12-21): a 128,000-token window
        // of which a prompt may take 64,000.
        let (limited, _) = model(serde_json::json!({
            "id":"gpt-4o-2024-11-20",
            "capabilities":{"type":"chat","limits":{
                "max_context_window_tokens":128_000,
                "max_output_tokens":16_384,
                "max_prompt_tokens":64_000
            }}
        }))
        .unwrap();
        assert_eq!(
            limited.context_window,
            Some(60_800 + 16_384),
            "the prompt limit, a twentieth below it, and the reply bound the usable window"
        );
        let (prompt_only, _) = model(serde_json::json!({
            "id":"gpt-4.1",
            "capabilities":{"limits":{"max_prompt_tokens":64_000}}
        }))
        .unwrap();
        assert_eq!(prompt_only.context_window, Some(60_800));
        let (roomy, _) = model(serde_json::json!({
            "id":"claude-test",
            "capabilities":{"limits":{
                "max_context_window_tokens":200_000,
                "max_output_tokens":32_000,
                "max_prompt_tokens":200_000
            }}
        }))
        .unwrap();
        assert_eq!(roomy.context_window, Some(200_000));
        // A newer version than any known reasons even when its entry is silent.
        let (newer, _) = model(serde_json::json!({"id":"gpt-7"})).unwrap();
        assert!(newer.reasoning);
        let (named, _) = model(serde_json::json!({"id":"oswald-chat"})).unwrap();
        assert!(
            !named.reasoning,
            "a name that merely starts with o is not the o-series"
        );

        let provider = CopilotProvider::new(
            instance("github-copilot", "https://example.test".into(), "token"),
            None,
        );
        assert_eq!(
            provider.request_headers(true, "user").unwrap().map()["copilot-vision-request"],
            "true"
        );
    }

    /// Copilot drops the signatures of Claude's thinking, so no note can be
    /// told there: once a request showed it, the model's next request through
    /// the provider streams its thinking at once, though each request makes
    /// a transport of its own.
    #[tokio::test]
    async fn copilot_remembers_that_it_sends_no_signatures() {
        async fn answer() -> ([(axum::http::HeaderName, &'static str); 1], String) {
            let body = [
                json!({"choices":[{"index":0,"delta":{"reasoning_text":"Checking."}}]}),
                json!({"choices":[{"index":0,"delta":{"content":"Done."},"finish_reason":"stop"}]}),
            ]
            .iter()
            .map(|chunk| format!("data: {chunk}\n\n"))
            .chain(["data: [DONE]\n\n".to_owned()])
            .collect();
            ([(CONTENT_TYPE, "text/event-stream")], body)
        }
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new().route("/chat/completions", post(answer)),
            )
            .await
            .unwrap()
        });
        let mut native = instance("github-copilot", format!("http://{address}"), "gh-token");
        native.models = vec!["claude-sonnet-5.5".into()];
        let provider = CopilotProvider::new(native, None);
        let mut waited = Vec::new();
        for _ in 0..2 {
            let events: Vec<_> = provider
                .stream(
                    ProviderRequest {
                        model: "claude-sonnet-5.5".into(),
                        system: "test".into(),
                        messages: vec![ProviderMessage::Text {
                            role: "user".into(),
                            content: "check".into(),
                        }],
                        tools: Vec::new(),
                        reasoning_effort: None,
                        parameters: haarness_core::RequestParameters::default(),
                        output_schema: None,
                    },
                    CancellationToken::new(),
                )
                .await
                .unwrap()
                .collect()
                .await;
            assert!(
                events.iter().any(|event| matches!(event, Ok(ProviderEvent::ReasoningDelta(text)) if text == "Checking.")),
                "{events:?}"
            );
            waited.push(
                events
                    .iter()
                    .any(|event| matches!(event, Ok(ProviderEvent::ContentStarted))),
            );
        }
        assert_eq!(waited, [true, false]);
    }

    async fn copilot_catalog(State(capture): State<Capture>, headers: HeaderMap) -> Json<Value> {
        capture.0.lock().push((headers, Value::Null));
        Json(serde_json::json!({"data":[
            {"id":"chat-model","supported_endpoints":["/chat/completions"]},
            {"id":"responses-model","supported_endpoints":["/responses"]}
        ]}))
    }

    async fn copilot_limited_catalog() -> Json<Value> {
        Json(serde_json::json!({"data":[{
            "id":"chat-model",
            "supported_endpoints":["/chat/completions"],
            "capabilities":{"limits":{"max_output_tokens":32_000}}
        }]}))
    }

    #[tokio::test]
    async fn a_copilot_output_limit_of_0_clears_the_limit_copilot_lists() {
        let capture = Capture::default();
        let router = Router::new()
            .route("/models", axum::routing::get(copilot_limited_catalog))
            .route("/chat/completions", post(openai_fixture))
            .with_state(capture.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let mut native = instance("github-copilot", format!("http://{address}"), "gh-token");
        native.discover_models = true;
        let listed = CopilotProvider::new(native.clone(), None)
            .discover_models()
            .await
            .info()
            .models[0]
            .max_output_tokens;
        assert_eq!(listed, Some(32_000));
        native.model_defaults.max_output_tokens = Some(0);
        let provider = CopilotProvider::new(native, None).discover_models().await;
        assert_eq!(provider.info().models[0].max_output_tokens, None);
        let mut chat = request();
        chat.model = "chat-model".into();
        collect_text_with(&provider, chat).await;
        let requests = capture.0.lock();
        assert!(
            requests[0].1.get("max_tokens").is_none(),
            "{:?}",
            requests[0].1
        );
    }

    async fn responses_fixture(
        State(capture): State<Capture>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> ([(axum::http::HeaderName, &'static str); 1], String) {
        capture.0.lock().push((headers, body));
        (
            [(CONTENT_TYPE, "text/event-stream")],
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hi from responses\"}\n\ndata: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":3,\"output_tokens\":2}}}\n\n".into(),
        )
    }

    #[tokio::test]
    async fn copilot_sends_responses_only_models_to_responses_and_tool_rounds_as_agent() {
        let capture = Capture::default();
        let router = Router::new()
            .route("/models", axum::routing::get(copilot_catalog))
            .route("/chat/completions", post(openai_fixture))
            .route("/responses", post(responses_fixture))
            .with_state(capture.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let mut native = instance("github-copilot", format!("http://{address}"), "gh-token");
        native.discover_models = true;
        let provider = CopilotProvider::new(native, None).discover_models().await;
        let ids: Vec<_> = provider
            .info()
            .models
            .into_iter()
            .map(|model| model.id)
            .collect();
        assert_eq!(ids, ["chat-model", "responses-model"]);

        let mut responses = request();
        responses.model = "responses-model".into();
        responses.messages.push(ProviderMessage::ToolResult {
            call_id: "call_1".into(),
            name: "read".into(),
            output: "done".into(),
            is_error: false,
            attachments: Vec::new(),
        });
        let events = provider
            .stream(responses, CancellationToken::new())
            .await
            .unwrap()
            .collect::<Vec<_>>()
            .await;
        assert!(
            matches!(&events[0], Ok(ProviderEvent::TextDelta(text)) if text == "hi from responses")
        );
        let mut chat = request();
        chat.model = "chat-model".into();
        let events = collect_text_with(&provider, chat).await;
        assert!(matches!(&events[0], ProviderEvent::TextDelta(text) if text == "hello"));

        let requests = capture.0.lock();
        let (headers, body) = &requests[1];
        assert_eq!(body["model"], "responses-model");
        assert!(body.get("input").is_some(), "the Responses body shape");
        assert_eq!(headers["authorization"], "Bearer gh-token");
        assert_eq!(headers["openai-intent"], "conversation-edits");
        assert_eq!(
            headers["x-initiator"], "agent",
            "a tool round is not a new premium request"
        );
        let (headers, body) = &requests[2];
        assert_eq!(body["model"], "chat-model");
        assert!(
            body.get("messages").is_some(),
            "the Chat Completions body shape"
        );
        assert_eq!(headers["x-initiator"], "user");
    }

    #[tokio::test]
    async fn azure_uses_api_key_header_and_openai_stream_mapping() {
        let capture = Capture::default();
        let router = Router::new()
            .route("/chat/completions", post(openai_fixture))
            .with_state(capture.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let provider = AzureProvider::new(
            instance("azure", format!("http://{address}"), "azure-secret"),
            None,
        );
        let events = collect_text(&provider).await;
        assert!(matches!(&events[0], ProviderEvent::TextDelta(text) if text == "hello"));
        let requests = capture.0.lock();
        assert_eq!(requests[0].0["api-key"], "azure-secret");
        assert!(!requests[0].0.contains_key("authorization"));
        assert_eq!(requests[0].1["model"], "test-model");
    }

    #[tokio::test]
    async fn an_azure_output_limit_of_0_lists_none_and_sends_none() {
        let capture = Capture::default();
        let router = Router::new()
            .route("/chat/completions", post(openai_fixture))
            .with_state(capture.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let mut azure = instance("azure", format!("http://{address}"), "azure-secret");
        // A deployment the catalog gives an output limit.
        azure.models = vec!["gpt-5.4".into()];
        let listed = AzureProvider::new(azure.clone(), None).info().models[0].max_output_tokens;
        assert!(listed.is_some_and(|limit| limit > 0), "{listed:?}");
        azure.model_defaults.max_output_tokens = Some(0);
        let provider = AzureProvider::new(azure, None);
        assert_eq!(provider.info().models[0].max_output_tokens, None);
        let mut request = request();
        request.model = "gpt-5.4".into();
        collect_text_with(&provider, request).await;
        let requests = capture.0.lock();
        assert!(
            requests[0].1.get("max_tokens").is_none(),
            "{:?}",
            requests[0].1
        );
    }

    #[tokio::test]
    async fn copilot_adds_upstream_headers_and_maps_openai_stream() {
        let capture = Capture::default();
        let router = Router::new()
            .route("/chat/completions", post(openai_fixture))
            .with_state(capture.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let provider = CopilotProvider::new(
            instance(
                "github-copilot",
                format!("http://{address}"),
                "github-token",
            ),
            None,
        );
        let events = collect_text(&provider).await;
        assert!(matches!(&events[0], ProviderEvent::TextDelta(text) if text == "hello"));
        let requests = capture.0.lock();
        assert_eq!(requests[0].0["authorization"], "Bearer github-token");
        assert_eq!(requests[0].0["x-github-api-version"], "2026-08-01");
        assert_eq!(requests[0].0["openai-intent"], "conversation-edits");
        assert_eq!(requests[0].0["x-initiator"], "user");
    }

    /// Copilot streams Claude's and Kimi's thinking as `reasoning_text`.
    async fn copilot_reasoning_fixture(
        State(capture): State<Capture>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> ([(axum::http::HeaderName, &'static str); 1], String) {
        capture.0.lock().push((headers, body));
        (
            [(CONTENT_TYPE, "text/event-stream")],
            "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"reasoning_text\":\"17 times 23 \"}}]}\n\ndata: {\"choices\":[{\"delta\":{\"reasoning_text\":\"is 391.\",\"reasoning_opaque\":\"sig\"}}]}\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"391\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n".into(),
        )
    }

    #[tokio::test]
    async fn copilot_shows_reasoning_streamed_as_reasoning_text() {
        let capture = Capture::default();
        let router = Router::new()
            .route("/chat/completions", post(copilot_reasoning_fixture))
            .with_state(capture.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let provider = CopilotProvider::new(
            instance("github-copilot", format!("http://{address}"), "token"),
            None,
        );
        let events = collect_text(&provider).await;
        let reasoning: String = events
            .iter()
            .filter_map(|event| match event {
                ProviderEvent::ReasoningDelta(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(reasoning, "17 times 23 is 391.");
        assert!(
            events
                .iter()
                .any(|event| matches!(event, ProviderEvent::TextDelta(text) if text == "391"))
        );
    }

    /// Streams reasoning in `reasoning`, as vLLM does, then calls `read`.
    async fn reasoning_fixture(
        State(capture): State<Capture>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> ([(axum::http::HeaderName, &'static str); 1], String) {
        capture.0.lock().push((headers, body));
        (
            [(CONTENT_TYPE, "text/event-stream")],
            "data: {\"choices\":[{\"delta\":{\"reasoning\":\"Look first.\"}}]}\n\ndata: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_a\",\"function\":{\"name\":\"read\",\"arguments\":\"{}\"}}]}}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n".into(),
        )
    }

    #[tokio::test]
    async fn azure_and_copilot_never_get_reasoning_sent_back() {
        let capture = Capture::default();
        let router = Router::new()
            .route("/chat/completions", post(reasoning_fixture))
            .with_state(capture.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let base = format!("http://{address}");
        let providers: Vec<(&str, Box<dyn ModelProvider>)> = vec![
            (
                "azure",
                Box::new(AzureProvider::new(
                    instance("azure", base.clone(), "key"),
                    None,
                )),
            ),
            (
                "github-copilot",
                Box::new(CopilotProvider::new(
                    instance("github-copilot", base, "token"),
                    None,
                )),
            ),
        ];
        for (id, provider) in providers {
            let events = collect_text(provider.as_ref()).await;
            let metadata = events.iter().find_map(|event| match event {
                ProviderEvent::ToolCall {
                    provider_metadata, ..
                } => Some(provider_metadata.clone()),
                _ => None,
            });
            assert_eq!(
                metadata,
                Some(Value::Null),
                "{id} keeps no reasoning to send back"
            );
            // Even a call tagged as its own carries no reasoning field back.
            let mut history = request();
            history.messages.extend([
                ProviderMessage::ToolCall {
                    call_id: "call_a".into(),
                    name: "read".into(),
                    arguments: serde_json::json!({}),
                    provider_metadata: serde_json::json!({"reasoning": "Look first.", "reasoning_provider": id}),
                },
                ProviderMessage::ToolResult {
                    call_id: "call_a".into(),
                    name: "read".into(),
                    output: "contents".into(),
                    is_error: false,
                    attachments: Vec::new(),
                },
            ]);
            provider
                .stream(history, CancellationToken::new())
                .await
                .unwrap()
                .collect::<Vec<_>>()
                .await;
            let body = capture.0.lock().last().unwrap().1.clone();
            let assistant = &body["messages"][2];
            assert_eq!(assistant["tool_calls"][0]["id"], "call_a", "{id}: {body}");
            assert!(assistant.get("reasoning").is_none(), "{id}: {assistant}");
            assert!(
                assistant.get("reasoning_content").is_none(),
                "{id}: {assistant}"
            );
        }
    }

    #[tokio::test]
    async fn vertex_uses_bearer_auth_and_native_gemini_stream_mapping() {
        let capture = Capture::default();
        let router = Router::new()
            .route(
                "/models/test-model:streamGenerateContent",
                post(vertex_fixture),
            )
            .with_state(capture.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let provider = VertexProvider::new(
            instance("google-vertex", format!("http://{address}"), "google-token"),
            None,
        );
        let events = collect_text(&provider).await;
        assert!(matches!(&events[0], ProviderEvent::TextDelta(text) if text == "hello"));
        let requests = capture.0.lock();
        assert_eq!(requests[0].0["authorization"], "Bearer google-token");
        assert!(!requests[0].0.contains_key("x-goog-api-key"));
        assert_eq!(requests[0].1["contents"][0]["parts"][0]["text"], "hi");
    }

    #[tokio::test]
    async fn vertex_sends_api_keys_in_the_google_key_header() {
        let capture = Capture::default();
        let router = Router::new()
            .route(
                "/models/test-model:streamGenerateContent",
                post(vertex_fixture),
            )
            .with_state(capture.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        for key in ["AQ.bound-key", "AIzaclassic-key"] {
            let provider = VertexProvider::new(
                instance("google-vertex", format!("http://{address}"), key),
                None,
            );
            let events = collect_text(&provider).await;
            assert!(matches!(&events[0], ProviderEvent::TextDelta(text) if text == "hello"));
        }
        let requests = capture.0.lock();
        assert_eq!(requests[0].0["x-goog-api-key"], "AQ.bound-key");
        assert_eq!(requests[1].0["x-goog-api-key"], "AIzaclassic-key");
        assert!(
            requests
                .iter()
                .all(|(headers, _)| !headers.contains_key("authorization"))
        );
    }

    #[test]
    fn a_key_project_is_read_from_googles_refusal_at_a_regional_location() {
        let base = "https://aiplatform.googleapis.com/v1/publishers/google";
        let refusal = "HTTP 404 Not Found: Publisher model `projects/23528774258/locations/asia-southeast1/publishers/google/models/gemini-4-neon` was not found or your project does not have access to it.";
        assert_eq!(
            key_project_base_url(base, refusal).as_deref(),
            Some(
                "https://aiplatform.googleapis.com/v1/projects/23528774258/locations/global/publishers/google"
            )
        );
        // Not found at the global location too: the model is not served.
        assert_eq!(
            key_project_base_url(
                base,
                "Publisher model `projects/23528774258/locations/global/publishers/google/models/gemini-9` was not found"
            ),
            None
        );
        assert_eq!(key_project_base_url(base, "HTTP 404 Not Found"), None);
        assert_eq!(
            key_project_base_url(
                base,
                "Publisher model `projects/a b/locations/us-east1/publishers/google/models/x` was not found"
            ),
            None
        );
    }

    /// A key-only Vertex stand-in: the endpoint without a project answers
    /// from a regional location that lacks `gemini-4-neon`; the project's
    /// global location serves it.
    async fn regional_key_fixture() -> (String, Capture) {
        async fn regional(
            State(capture): State<Capture>,
            headers: HeaderMap,
            Json(body): Json<Value>,
        ) -> (axum::http::StatusCode, Json<Value>) {
            capture.0.lock().push((headers, body));
            (
                axum::http::StatusCode::NOT_FOUND,
                Json(
                    json!({"error": {"code": 404, "message": "Publisher model `projects/235/locations/asia-southeast1/publishers/google/models/gemini-4-neon` was not found or your project does not have access to it.", "status": "NOT_FOUND"}}),
                ),
            )
        }
        async fn counted(
            State(capture): State<Capture>,
            headers: HeaderMap,
            Json(body): Json<Value>,
        ) -> Json<Value> {
            capture.0.lock().push((headers, body));
            Json(json!({"totalTokens": 1}))
        }
        let capture = Capture::default();
        let router = Router::new()
            .route(
                "/v1/publishers/google/models/gemini-4-neon:streamGenerateContent",
                post(regional),
            )
            .route(
                "/v1/publishers/google/models/gemini-4-neon:countTokens",
                post(regional),
            )
            .route(
                "/v1/projects/235/locations/global/publishers/google/models/gemini-4-neon:streamGenerateContent",
                post(vertex_fixture),
            )
            .route(
                "/v1/projects/235/locations/global/publishers/google/models/gemini-4-neon:countTokens",
                post(counted),
            )
            .with_state(capture.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        (format!("http://{address}/v1/publishers/google"), capture)
    }

    #[tokio::test]
    async fn a_key_goes_to_its_projects_global_location_for_a_model_its_region_lacks() {
        let (key_base_url, capture) = regional_key_fixture().await;
        let mut vertex = instance("google-vertex", String::new(), "AQ.bound-key");
        vertex.models = vec!["gemini-4-neon".into()];
        let provider = VertexProvider::new(vertex, None).with_key_base_url(key_base_url);
        let neon = || ProviderRequest {
            model: "gemini-4-neon".into(),
            ..request()
        };
        let events = collect_text_with(&provider, neon()).await;
        assert!(matches!(&events[0], ProviderEvent::TextDelta(text) if text == "hello"));
        assert_eq!(capture.0.lock().len(), 2);
        // The project is remembered: the next chat goes there at once.
        let events = collect_text_with(&provider, neon()).await;
        assert!(matches!(&events[0], ProviderEvent::TextDelta(text) if text == "hello"));
        let requests = capture.0.lock();
        assert_eq!(requests.len(), 3);
        assert!(
            requests
                .iter()
                .all(|(headers, _)| headers["x-goog-api-key"] == "AQ.bound-key")
        );
    }

    #[tokio::test]
    async fn a_pasted_key_is_checked_at_its_projects_global_location_when_its_region_lacks_the_model()
     {
        let (key_base_url, capture) = regional_key_fixture().await;
        let mut vertex = instance("google-vertex", String::new(), "unused");
        vertex.api_key = None;
        vertex.models = vec!["gemini-4-neon".into()];
        let provider = VertexProvider::new(vertex, None).with_key_base_url(key_base_url);
        assert_eq!(
            provider.check_api_key("AQ.bound-key").await,
            KeyCheck::Accepted
        );
        // Counted where the key was refused, again to read the project, then
        // at the project's global location.
        assert_eq!(capture.0.lock().len(), 3);
    }

    #[tokio::test]
    async fn vertex_checks_a_pasted_key_by_counting_tokens() {
        async fn count_tokens(
            State(capture): State<Capture>,
            headers: HeaderMap,
            Json(body): Json<Value>,
        ) -> (axum::http::StatusCode, Json<Value>) {
            let known = headers
                .get("x-goog-api-key")
                .is_some_and(|key| key == "AQ.known-key");
            capture.0.lock().push((headers, body));
            if known {
                (axum::http::StatusCode::OK, Json(json!({"totalTokens": 1})))
            } else {
                (
                    axum::http::StatusCode::UNAUTHORIZED,
                    Json(
                        json!({"error": {"code": 401, "message": "API key not valid. Please pass a valid API key.", "status": "UNAUTHENTICATED"}}),
                    ),
                )
            }
        }
        let capture = Capture::default();
        let router = Router::new()
            .route("/models/test-model:countTokens", post(count_tokens))
            .with_state(capture.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let mut instance = instance("google-vertex", format!("http://{address}"), "unused");
        instance.api_key = None;
        let provider = VertexProvider::new(instance, None);
        assert_eq!(
            provider.check_api_key(" AQ.known-key\n").await,
            KeyCheck::Accepted
        );
        // A refusal from a host that is not Google's own leaves the key
        // unchecked rather than rejected.
        assert!(matches!(
            provider.check_api_key("AIzaunknown").await,
            KeyCheck::Unchecked(reason) if reason.contains("HTTP 401")
        ));
        let requests = capture.0.lock();
        assert_eq!(requests[0].1["contents"][0]["parts"][0]["text"], "hi");
        assert_eq!(requests[1].0["x-goog-api-key"], "AIzaunknown");
        assert!(!requests[1].0.contains_key("authorization"));
    }

    #[tokio::test]
    async fn vertex_cannot_check_an_access_token_without_a_project() {
        let provider =
            VertexProvider::new(instance("google-vertex", String::new(), "unused"), None);
        assert_eq!(
            provider.check_api_key("ya29.access-token").await,
            KeyCheck::Unsupported
        );
    }

    #[test]
    fn google_words_for_an_unaccepted_key_are_recognised() {
        assert!(google_refuses_keys(
            "API keys are not supported by this API. Expected OAuth2 access token or other authentication credentials that assert a principal. See https://cloud.google.com/docs/authentication"
        ));
        assert!(!google_refuses_keys(
            "API key not valid. Please pass a valid API key"
        ));
    }

    #[test]
    fn vertex_projects_default_to_the_global_endpoint() {
        assert_eq!(
            vertex_project_url("demo", VERTEX_DEFAULT_LOCATION),
            "https://aiplatform.googleapis.com/v1/projects/demo/locations/global/publishers/google"
        );
        assert_eq!(
            vertex_project_url("demo", "europe-west4"),
            "https://europe-west4-aiplatform.googleapis.com/v1/projects/demo/locations/europe-west4/publishers/google"
        );
    }

    #[test]
    fn google_api_keys_are_told_from_access_tokens() {
        assert!(is_google_api_key("AQ.bound-key"));
        assert!(is_google_api_key("AIzaclassic-key"));
        assert!(!is_google_api_key("ya29.access-token"));
    }
}

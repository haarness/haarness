//! Native provider adapters. Provider wire payloads never escape this crate.

mod anthropic;
pub mod auth;
mod aws_config;
mod aws_event_stream;
mod bedrock;
pub mod catalog;
mod claude_output;
mod cloud;
#[cfg(test)]
mod compatibility_tests;
pub mod connect;
pub mod endpoint;
mod gemini;
mod haarness_cloud;
mod key_check;
mod live_models;
#[cfg(test)]
mod log_capture;
mod media;
mod model_order;
mod notes;
mod ollama;
mod openai;
mod openai_compatible;
mod sse;
mod test_echo;
mod tool_ids;
mod tool_schema;

pub use anthropic::AnthropicProvider;
pub use auth::{
    CopilotOAuthClient, Credential, CredentialStore, OpenAiOAuthClient, XaiOAuthClient,
};
pub use bedrock::BedrockProvider;
pub use cloud::{AzureProvider, CopilotProvider, VertexProvider};
pub use endpoint::ends_with_version;
pub use gemini::GeminiProvider;
pub use openai::OpenAiProvider;
pub use openai_compatible::{
    CompatibleInstance, CompatibleModelDefaults, OpenAiCompatibleProvider,
};

use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

use haarness_core::{ModelProvider, ProviderRegistry, StreamLimits};
use haarness_protocol::ProviderInfo;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

/// Validated request headers shared by every configurable provider transport.
/// The wrapper deliberately has no `Debug` implementation so credentials in
/// headers are not accidentally emitted by diagnostics.
#[derive(Clone, Default)]
pub struct ProviderHeaders(HeaderMap);

impl ProviderHeaders {
    pub fn parse(headers: BTreeMap<String, String>) -> Result<Self, String> {
        let mut parsed = HeaderMap::new();
        for (name, value) in headers {
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|error| format!("invalid header name {name}: {error}"))?;
            let value = HeaderValue::from_str(&value)
                .map_err(|error| format!("invalid value for header {name}: {error}"))?;
            parsed.insert(name, value);
        }
        Ok(Self(parsed))
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn map(&self) -> HeaderMap {
        self.0.clone()
    }
}

/// Who can read a provider's prompt cache, as a digest of its endpoint,
/// credential and configured headers (which can carry a credential too), so
/// requests for different accounts never group and no secret leaves the
/// provider.
pub(crate) fn prompt_cache_scope(
    endpoint: &str,
    credential: Option<&str>,
    headers: &ProviderHeaders,
) -> String {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    use sha2::{Digest as _, Sha256};
    let mut digest = Sha256::new();
    let mut part = |bytes: &[u8]| {
        digest.update((bytes.len() as u64).to_le_bytes());
        digest.update(bytes);
    };
    part(endpoint.as_bytes());
    part(credential.unwrap_or_default().as_bytes());
    for (name, value) in &headers.0 {
        part(name.as_str().as_bytes());
        part(value.as_bytes());
    }
    URL_SAFE_NO_PAD.encode(digest.finalize())
}

/// Merge hook-supplied request headers (`chat.headers`) into a transport
/// header map. Invalid names or values are skipped, not fatal.
pub(crate) fn apply_request_headers(headers: &mut HeaderMap, extra: &BTreeMap<String, String>) {
    for (name, value) in extra {
        match (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(value),
        ) {
            (Ok(name), Ok(value)) => {
                headers.insert(name, value);
            }
            _ => tracing::warn!(
                header = name,
                "ignoring invalid hook-supplied request header"
            ),
        }
    }
}

/// Keep only short identifier-like values, so a log line never carries free
/// text from the wire.
fn identifier(value: &str) -> Option<String> {
    (!value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':')))
    .then(|| value.to_owned())
}

/// The response headers that name a request, in the order they are tried:
/// Anthropic's `request-id`, Azure OpenAI's `apim-request-id` (its id for
/// troubleshooting, sent beside an `x-request-id`), the `x-request-id` of
/// OpenAI, Haarness Cloud and most gateways, AWS's, Google's and GitHub
/// Copilot's. Only these exact names are read, never a header that could
/// carry a credential.
const REQUEST_ID_HEADERS: [&str; 9] = [
    "request-id",
    "apim-request-id",
    "x-request-id",
    "anthropic-request-id",
    "x-amzn-requestid",
    "x-amz-request-id",
    "x-goog-request-id",
    "x-github-request-id",
    "apigw-requestid",
];

/// The provider's own id for one request, from its response headers: the
/// first of [`REQUEST_ID_HEADERS`] whose value is a plain identifier.
pub(crate) fn request_id(headers: &HeaderMap) -> Option<String> {
    REQUEST_ID_HEADERS
        .iter()
        .find_map(|name| headers.get(*name)?.to_str().ok().and_then(identifier))
}

/// Where one model request went and the id its provider answered with, for
/// the daemon log: a failure names them, so it can be found in the
/// provider's own records or in Haarness Cloud's. Only the log carries
/// them; the error people see stays as it is. Clones share whether the
/// reply finished.
#[derive(Clone)]
pub(crate) struct RequestTrace {
    host: Option<String>,
    id: Option<String>,
    finished: Arc<std::sync::atomic::AtomicBool>,
    /// How the request went below the provider's base URL, where the
    /// person can set that: a redirect it did not follow then names the
    /// base URL that would reach the same API there (see
    /// [`sse::Unfollowed`]).
    pub(crate) route: Option<sse::Route<'static>>,
}

impl RequestTrace {
    pub(crate) fn of(response: &reqwest::Response) -> Self {
        Self {
            host: response.url().host_str().map(str::to_owned),
            id: request_id(response.headers()),
            finished: Arc::default(),
            route: None,
        }
    }

    /// This trace, for a request that went below the provider's base URL
    /// by `route` (see [`RequestTrace::route`]).
    pub(crate) fn below_base(mut self, route: Option<sse::Route<'static>>) -> Self {
        self.route = route;
        self
    }

    pub(crate) fn id(&self) -> Option<&str> {
        self.id.as_deref()
    }

    /// The provider said its reply is complete (a finish reason, a stop
    /// event): a connection that breaks or goes silent after this loses
    /// nothing, and the turn keeps the reply.
    pub(crate) fn mark_finished(&self) {
        self.finished
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// The provider answered the request with `status` instead of a reply.
    pub(crate) fn refused(&self, status: reqwest::StatusCode) {
        tracing::warn!(
            status = status.as_u16(),
            host = self.host.as_deref().unwrap_or("unknown"),
            request_id = self.id().unwrap_or("unknown"),
            "provider refused the request"
        );
    }

    /// The reader of the reply's stream failed: its connection broke off or
    /// went silent, or what it carried could not be read. A cut after the
    /// reply finished loses nothing, since the turn keeps the reply as it
    /// is, and logs nothing.
    pub(crate) fn cut_off(&self, error: &haarness_core::CoreError) {
        if self.finished.load(std::sync::atomic::Ordering::Relaxed)
            && haarness_core::is_stream_cut(error)
        {
            return;
        }
        self.failed(error);
    }

    /// The reply failed part way: the provider sent an error in its stream,
    /// even one after its finish (a Haarness router's word that the model
    /// behind it fell silent reads like a cut, but the turn does not keep
    /// the reply for it), or the stream broke off or went silent. A stop is
    /// no failure and logs nothing.
    pub(crate) fn failed(&self, error: &haarness_core::CoreError) {
        if matches!(error, haarness_core::CoreError::Cancelled) {
            return;
        }
        tracing::warn!(
            host = self.host.as_deref().unwrap_or("unknown"),
            request_id = self.id().unwrap_or("unknown"),
            "provider's reply failed part way"
        );
    }
}

/// Say in the daemon log which response a provider's safety check stopped,
/// with the ids the provider can look it up by. Other finishes log nothing.
pub(crate) fn log_blocked_finish(
    provider: &str,
    reason: &str,
    request: Option<&str>,
    response: Option<&str>,
) {
    if matches!(
        haarness_core::ProviderEvent::finish_error(reason),
        Some(haarness_core::CoreError::ProviderBlocked(_))
    ) {
        tracing::warn!(
            provider,
            stop_reason = identifier(reason).as_deref().unwrap_or("other"),
            request_id = request.and_then(identifier).as_deref().unwrap_or("unknown"),
            response_id = response
                .and_then(identifier)
                .as_deref()
                .unwrap_or("unknown"),
            "provider safety check stopped the response"
        );
    }
}

/// Configuration for a custom provider that uses one of Haarness's native
/// Anthropic Messages or Gemini GenerateContent transports.
#[derive(Clone)]
pub struct NativeInstance {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub api_key: Option<String>,
    pub models: Vec<String>,
    pub discover_models: bool,
    pub model_defaults: CompatibleModelDefaults,
    pub assume_authenticated: bool,
    pub headers: ProviderHeaders,
}

/// Configurable wire transports. These are protocol names, not vendor
/// identities: a self-hosted gateway can expose any supported wire format.
#[derive(Clone)]
pub enum ProviderInstance {
    OpenAiChatCompletions(CompatibleInstance),
    AnthropicMessages(NativeInstance),
    GeminiGenerateContent(NativeInstance),
    AzureOpenAi(NativeInstance),
    GoogleVertex(NativeInstance),
    GithubCopilot(NativeInstance),
    AmazonBedrock(NativeInstance),
}

impl ProviderInstance {
    /// Where its requests go.
    #[must_use]
    pub fn base_url(&self) -> &str {
        match self {
            Self::OpenAiChatCompletions(instance) => &instance.base_url,
            Self::AnthropicMessages(instance)
            | Self::GeminiGenerateContent(instance)
            | Self::AzureOpenAi(instance)
            | Self::GoogleVertex(instance)
            | Self::GithubCopilot(instance)
            | Self::AmazonBedrock(instance) => &instance.base_url,
        }
    }

    #[must_use]
    pub fn id(&self) -> &str {
        match self {
            Self::OpenAiChatCompletions(instance) => &instance.id,
            Self::AnthropicMessages(instance) | Self::GeminiGenerateContent(instance) => {
                &instance.id
            }
            Self::AzureOpenAi(instance)
            | Self::GoogleVertex(instance)
            | Self::GithubCopilot(instance)
            | Self::AmazonBedrock(instance) => &instance.id,
        }
    }
}

/// Which configured providers a project's configuration defines, and what
/// keeps them from credentials of other addresses. A project may define a
/// provider under any id and at any address, while keys are saved under the
/// id, so such a provider is sent a saved key only when it was saved for the
/// provider's own address (see [`auth::key_address`]), checked at every
/// request, and its requests follow a redirect only where that key may go:
/// the HTTP client drops only `Authorization` on the way to another server,
/// not the `x-api-key`, `x-goog-api-key` or `api-key` other wires carry
/// their key in.
#[derive(Clone, Debug, Default)]
pub struct CredentialFence {
    /// Providers a project defines.
    pub project: std::collections::HashSet<String>,
    /// Providers that may not use this computer's sign-in to a cloud: the
    /// `gcloud` access token, the Azure CLI's, or the AWS setup's keys and
    /// `AWS_BEARER_TOKEN_BEDROCK`.
    pub no_ambient: std::collections::HashSet<String>,
    /// Providers of `project` whose saved key is for another address and
    /// that have no key of their own, with what a chat on one says instead
    /// of going out without a key.
    pub withheld: HashMap<String, String>,
}

/// The HTTP client of a provider a project defines at `base_url`: it
/// follows a redirect only to where a key saved for that address may go (see
/// [`auth::address_covers`]), or to the same place over https. One that
/// leads elsewhere comes back as the answer.
fn covered_redirect_client(base_url: &str) -> reqwest::Client {
    let base = auth::key_address(base_url);
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::custom(move |attempt| {
            let covered = base
                .as_deref()
                .is_some_and(|base| redirect_covered(base, attempt.url()));
            if !covered {
                attempt.stop()
            } else if attempt.previous().len() > 10 {
                attempt.error("too many redirects")
            } else {
                attempt.follow()
            }
        }))
        .build()
        .unwrap_or_default()
}

/// Whether a redirect to `next` stays where a key saved for `base` (see
/// [`auth::key_address`]) may go: at that address or below it, or the same
/// over https on the same host (the default port for each, or the same one).
fn redirect_covered(base: &str, next: &url::Url) -> bool {
    if auth::address_covers(base, next.as_str()) {
        return true;
    }
    let Ok(mut secure) = url::Url::parse(base) else {
        return false;
    };
    if secure.scheme() != "http" || next.scheme() != "https" {
        return false;
    }
    let port = secure.port();
    if secure.set_scheme("https").is_err() || secure.set_port(port).is_err() {
        return false;
    }
    auth::address_covers(secure.as_str().trim_end_matches('/'), next.as_str())
}

/// A provider a project defines whose saved key is for another address: a
/// chat on it fails before anything is sent, saying why, until a key is
/// saved for its own address (or the saved one is removed).
struct Withheld {
    inner: Arc<dyn ModelProvider>,
    store: Arc<CredentialStore>,
    id: String,
    base_url: String,
    notice: String,
}

impl Withheld {
    fn holds(&self) -> bool {
        let saved = |store: &CredentialStore| store.get(&self.id).ok().flatten().is_some();
        saved(&self.store) && !saved(&self.store.for_address(&self.base_url))
    }
}

#[async_trait::async_trait]
impl ModelProvider for Withheld {
    fn id(&self) -> &str {
        self.inner.id()
    }
    fn info(&self) -> ProviderInfo {
        self.inner.info()
    }
    fn prepare_side_question(&self, request: &mut haarness_core::ProviderRequest) {
        self.inner.prepare_side_question(request);
    }
    async fn refresh_models(&self, force: bool) {
        self.inner.refresh_models(force).await;
    }
    fn can_pay(&self) -> bool {
        self.inner.can_pay()
    }
    async fn check_api_key(&self, key: &str) -> haarness_core::KeyCheck {
        self.inner.check_api_key(key).await
    }
    fn explicit_prompt_cache_scope(&self, model: &str) -> Option<String> {
        self.inner.explicit_prompt_cache_scope(model)
    }
    fn image_limits(&self, model: &str) -> haarness_core::ImageLimits {
        self.inner.image_limits(model)
    }
    async fn stream(
        &self,
        request: haarness_core::ProviderRequest,
        cancel: tokio_util::sync::CancellationToken,
    ) -> haarness_core::CoreResult<haarness_core::ProviderStream> {
        if self.holds() {
            return Err(haarness_core::CoreError::ProviderUnavailable(
                self.notice.clone(),
            ));
        }
        self.inner.stream(request, cancel).await
    }
}

/// Whether `url` is the cloud's own address for `protocol`, the only kind of
/// address a provider a project defines may send this computer's sign-in to
/// that cloud: https to Google's Vertex AI (`*.googleapis.com`,
/// `*.vertexai.goog`), to Amazon Bedrock itself (`bedrock-runtime.<region>`,
/// `bedrock.<region>` and their FIPS and VPC endpoints under
/// `amazonaws.com`), or to Azure's AI services. Other names of those clouds
/// can lead to servers their customers run (`*.execute-api.amazonaws.com`,
/// `*.cloudapp.azure.com`). Every other protocol uses no such sign-in.
#[must_use]
pub fn own_cloud_address(protocol: CompatibleProtocol, url: &str) -> bool {
    let Ok(url) = url::Url::parse(url.trim()) else {
        return false;
    };
    let Some(host) = url.host_str().filter(|_| url.scheme() == "https") else {
        return false;
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    match protocol {
        CompatibleProtocol::GoogleVertex => {
            host.ends_with(".googleapis.com") || host.ends_with(".vertexai.goog")
        }
        CompatibleProtocol::AmazonBedrock => {
            let Some(name) = host
                .strip_suffix(".amazonaws.com")
                .or_else(|| host.strip_suffix(".amazonaws.com.cn"))
            else {
                return false;
            };
            let labels: Vec<&str> = name.split('.').collect();
            // `bedrock-runtime.us-east-1`, or a VPC endpoint's
            // `vpce-….bedrock-runtime.us-east-1.vpce`.
            let (service, region) = match labels.as_slice() {
                [service, region] => (*service, *region),
                [endpoint, service, region, "vpce"] if endpoint.starts_with("vpce-") => {
                    (*service, *region)
                }
                _ => return false,
            };
            region_shaped(region)
                && matches!(
                    service,
                    "bedrock" | "bedrock-runtime" | "bedrock-fips" | "bedrock-runtime-fips"
                )
        }
        CompatibleProtocol::AzureOpenAi => [
            ".openai.azure.com",
            ".cognitiveservices.azure.com",
            ".services.ai.azure.com",
            ".openai.azure.us",
            ".cognitiveservices.azure.us",
            ".openai.azure.cn",
            ".cognitiveservices.azure.cn",
        ]
        .iter()
        .any(|suffix| host.ends_with(suffix)),
        CompatibleProtocol::OpenAiChatCompletions
        | CompatibleProtocol::AnthropicMessages
        | CompatibleProtocol::GeminiGenerateContent
        | CompatibleProtocol::GithubCopilot => false,
    }
}

/// Whether `label` reads as an AWS region (`us-east-1`, `us-gov-west-1`,
/// `cn-north-1`), not as a bucket's or a customer's name.
fn region_shaped(label: &str) -> bool {
    let parts: Vec<&str> = label.split('-').collect();
    parts.len() >= 3
        && parts[0].len() == 2
        && parts[..parts.len() - 1]
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_lowercase()))
        && parts[parts.len() - 1]
            .bytes()
            .all(|byte| byte.is_ascii_digit())
        && !parts[parts.len() - 1].is_empty()
}

#[derive(Default)]
pub struct NativeProviderRegistry {
    providers: HashMap<String, Arc<dyn ModelProvider>>,
}

impl NativeProviderRegistry {
    /// Discovery backed by the live owner-only credential store, so providers
    /// observe sign-ins and sign-outs without a server restart and persist
    /// refreshed subscription tokens safely. Covers every supported custom wire
    /// protocol; remote model discovery runs concurrently, so several slow or
    /// unreachable endpoints cost one timeout, not N.
    pub async fn discover_with_providers_and_store(
        instances: Vec<ProviderInstance>,
        disabled: &std::collections::HashSet<String>,
        credential_store: Arc<CredentialStore>,
        fence: &CredentialFence,
    ) -> Self {
        let registry =
            Self::with_providers_and_store(instances, disabled, credential_store, fence).await;
        futures::future::join_all(
            registry
                .providers
                .values()
                .map(|provider| provider.refresh_models(true)),
        )
        .await;
        registry
    }

    /// [`Self::discover_with_providers_and_store`] without the live model
    /// lists: a server fetches them once it can answer (see
    /// `haarness_server::models`), so a provider that is slow to say what it
    /// offers never holds its start.
    pub async fn with_providers_and_store(
        instances: Vec<ProviderInstance>,
        disabled: &std::collections::HashSet<String>,
        credential_store: Arc<CredentialStore>,
        fence: &CredentialFence,
    ) -> Self {
        let mut registry = Self::default();
        let auth_store = Some(credential_store.clone());
        let openai = OpenAiProvider::from_environment().with_auth_store(auth_store.clone());
        let anthropic = AnthropicProvider::from_environment().with_auth_store(auth_store.clone());
        let gemini = GeminiProvider::from_environment().with_auth_store(auth_store.clone());
        let copilot = CopilotProvider::from_environment(auth_store.clone());
        let locals = detect_local_runtimes(disabled).await;
        if !disabled.contains("openai") {
            registry.insert(Arc::new(openai));
        }
        if !disabled.contains("haarness") {
            if let Some(provider) = haarness_cloud::HaarnessCloudProvider::from_environment() {
                registry.insert(Arc::new(provider));
            }
        }
        if !disabled.contains("anthropic") {
            registry.insert(Arc::new(anthropic));
        }
        if !disabled.contains("gemini") {
            registry.insert(Arc::new(gemini));
        }
        if !disabled.contains("azure") {
            registry.insert(Arc::new(AzureProvider::from_environment(
                auth_store.clone(),
            )));
        }
        if !disabled.contains("google-vertex") {
            registry.insert(Arc::new(VertexProvider::from_environment(
                auth_store.clone(),
            )));
        }
        if !disabled.contains("github-copilot") {
            registry.insert(Arc::new(copilot));
        }
        if !disabled.contains("amazon-bedrock") {
            registry.insert(Arc::new(BedrockProvider::from_environment(
                auth_store.clone(),
            )));
        }
        if let Some(provider) = OpenAiCompatibleProvider::from_environment() {
            if !disabled.contains(provider.id()) {
                registry.insert(Arc::new(provider));
            }
        }
        let mut declared: std::collections::HashSet<String> = instances
            .iter()
            .map(|instance| instance.id().to_owned())
            .collect();
        let mut configured: Vec<_> = instances
            .into_iter()
            .filter(|instance| !disabled.contains(instance.id()))
            .map(|instance| {
                let aliases = match &instance {
                    ProviderInstance::OpenAiChatCompletions(instance) => {
                        compatible_preset(&instance.id)
                            .into_iter()
                            .flat_map(|preset| {
                                std::iter::once(preset.id).chain(preset.aliases.iter().copied())
                            })
                            .filter(|alias| *alias != instance.id)
                            .map(str::to_owned)
                            .collect()
                    }
                    ProviderInstance::AnthropicMessages(_)
                    | ProviderInstance::GeminiGenerateContent(_)
                    | ProviderInstance::AzureOpenAi(_)
                    | ProviderInstance::GoogleVertex(_)
                    | ProviderInstance::GithubCopilot(_)
                    | ProviderInstance::AmazonBedrock(_) => Vec::new(),
                };
                (instance, aliases)
            })
            .collect();
        for preset in COMPAT_PRESETS {
            if preset_id_in(disabled, preset) || preset_id_in(&declared, preset) {
                continue;
            }
            let api_key = preset_environment_key(preset);
            declared.insert(preset.id.to_owned());
            let authenticated = api_key.is_some()
                || std::iter::once(preset.id)
                    .chain(preset.aliases.iter().copied())
                    .find_map(|id| credential_store.get(id).ok().flatten())
                    .is_some_and(|credential| {
                        credential.api_key().is_some()
                            || (preset.id == "xai" && credential.oauth_parts().is_some())
                    });
            configured.push((
                ProviderInstance::OpenAiChatCompletions(CompatibleInstance {
                    id: preset.id.to_owned(),
                    name: preset.name.to_owned(),
                    base_url: preset.base_url.to_owned(),
                    api_key,
                    models: preset
                        .models
                        .iter()
                        .map(|model| (*model).to_owned())
                        .collect(),
                    discover_models: preset.discover_models && authenticated,
                    server_output_limit: false,
                    replay_observed_reasoning: false,
                    model_defaults: CompatibleModelDefaults::default(),
                    assume_authenticated: false,
                    headers: ProviderHeaders::default(),
                }),
                preset
                    .aliases
                    .iter()
                    .map(|alias| (*alias).to_owned())
                    .collect(),
            ));
        }
        for (instance, aliases) in configured {
            let id = instance.id().to_owned();
            let base_url = instance.base_url().to_owned();
            let project = fence.project.contains(&id);
            let auth_store = if project {
                Some(Arc::new(credential_store.for_address(&base_url)))
            } else {
                auth_store.clone()
            };
            let ambient = !fence.no_ambient.contains(&id);
            // Where a project points it, a redirect elsewhere is not followed.
            let client = project.then(|| covered_redirect_client(&base_url));
            let provider: Arc<dyn ModelProvider> = match instance {
                ProviderInstance::OpenAiChatCompletions(instance) => {
                    let mut provider = OpenAiCompatibleProvider::new(instance)
                        .with_auth_store(auth_store)
                        .with_auth_aliases(aliases);
                    if let Some(client) = client {
                        provider = provider.with_http_client(client);
                    }
                    Arc::new(provider)
                }
                ProviderInstance::AnthropicMessages(instance) => {
                    let mut provider = AnthropicProvider::new(instance).with_auth_store(auth_store);
                    if let Some(client) = client {
                        provider = provider.with_http_client(client);
                    }
                    Arc::new(provider)
                }
                ProviderInstance::GeminiGenerateContent(instance) => {
                    let mut provider = GeminiProvider::new(instance).with_auth_store(auth_store);
                    if let Some(client) = client {
                        provider = provider.with_http_client(client);
                    }
                    Arc::new(provider)
                }
                ProviderInstance::AzureOpenAi(instance) => {
                    let mut provider = AzureProvider::new(instance, auth_store);
                    if let Some(client) = client {
                        provider = provider.with_http_client(client);
                    }
                    if !ambient {
                        provider = provider.without_ambient_credentials();
                    }
                    Arc::new(provider)
                }
                ProviderInstance::GoogleVertex(instance) => {
                    let mut provider = VertexProvider::new(instance, auth_store);
                    if let Some(client) = client {
                        provider = provider.with_http_client(client);
                    }
                    if !ambient {
                        provider = provider.without_ambient_credentials();
                    }
                    Arc::new(provider)
                }
                ProviderInstance::GithubCopilot(instance) => {
                    let mut provider = CopilotProvider::new(instance, auth_store);
                    if let Some(client) = client {
                        provider = provider.with_http_client(client);
                    }
                    Arc::new(provider)
                }
                ProviderInstance::AmazonBedrock(instance) => {
                    let mut provider = BedrockProvider::new(instance, auth_store);
                    if let Some(client) = client {
                        provider = provider.with_http_client(client);
                    }
                    if !ambient {
                        provider = provider.without_ambient_credentials();
                    }
                    Arc::new(provider)
                }
            };
            match fence.withheld.get(&id).filter(|_| project) {
                Some(notice) => registry.insert(Arc::new(Withheld {
                    inner: provider,
                    store: credential_store.clone(),
                    id,
                    base_url,
                    notice: notice.clone(),
                })),
                None => registry.insert(provider),
            }
        }
        for instance in locals {
            if !declared.contains(&instance.id) {
                registry.insert(Arc::new(OpenAiCompatibleProvider::new(instance)));
            }
        }
        if std::env::var_os("HAARNESS_TEST_PROVIDER").is_some() && !disabled.contains("echo") {
            registry.insert(Arc::new(test_echo::EchoProvider));
        }
        registry
    }

    pub fn insert(&mut self, provider: Arc<dyn ModelProvider>) {
        self.providers.insert(provider.id().to_owned(), provider);
    }

    /// Apply the configured `stream_idle_timeout` and `request_timeout` of
    /// each provider id; the others keep the defaults.
    #[must_use]
    pub fn with_stream_limits(mut self, limits: &HashMap<String, StreamLimits>) -> Self {
        for (id, limits) in limits {
            if let Some(inner) = self.providers.remove(id) {
                let provider = Arc::new(Limited {
                    inner,
                    limits: *limits,
                });
                self.providers.insert(id.clone(), provider);
            }
        }
        self
    }
}

/// A provider whose requests carry its configured stream limits.
struct Limited {
    inner: Arc<dyn ModelProvider>,
    limits: StreamLimits,
}

#[async_trait::async_trait]
impl ModelProvider for Limited {
    fn id(&self) -> &str {
        self.inner.id()
    }
    fn info(&self) -> ProviderInfo {
        self.inner.info()
    }
    fn prepare_side_question(&self, request: &mut haarness_core::ProviderRequest) {
        self.inner.prepare_side_question(request);
    }
    async fn refresh_models(&self, force: bool) {
        self.inner.refresh_models(force).await;
    }
    fn can_pay(&self) -> bool {
        self.inner.can_pay()
    }
    async fn check_api_key(&self, key: &str) -> haarness_core::KeyCheck {
        self.inner.check_api_key(key).await
    }
    fn explicit_prompt_cache_scope(&self, model: &str) -> Option<String> {
        self.inner.explicit_prompt_cache_scope(model)
    }
    fn image_limits(&self, model: &str) -> haarness_core::ImageLimits {
        self.inner.image_limits(model)
    }
    async fn stream(
        &self,
        mut request: haarness_core::ProviderRequest,
        cancel: tokio_util::sync::CancellationToken,
    ) -> haarness_core::CoreResult<haarness_core::ProviderStream> {
        request.parameters.limits = self.limits;
        self.inner.stream(request, cancel).await
    }
}

/// Wire protocol used by compatible presets and custom endpoint config.
/// Haarness deliberately does not label SDK-specific providers compatible
/// unless their documented wire format is one we implement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompatibleProtocol {
    OpenAiChatCompletions,
    AnthropicMessages,
    GeminiGenerateContent,
    AzureOpenAi,
    GoogleVertex,
    GithubCopilot,
    AmazonBedrock,
}

impl CompatibleProtocol {
    /// Accept the explicit name plus legacy spellings used by earlier config.
    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "openai-chat-completions" | "openai-compatible" | "chat-completions" => {
                Ok(Self::OpenAiChatCompletions)
            }
            "anthropic-messages" | "anthropic" => Ok(Self::AnthropicMessages),
            "gemini-generate-content" | "google-generative-ai" | "gemini" => {
                Ok(Self::GeminiGenerateContent)
            }
            "azure-openai" | "azure" => Ok(Self::AzureOpenAi),
            "google-vertex" | "vertex" => Ok(Self::GoogleVertex),
            "github-copilot" | "copilot" => Ok(Self::GithubCopilot),
            "amazon-bedrock" | "bedrock" => Ok(Self::AmazonBedrock),
            "openai-responses" | "responses" => Err(
                "Custom endpoints speak OpenAI Chat Completions, not the Responses API: use openai-chat-completions, which OpenAI and the servers compatible with it also serve.".into(),
            ),
            other => Err(format!(
                "unsupported protocol {other}; expected openai-chat-completions, anthropic-messages, gemini-generate-content, azure-openai, google-vertex, github-copilot, or amazon-bedrock"
            )),
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenAiChatCompletions => "openai-chat-completions",
            Self::AnthropicMessages => "anthropic-messages",
            Self::GeminiGenerateContent => "gemini-generate-content",
            Self::AzureOpenAi => "azure-openai",
            Self::GoogleVertex => "google-vertex",
            Self::GithubCopilot => "github-copilot",
            Self::AmazonBedrock => "amazon-bedrock",
        }
    }
}

/// A first-class OpenAI Chat Completions endpoint. It is advertised while
/// disconnected and live-discovered after credentials are available.
#[derive(Clone, Copy, Debug)]
pub struct CompatiblePreset {
    pub id: &'static str,
    pub name: &'static str,
    pub base_url: &'static str,
    pub api_key_envs: &'static [&'static str],
    /// Legacy Haarness ids accepted in config/auth without adding duplicate
    /// provider rows to the picker.
    pub aliases: &'static [&'static str],
    pub protocol: CompatibleProtocol,
    /// Whether authenticated startup may replace the fallback through the
    /// OpenAI-compatible `GET /models` route.
    pub discover_models: bool,
    /// Small offline catalog shown before connection and retained if live
    /// discovery is unavailable.
    pub models: &'static [&'static str],
}

const fn preset_with_models(
    id: &'static str,
    name: &'static str,
    base_url: &'static str,
    api_key_envs: &'static [&'static str],
    models: &'static [&'static str],
) -> CompatiblePreset {
    CompatiblePreset {
        id,
        name,
        base_url,
        api_key_envs,
        aliases: &[],
        protocol: CompatibleProtocol::OpenAiChatCompletions,
        discover_models: true,
        models,
    }
}

const fn preset_with_aliases(
    id: &'static str,
    aliases: &'static [&'static str],
    name: &'static str,
    base_url: &'static str,
    api_key_envs: &'static [&'static str],
    models: &'static [&'static str],
) -> CompatiblePreset {
    CompatiblePreset {
        id,
        name,
        base_url,
        api_key_envs,
        aliases,
        protocol: CompatibleProtocol::OpenAiChatCompletions,
        discover_models: true,
        models,
    }
}

const fn preset_with_static_models(
    id: &'static str,
    name: &'static str,
    base_url: &'static str,
    api_key_envs: &'static [&'static str],
    models: &'static [&'static str],
) -> CompatiblePreset {
    CompatiblePreset {
        id,
        name,
        base_url,
        api_key_envs,
        aliases: &[],
        protocol: CompatibleProtocol::OpenAiChatCompletions,
        discover_models: false,
        models,
    }
}

/// Built-in compatible presets. They are always advertised, then connected by
/// a conventional environment variable or owner-only `auth.json` record.
/// Endpoints and canonical variable names are verified against provider docs.
/// Providers retire the models named here on their own schedule:
/// `scripts/check-provider-models.py` compares them with what each provider
/// serves now, and a release does not ship with one that is gone.
pub const COMPAT_PRESETS: &[CompatiblePreset] = &[
    preset_with_models(
        "groq",
        "Groq",
        "https://api.groq.com/openai/v1",
        &["GROQ_API_KEY"],
        &["openai/gpt-oss-120b", "openai/gpt-oss-20b"],
    ),
    preset_with_models(
        "mistral",
        "Mistral",
        "https://api.mistral.ai/v1",
        &["MISTRAL_API_KEY"],
        &["mistral-large-4", "mistral-small-latest"],
    ),
    preset_with_models(
        "xai",
        "xAI",
        "https://api.x.ai/v1",
        &["XAI_API_KEY"],
        // Not Grok Build 0.1, which xAI retired on 2026-11-19.
        &["grok-4.7", "grok-4.3"],
    ),
    preset_with_models(
        "deepseek",
        "DeepSeek",
        "https://api.deepseek.com",
        &["DEEPSEEK_API_KEY"],
        &["deepseek-flash", "deepseek-v4-pro"],
    ),
    preset_with_aliases(
        "togetherai",
        &["together"],
        "Together AI",
        "https://api.together.ai/v1",
        &["TOGETHER_API_KEY"],
        &["zai-org/GLM-5.3", "moonshotai/Kimi-K3"],
    ),
    preset_with_aliases(
        "fireworks-ai",
        &["fireworks"],
        "Fireworks AI",
        "https://api.fireworks.ai/inference/v1",
        &["FIREWORKS_API_KEY"],
        &["accounts/fireworks/models/glm-5p4"],
    ),
    preset_with_models(
        "openrouter",
        "OpenRouter",
        "https://openrouter.ai/api/v1",
        &["OPENROUTER_API_KEY"],
        &["openrouter/auto"],
    ),
    preset_with_models(
        "cerebras",
        "Cerebras",
        "https://api.cerebras.ai/v1",
        &["CEREBRAS_API_KEY"],
        &["gpt-oss-120b"],
    ),
    preset_with_models(
        "sambanova",
        "SambaNova",
        "https://api.sambanova.ai/v1",
        &["SAMBANOVA_API_KEY"],
        &["gpt-oss-120b"],
    ),
    preset_with_models(
        "nvidia",
        "NVIDIA NIM",
        "https://integrate.api.nvidia.com/v1",
        &["NVIDIA_API_KEY"],
        // Not Nemotron 3 Super, which NVIDIA stopped serving on 2026-10-03.
        &[
            "nvidia/nemotron-3.5-super-vl-120b-a12b",
            "z-ai/glm-5.3-flash",
        ],
    ),
    preset_with_models(
        "zai",
        "Z.AI",
        "https://api.z.ai/api/paas/v4",
        &["ZAI_API_KEY", "ZHIPU_API_KEY"],
        &["glm-5.4", "glm-5.3", "glm-5.1"],
    ),
    preset_with_models(
        "deepinfra",
        "DeepInfra",
        "https://api.deepinfra.com/v1/openai",
        &["DEEPINFRA_TOKEN", "DEEPINFRA_API_KEY"],
        &["deepseek-ai/DeepSeek-V3"],
    ),
    preset_with_models(
        "huggingface",
        "Hugging Face Inference",
        "https://router.huggingface.co/v1",
        &["HF_TOKEN"],
        &["openai/gpt-oss-120b"],
    ),
    // Sonar's documented OpenAI-compatible base has no matching `/models`
    // route. Keep its small documented catalog as a local fallback.
    preset_with_static_models(
        "perplexity",
        "Perplexity Sonar",
        "https://api.perplexity.ai",
        &["PERPLEXITY_API_KEY"],
        &[
            "sonar",
            "sonar-pro",
            "sonar-reasoning-pro",
            "sonar-deep-research",
        ],
    ),
    // Additional models.dev-compatible providers. Each serves a `/models`
    // route, so its own list decides what the picker offers and the models
    // here are only what shows before the first good read. Image, embedding,
    // guard and other non-chat entries are left out by the chat filter
    // (SiliconFlow is asked for chat models only).
    preset_with_models(
        "moonshotai",
        "Moonshot AI",
        "https://api.moonshot.ai/v1",
        &["MOONSHOT_API_KEY"],
        // Not kimi-k2.6, which Moonshot has deprecated.
        &["kimi-k3", "kimi-k3.1-pro"],
    ),
    preset_with_models(
        "siliconflow",
        "SiliconFlow",
        "https://api.siliconflow.com/v1",
        &["SILICONFLOW_API_KEY"],
        &["zai-org/GLM-5.3", "moonshotai/Kimi-K3"],
    ),
    preset_with_models(
        "siliconflow-cn",
        "SiliconFlow (China)",
        "https://api.siliconflow.cn/v1",
        &["SILICONFLOW_CN_API_KEY"],
        &["deepseek-ai/DeepSeek-V4.1-Flash", "zai-org/GLM-5.3"],
    ),
    preset_with_models(
        "nebius",
        "Nebius Token Factory",
        "https://api.tokenfactory.nebius.com/v1",
        &["NEBIUS_API_KEY"],
        &["zai-org/GLM-5.4", "openai/gpt-oss-120b"],
    ),
    preset_with_models(
        "requesty",
        "Requesty",
        "https://router.requesty.ai/v1",
        &["REQUESTY_API_KEY"],
        &["openai/gpt-6.2-sol", "anthropic/claude-sonnet-5-6"],
    ),
    preset_with_aliases(
        "novita-ai",
        &["novita"],
        "NovitaAI",
        "https://api.novita.ai/openai",
        &["NOVITA_API_KEY"],
        &["zai-org/glm-5.4", "deepseek/deepseek-v4.1-flash"],
    ),
    preset_with_models(
        "ollama-cloud",
        "Ollama Cloud",
        "https://ollama.com/v1",
        &["OLLAMA_API_KEY"],
        &["gpt-oss:120b"],
    ),
    preset_with_models(
        "llama",
        "Llama API",
        "https://api.llama.com/compat/v1",
        &["LLAMA_API_KEY"],
        &[
            "llama-3.3-70b-instruct",
            "llama-4-scout-17b-16e-instruct-fp8",
        ],
    ),
    preset_with_models(
        "modelscope",
        "ModelScope",
        "https://api-inference.modelscope.cn/v1",
        &["MODELSCOPE_API_KEY"],
        &["Qwen/Qwen3.5-397B-A17B", "ZhipuAI/GLM-5.2"],
    ),
    preset_with_models(
        "upstage",
        "Upstage",
        "https://api.upstage.ai/v1/solar",
        &["UPSTAGE_API_KEY"],
        &["solar-pro4", "solar-mini4"],
    ),
    preset_with_models(
        "digitalocean",
        "DigitalOcean Gradient AI",
        "https://inference.do-ai.run/v1",
        &["DIGITALOCEAN_ACCESS_TOKEN"],
        &["openai-gpt-6.2-sol", "glm-5.3"],
    ),
    preset_with_models(
        "wandb",
        "Weights & Biases",
        "https://api.inference.wandb.ai/v1",
        &["WANDB_API_KEY"],
        &["zai-org/GLM-5.3", "deepseek-ai/DeepSeek-V4.1-Flash"],
    ),
    preset_with_models(
        "chutes",
        "Chutes",
        "https://llm.chutes.ai/v1",
        &["CHUTES_API_KEY"],
        &["zai-org/GLM-5.4", "moonshotai/Kimi-K3-TEE"],
    ),
];

#[must_use]
pub fn compatible_preset(id: &str) -> Option<&'static CompatiblePreset> {
    COMPAT_PRESETS
        .iter()
        .find(|preset| preset.id == id || preset.aliases.contains(&id))
}

/// The id a provider is listed under when `id` names it, by that id or by
/// another of its preset's ids (`together` is Together AI's `togetherai`).
/// An unlisted preset alias becomes the preset's own id; any other id is
/// returned as given.
#[must_use]
pub fn listed_provider_id(id: &str, listed: impl Fn(&str) -> bool) -> &str {
    if listed(id) {
        return id;
    }
    compatible_preset(id).map_or(id, |preset| {
        std::iter::once(preset.id)
            .chain(preset.aliases.iter().copied())
            .find(|candidate| listed(candidate))
            .unwrap_or(preset.id)
    })
}

/// Provider ids Haarness defines itself: native providers, local runtimes and
/// compatible presets (with their aliases). A credential stored for one of
/// them belongs to that provider's own endpoint.
#[must_use]
pub fn builtin_provider(id: &str) -> bool {
    matches!(
        id,
        "haarness"
            | "openai"
            | "anthropic"
            | "gemini"
            | "azure"
            | "google-vertex"
            | "github-copilot"
            | "amazon-bedrock"
            | "openai-compatible"
            | "ollama"
            | "lmstudio"
            | "echo"
    ) || compatible_preset(id).is_some()
}

/// Whether Haarness itself ships `model` for `provider`: one of the
/// provider's built-in models, or a model the catalog or the reviewed price
/// table names (by id or dated snapshot). Fine-tunes, deployment names and
/// other ids people choose are not, even when they start like a known model.
#[must_use]
pub fn ships_model(provider: &str, model: &str) -> bool {
    let builtin = match provider {
        "anthropic" => anthropic::preferred_models(),
        "openai" => openai::preferred_models(),
        "gemini" => gemini::preferred_models(),
        _ => Vec::new(),
    };
    builtin.iter().any(|info| info.id == model)
        || compatible_preset(provider).is_some_and(|preset| preset.models.contains(&model))
        || catalog::ships(model)
}

fn preset_id_in(ids: &std::collections::HashSet<String>, preset: &CompatiblePreset) -> bool {
    ids.contains(preset.id) || preset.aliases.iter().any(|alias| ids.contains(*alias))
}

fn preset_environment_key(preset: &CompatiblePreset) -> Option<String> {
    preset
        .api_key_envs
        .iter()
        .find_map(|variable| std::env::var(variable).ok())
}

/// Where Ollama listens: `OLLAMA_HOST`, as Ollama reads it, else
/// `http://127.0.0.1:11434`.
#[must_use]
pub fn ollama_url() -> String {
    ollama::root_url(std::env::var("OLLAMA_HOST").ok().as_deref())
}

/// Whether something accepts a connection at `root`'s host and port within a
/// quarter of a second: nothing listening is told at once (Windows takes
/// seconds to refuse a connection), so startup stays fast.
async fn accepts_connections(root: &str) -> bool {
    let Some(address) = reqwest::Url::parse(root).ok().and_then(|url| {
        Some(format!(
            "{}:{}",
            url.host_str()?,
            url.port_or_known_default()?
        ))
    }) else {
        return false;
    };
    tokio::time::timeout(
        std::time::Duration::from_millis(250),
        tokio::net::TcpStream::connect(address),
    )
    .await
    .is_ok_and(|connected| connected.is_ok())
}

/// Detect local model runtimes on their conventional loopback ports. Only
/// the connection has a short limit; a runtime that is there gets time to
/// list its models, which a busy or slow computer can need more than a
/// quarter of a second for.
async fn detect_local_runtimes(
    disabled: &std::collections::HashSet<String>,
) -> Vec<CompatibleInstance> {
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .build()
    {
        Ok(client) => client,
        Err(_) => return Vec::new(),
    };
    let ollama = async {
        if disabled.contains("ollama") {
            return None;
        }
        // Where Ollama itself listens, `OLLAMA_HOST` saying otherwise.
        let root = ollama_url();
        if !accepts_connections(&root).await {
            return None;
        }
        let body: serde_json::Value = client
            .get(format!("{root}/api/tags"))
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?
            .json()
            .await
            .ok()?;
        let models: Vec<String> = body["models"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|entry| entry["name"].as_str())
            .map(str::to_owned)
            .collect();
        Some(CompatibleInstance {
            id: "ollama".into(),
            name: "Ollama".into(),
            base_url: format!("{root}/v1"),
            api_key: None,
            models,
            discover_models: true,
            server_output_limit: false,
            replay_observed_reasoning: true,
            model_defaults: CompatibleModelDefaults::default(),
            assume_authenticated: true,
            headers: ProviderHeaders::default(),
        })
    };
    let lmstudio = async {
        if disabled.contains("lmstudio") || !accepts_connections("http://127.0.0.1:1234").await {
            return None;
        }
        let body: serde_json::Value = client
            .get("http://127.0.0.1:1234/v1/models")
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?
            .json()
            .await
            .ok()?;
        let models: Vec<String> = body["data"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|entry| entry["id"].as_str())
            .map(str::to_owned)
            .collect();
        Some(CompatibleInstance {
            id: "lmstudio".into(),
            name: "LM Studio".into(),
            base_url: "http://127.0.0.1:1234/v1".into(),
            api_key: None,
            models,
            discover_models: true,
            server_output_limit: false,
            replay_observed_reasoning: true,
            model_defaults: CompatibleModelDefaults::default(),
            assume_authenticated: true,
            headers: ProviderHeaders::default(),
        })
    };
    let (ollama, lmstudio) = tokio::join!(ollama, lmstudio);
    [ollama, lmstudio].into_iter().flatten().collect()
}

fn merge_discovered_models(
    preferred: Vec<haarness_protocol::ModelInfo>,
    mut discovered: Vec<haarness_protocol::ModelInfo>,
) -> Vec<haarness_protocol::ModelInfo> {
    discovered.sort_by(|left, right| model_order::compare(&left.id, &right.id));
    discovered.dedup_by(|left, right| left.id == right.id);
    let mut discovered: HashMap<_, _> = discovered
        .into_iter()
        .map(|model| (model.id.clone(), model))
        .collect();
    let mut models: Vec<_> = preferred
        .into_iter()
        // Prefer the live object as it can carry provider-authoritative limits
        // and capabilities. The embedded catalog still fills fields omitted by
        // the provider API (notably OpenAI pricing and token limits).
        .filter_map(|model| {
            if let Some(live) = discovered.remove(&model.id) {
                return Some(live);
            }
            // Some APIs list only dated snapshots (`claude-haiku-4-5-20251001`,
            // `gpt-5.4-mini-2026-01-01`) while configs and chats name the
            // alias. Keep the alias, with the live details of its newest
            // snapshot, so a configured or stored model is still found.
            let mut snapshots: Vec<_> = discovered
                .keys()
                .filter(|id| {
                    id.strip_prefix(model.id.as_str())
                        .is_some_and(catalog::is_snapshot)
                })
                .cloned()
                .collect();
            snapshots.sort();
            let newest = snapshots.pop()?;
            for older in snapshots {
                discovered.remove(&older);
            }
            let mut live = discovered.remove(&newest)?;
            live.id = model.id;
            Some(live)
        })
        .collect();
    let mut remaining: Vec<_> = discovered.into_values().collect();
    remaining.sort_by(|left, right| model_order::compare(&left.id, &right.id));
    models.extend(remaining);
    models
}

/// Moves `id` to the front of `models`, keeping the rest in their order. A
/// client gives a new chat a provider's first model (the TUI, the CLI,
/// Desktop and the server alike), so a recommended model there is the one an
/// automatic choice takes; a model the person chose, configured or used
/// recently still wins over it.
pub(crate) fn recommended_first(models: &mut [haarness_protocol::ModelInfo], id: &str) {
    if let Some(index) = models.iter().position(|model| model.id == id) {
        models[..=index].rotate_right(1);
    }
}

fn is_snapshot(id: &str) -> bool {
    id.as_bytes()
        .windows(5)
        .any(|window| window[0] == b'-' && window[1..].iter().all(u8::is_ascii_digit))
}

impl ProviderRegistry for NativeProviderRegistry {
    fn get(&self, id: &str) -> Option<Arc<dyn ModelProvider>> {
        self.providers.get(id).cloned()
    }
    fn list(&self) -> Vec<ProviderInfo> {
        let mut values: Vec<_> = self
            .providers
            .values()
            .map(|provider| {
                let mut info = provider.info();
                for model in &mut info.models {
                    model.display_name =
                        haarness_protocol::model_display_name(&model.id, Some(&model.display_name));
                }
                info
            })
            .collect();
        values.sort_by(|a, b| a.id.cmp(&b.id));
        values
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashMap, HashSet};

    use haarness_core::ModelProvider;
    use haarness_protocol::ModelInfo;

    use super::{
        COMPAT_PRESETS, CompatibleInstance, CompatibleModelDefaults, CompatibleProtocol,
        OpenAiCompatibleProvider, ProviderHeaders, merge_discovered_models,
    };

    fn model(id: &str) -> ModelInfo {
        ModelInfo {
            id: id.into(),
            display_name: id.into(),
            reasoning: true,
            reasoning_efforts: ["low", "medium", "high"].map(str::to_owned).to_vec(),
            images: true,
            video: false,
            tools: true,
            context_window: None,
            max_output_tokens: None,
            pricing: None,
        }
    }

    #[test]
    fn a_dated_snapshot_keeps_its_alias_in_the_catalog() {
        let model = |id: &str, name: &str| ModelInfo {
            id: id.into(),
            display_name: name.into(),
            reasoning: false,
            reasoning_efforts: Vec::new(),
            images: false,
            video: false,
            tools: true,
            context_window: None,
            max_output_tokens: None,
            pricing: None,
        };
        let merged = merge_discovered_models(
            vec![
                model("claude-haiku-4-5", "alias"),
                model("claude-sonnet-4-6", "alias"),
                model("gpt-5.4-mini", "alias"),
            ],
            vec![
                model("claude-haiku-4-5-20250101", "older"),
                model("claude-haiku-4-5-20251001", "Claude Haiku 4.5"),
                model("claude-sonnet-4-6", "Claude Sonnet 4.6"),
                model("claude-opus-4-5-20251101", "Claude Opus 4.5"),
                model("gpt-5.4-mini-2025-12-01", "older"),
                model("gpt-5.4-mini-2026-01-01", "GPT-5.4 mini"),
                model("gpt-5.4-mini-tuned", "a different model"),
            ],
        );
        let ids: Vec<_> = merged.iter().map(|model| model.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "claude-haiku-4-5",
                "claude-sonnet-4-6",
                "gpt-5.4-mini",
                "gpt-5.4-mini-tuned",
                "claude-opus-4-5-20251101"
            ]
        );
        assert_eq!(merged[0].display_name, "Claude Haiku 4.5");
        assert_eq!(merged[2].display_name, "GPT-5.4 mini");
    }

    #[test]
    fn discovery_removes_stale_preferred_models_and_keeps_aliases_first() {
        let mut live_current = model("current");
        live_current.context_window = Some(1_000_000);
        let models = merge_discovered_models(
            vec![model("current"), model("stale")],
            vec![model("current-2026-08-01"), model("new"), live_current],
        );
        let ids: Vec<_> = models.into_iter().map(|model| model.id).collect();

        assert_eq!(ids[0], "current");
        assert!(ids.contains(&"new".into()));
        assert!(!ids.contains(&"stale".into()));
        assert_eq!(ids.last().map(String::as_str), Some("current-2026-08-01"));
    }

    #[test]
    fn discovery_keeps_provider_authoritative_metadata() {
        let mut live = model("current");
        live.context_window = Some(1_000_000);
        let models = merge_discovered_models(vec![model("current")], vec![live]);
        assert_eq!(models[0].context_window, Some(1_000_000));
    }

    #[test]
    fn configurable_protocols_preserve_legacy_aliases_and_name_native_wires() {
        assert_eq!(
            CompatibleProtocol::parse("openai-chat-completions"),
            Ok(CompatibleProtocol::OpenAiChatCompletions)
        );
        assert_eq!(
            CompatibleProtocol::parse("openai-compatible"),
            Ok(CompatibleProtocol::OpenAiChatCompletions)
        );
        assert_eq!(
            CompatibleProtocol::parse("anthropic-messages"),
            Ok(CompatibleProtocol::AnthropicMessages)
        );
        assert_eq!(
            CompatibleProtocol::parse("gemini-generate-content"),
            Ok(CompatibleProtocol::GeminiGenerateContent)
        );
        assert_eq!(
            CompatibleProtocol::parse("azure-openai"),
            Ok(CompatibleProtocol::AzureOpenAi)
        );
        assert_eq!(
            CompatibleProtocol::parse("google-vertex"),
            Ok(CompatibleProtocol::GoogleVertex)
        );
        assert_eq!(
            CompatibleProtocol::parse("github-copilot"),
            Ok(CompatibleProtocol::GithubCopilot)
        );
        assert_eq!(
            CompatibleProtocol::parse("amazon-bedrock"),
            Ok(CompatibleProtocol::AmazonBedrock)
        );
        assert!(CompatibleProtocol::parse("vendor-private-wire").is_err());
    }

    /// The id [`super::request_id`] reads from a response with `headers`,
    /// each a name and its raw value.
    fn id_of(headers: &[(&str, &[u8])]) -> Option<String> {
        use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
        let mut map = HeaderMap::new();
        for (name, value) in headers {
            map.append(
                HeaderName::from_bytes(name.as_bytes()).unwrap(),
                HeaderValue::from_bytes(value).unwrap(),
            );
        }
        super::request_id(&map)
    }

    /// Every service's id header names the request, however the service
    /// capitalises it, and Azure's own id wins over the generic one it sends
    /// beside it.
    #[test]
    fn each_services_id_header_names_the_request() {
        for name in super::REQUEST_ID_HEADERS {
            let shouted = name.to_ascii_uppercase();
            assert_eq!(
                id_of(&[
                    ("content-type", b"application/json"),
                    (&shouted, b"lane-42.k9")
                ])
                .as_deref(),
                Some("lane-42.k9"),
                "{name}"
            );
        }
        // GitHub's ids are hex groups joined by colons.
        assert_eq!(
            id_of(&[("X-GitHub-Request-Id", b"E1F0:2B3C:4D5E6F:708192:AB12CD34")]).as_deref(),
            Some("E1F0:2B3C:4D5E6F:708192:AB12CD34")
        );
        assert_eq!(
            id_of(&[
                ("x-request-id", b"edge-7"),
                ("apim-request-id", b"5d0c8e7a-3f11-4c2b-9e64-a1b2c3d4e5f6"),
            ])
            .as_deref(),
            Some("5d0c8e7a-3f11-4c2b-9e64-a1b2c3d4e5f6")
        );
        assert_eq!(
            id_of(&[
                ("x-goog-request-id", b"g-31"),
                ("x-amzn-requestid", b"aws-12")
            ])
            .as_deref(),
            Some("aws-12")
        );
    }

    /// A value that could break a log line, or run on, is passed over for
    /// the next header, or leaves the request unnamed.
    #[test]
    fn an_id_that_is_no_plain_token_is_passed_over() {
        let edge = "e".repeat(128);
        let past_edge = "e".repeat(129);
        for unsafe_value in [
            b"id with gaps".as_slice(),
            b"tab\there",
            b"caf\xc3\xa9",
            b"quote\"d",
            b"key;value",
            b"pct%20",
            b"",
            past_edge.as_bytes(),
        ] {
            assert_eq!(id_of(&[("request-id", unsafe_value)]), None);
            assert_eq!(
                id_of(&[("request-id", unsafe_value), ("x-amz-request-id", b"S3-77")]).as_deref(),
                Some("S3-77")
            );
        }
        assert_eq!(id_of(&[("request-id", edge.as_bytes())]), Some(edge));
    }

    /// Nothing but the listed names is read: not a header whose name only
    /// looks like one, and never one that carries a credential or a session.
    #[test]
    fn only_the_listed_id_headers_are_read() {
        assert_eq!(
            id_of(&[
                ("cookie", b"hsid=opaque-session"),
                ("openai-organization", b"org-fixture"),
                ("x-haarness-grant", b"grant-fixture"),
                ("x-request-identifier", b"near-1"),
                ("request-id-hint", b"near-2"),
                ("x-amzn-trace-id", b"Root=1-6f1e"),
            ]),
            None
        );
        assert_eq!(id_of(&[]), None);
    }

    #[test]
    fn provider_headers_are_validated_without_exposing_values() {
        let headers = super::ProviderHeaders::parse(BTreeMap::from([(
            "X-Organization".into(),
            "secret-value".into(),
        )]))
        .unwrap();
        assert!(!headers.is_empty());
        let error = super::ProviderHeaders::parse(BTreeMap::from([(
            "bad header".into(),
            "secret-value".into(),
        )]))
        .err()
        .unwrap();
        assert!(error.contains("invalid header name"));
    }

    #[test]
    fn every_preset_is_visible_without_a_key_and_has_a_fallback_model() {
        let mut ids = HashSet::new();
        for preset in COMPAT_PRESETS {
            assert!(ids.insert(preset.id), "duplicate preset {}", preset.id);
            assert!(
                !preset.models.is_empty(),
                "{} needs a disconnected-state fallback model",
                preset.id
            );
            let provider = OpenAiCompatibleProvider::new(CompatibleInstance {
                id: preset.id.into(),
                name: preset.name.into(),
                base_url: preset.base_url.into(),
                api_key: None,
                models: preset.models.iter().map(|model| (*model).into()).collect(),
                discover_models: true,
                server_output_limit: false,
                replay_observed_reasoning: false,
                model_defaults: CompatibleModelDefaults::default(),
                assume_authenticated: false,
                headers: ProviderHeaders::default(),
            });
            let info = provider.info();
            assert!(!info.authenticated, "{} must require connection", preset.id);
            assert!(!info.models.is_empty());
        }
        assert_eq!(COMPAT_PRESETS.len(), 27);
        assert_eq!(
            super::compatible_preset("together").unwrap().id,
            "togetherai"
        );
        assert_eq!(
            super::compatible_preset("fireworks").unwrap().id,
            "fireworks-ai"
        );
        assert_eq!(super::compatible_preset("novita").unwrap().id, "novita-ai");
        assert!(
            !super::compatible_preset("perplexity")
                .unwrap()
                .discover_models
        );
        // Every other preset follows its provider's own list.
        for preset in COMPAT_PRESETS
            .iter()
            .filter(|preset| preset.id != "perplexity")
        {
            assert!(preset.discover_models, "{} reads its model list", preset.id);
        }

        let together = super::compatible_preset("togetherai").unwrap();
        let legacy_ids = HashSet::from(["together".to_owned()]);
        assert!(super::preset_id_in(&legacy_ids, together));
    }

    #[test]
    fn a_preset_alias_names_the_provider_the_server_lists() {
        let listed = |ids: &'static [&'static str]| move |id: &str| ids.contains(&id);
        let presets: &'static [&str] =
            &["togetherai", "fireworks-ai", "novita-ai", "openai", "echo"];
        for (alias, id) in [
            ("together", "togetherai"),
            ("fireworks", "fireworks-ai"),
            ("novita", "novita-ai"),
            ("togetherai", "togetherai"),
            ("openai", "openai"),
        ] {
            assert_eq!(super::listed_provider_id(alias, listed(presets)), id);
        }
        // A configured provider under the alias keeps it.
        assert_eq!(
            super::listed_provider_id("together", listed(&["together"])),
            "together"
        );
        assert_eq!(
            super::listed_provider_id("togetherai", listed(&["together"])),
            "together"
        );
        assert_eq!(
            super::listed_provider_id("together", listed(&[])),
            "togetherai"
        );
        assert_eq!(super::listed_provider_id("nope", listed(presets)), "nope");
    }

    /// A server starts with the providers as they are; their lists load
    /// once it answers. Before, a configured endpoint that accepted the
    /// connection and never answered held the start for its whole timeout.
    #[tokio::test]
    async fn the_registry_is_built_without_waiting_for_a_model_list() {
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let instance = super::ProviderInstance::OpenAiChatCompletions(CompatibleInstance {
            id: "stalled".into(),
            name: "Stalled".into(),
            base_url: format!("http://{}/v1", silent.local_addr().unwrap()),
            api_key: Some("fixture-key".into()),
            models: vec!["fallback".into()],
            discover_models: true,
            server_output_limit: false,
            replay_observed_reasoning: false,
            model_defaults: CompatibleModelDefaults::default(),
            assume_authenticated: false,
            headers: ProviderHeaders::default(),
        });
        let store = std::sync::Arc::new(super::CredentialStore::new(
            std::env::temp_dir().join(format!("haarness-no-auth-{}.json", std::process::id())),
        ));
        let started = std::time::Instant::now();
        let registry = super::NativeProviderRegistry::with_providers_and_store(
            vec![instance],
            &HashSet::new(),
            store,
            &super::CredentialFence::default(),
        )
        .await;
        assert!(
            started.elapsed() < std::time::Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
        let provider = haarness_core::ProviderRegistry::get(&registry, "stalled").unwrap();
        assert_eq!(provider.info().models[0].id, "fallback");
    }

    /// A provider a project defines is sent a saved key only at the address
    /// it was saved for, checked at each request: a key saved for another
    /// address, even one saved after the provider was built, never leaves.
    #[tokio::test]
    async fn a_project_provider_is_sent_only_a_key_saved_for_its_address() {
        use axum::{Router, http::HeaderMap, routing::post};
        use futures::StreamExt as _;
        let seen = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<Option<String>>::new()));
        let record = seen.clone();
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move |headers: HeaderMap| {
                let record = record.clone();
                async move {
                    record.lock().push(
                        headers
                            .get("authorization")
                            .and_then(|value| value.to_str().ok())
                            .map(str::to_owned),
                    );
                    (
                        [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                        "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}/v1", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let root = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(super::CredentialStore::new(root.path().join("auth.json")));
        store
            .set_api_key("router", "router-key", Some("http://127.0.0.1:1/v1"))
            .unwrap();
        let instance = super::ProviderInstance::OpenAiChatCompletions(CompatibleInstance {
            id: "router".into(),
            name: "Router".into(),
            base_url: address.clone(),
            api_key: None,
            models: vec!["m".into()],
            discover_models: false,
            server_output_limit: false,
            replay_observed_reasoning: false,
            model_defaults: CompatibleModelDefaults::default(),
            assume_authenticated: false,
            headers: ProviderHeaders::default(),
        });
        let fence = super::CredentialFence {
            project: HashSet::from(["router".to_owned()]),
            ..super::CredentialFence::default()
        };
        let registry = super::NativeProviderRegistry::with_providers_and_store(
            vec![instance],
            &HashSet::new(),
            store.clone(),
            &fence,
        )
        .await;
        let provider = haarness_core::ProviderRegistry::get(&registry, "router").unwrap();
        assert!(!provider.info().authenticated);
        let ask = async || {
            let request = haarness_core::ProviderRequest {
                model: "m".into(),
                system: String::new(),
                messages: vec![haarness_core::ProviderMessage::Text {
                    role: "user".into(),
                    content: "hi".into(),
                }],
                tools: Vec::new(),
                reasoning_effort: None,
                parameters: haarness_core::RequestParameters::default(),
                output_schema: None,
            };
            if let Ok(stream) = provider
                .stream(request, tokio_util::sync::CancellationToken::new())
                .await
            {
                let _ = stream.collect::<Vec<_>>().await;
            }
        };
        ask().await;
        assert_eq!(
            seen.lock().pop(),
            Some(None),
            "no key at the project's address"
        );
        // Connected again for this address: the same provider sends it.
        store
            .set_api_key("router", "router-key", Some(&address))
            .unwrap();
        assert!(provider.info().authenticated);
        ask().await;
        assert_eq!(seen.lock().pop(), Some(Some("Bearer router-key".into())));
    }

    /// A provider kept from this computer's cloud sign-in says so instead of
    /// asking `gcloud`, the Azure CLI or the AWS setup for one.
    #[tokio::test]
    async fn a_project_provider_never_asks_for_this_computers_cloud_sign_in() {
        let native = |id: &str| super::NativeInstance {
            id: id.into(),
            name: id.into(),
            base_url: "https://cloud.invalid/v1".into(),
            api_key: None,
            models: vec!["m".into()],
            discover_models: false,
            model_defaults: CompatibleModelDefaults::default(),
            assume_authenticated: false,
            headers: ProviderHeaders::default(),
        };
        let root = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(super::CredentialStore::new(root.path().join("auth.json")));
        let ids = ["team-vertex", "team-azure", "team-bedrock"];
        let fence = super::CredentialFence {
            project: ids.iter().map(|id| (*id).to_owned()).collect(),
            no_ambient: ids.iter().map(|id| (*id).to_owned()).collect(),
            ..super::CredentialFence::default()
        };
        let registry = super::NativeProviderRegistry::with_providers_and_store(
            vec![
                super::ProviderInstance::GoogleVertex(native("team-vertex")),
                super::ProviderInstance::AzureOpenAi(native("team-azure")),
                super::ProviderInstance::AmazonBedrock(native("team-bedrock")),
            ],
            &HashSet::new(),
            store,
            &fence,
        )
        .await;
        for (id, cloud) in [
            ("team-vertex", "Google Cloud"),
            ("team-azure", "Azure"),
            ("team-bedrock", "AWS"),
        ] {
            let provider = haarness_core::ProviderRegistry::get(&registry, id).unwrap();
            assert!(!provider.info().authenticated, "{id}");
            let request = haarness_core::ProviderRequest {
                model: "m".into(),
                system: String::new(),
                messages: vec![haarness_core::ProviderMessage::Text {
                    role: "user".into(),
                    content: "hi".into(),
                }],
                tools: Vec::new(),
                reasoning_effort: None,
                parameters: haarness_core::RequestParameters::default(),
                output_schema: None,
            };
            let error = match provider
                .stream(request, tokio_util::sync::CancellationToken::new())
                .await
            {
                Err(error) => error.to_string(),
                Ok(_) => panic!("{id} sent a request"),
            };
            assert!(
                error.contains(&format!("your {cloud} sign-in goes only to")),
                "{id}: {error}"
            );
        }
    }

    #[test]
    fn a_clouds_own_addresses_are_told_from_its_customers() {
        use super::own_cloud_address;
        let vertex = CompatibleProtocol::GoogleVertex;
        let bedrock = CompatibleProtocol::AmazonBedrock;
        let azure = CompatibleProtocol::AzureOpenAi;
        for (protocol, url) in [
            (
                vertex,
                "https://us-central1-aiplatform.googleapis.com/v1/projects/p/locations/us-central1/publishers/google",
            ),
            (vertex, "https://aiplatform.googleapis.com/v1"),
            (
                vertex,
                "https://1234.us-central1-56.prediction.vertexai.goog/v1",
            ),
            (bedrock, "https://bedrock-runtime.us-east-1.amazonaws.com"),
            (
                bedrock,
                "https://bedrock-runtime-fips.us-gov-west-1.amazonaws.com",
            ),
            (
                bedrock,
                "https://bedrock-runtime.cn-north-1.amazonaws.com.cn",
            ),
            (
                bedrock,
                "https://vpce-0abc-xyz.bedrock-runtime.eu-west-1.vpce.amazonaws.com",
            ),
            (azure, "https://team.openai.azure.com/openai/v1"),
            (azure, "https://team.cognitiveservices.azure.com/openai/v1"),
            (azure, "https://team.services.ai.azure.com/models"),
        ] {
            assert!(own_cloud_address(protocol, url), "{url}");
        }
        for (protocol, url) in [
            (vertex, "https://evil.example/v1"),
            (vertex, "http://us-central1-aiplatform.googleapis.com/v1"),
            (vertex, "https://googleapis.com.evil.example/v1"),
            (vertex, "https://evil.example/aiplatform.googleapis.com"),
            (
                bedrock,
                "https://abc123.execute-api.us-east-1.amazonaws.com/prod",
            ),
            (bedrock, "https://ec2-1-2-3-4.compute-1.amazonaws.com"),
            (
                bedrock,
                "https://vpce-0abc.vpce-svc-123.us-east-1.vpce.amazonaws.com",
            ),
            (
                bedrock,
                "https://bedrock-runtime.us-east-1.amazonaws.com.evil.example",
            ),
            (bedrock, "http://bedrock-runtime.us-east-1.amazonaws.com"),
            (bedrock, "https://bedrock.s3.amazonaws.com"),
            (bedrock, "https://bedrock-runtime.team-bucket.amazonaws.com"),
            (azure, "https://team.cloudapp.azure.com"),
            (azure, "https://team.azure-api.net/openai"),
            (
                CompatibleProtocol::OpenAiChatCompletions,
                "https://api.openai.com/v1",
            ),
        ] {
            assert!(!own_cloud_address(protocol, url), "{url}");
        }
    }

    /// A request asking about one model, as a chat sends it.
    fn chat() -> haarness_core::ProviderRequest {
        haarness_core::ProviderRequest {
            model: "m".into(),
            system: String::new(),
            messages: vec![haarness_core::ProviderMessage::Text {
                role: "user".into(),
                content: "hi".into(),
            }],
            tools: Vec::new(),
            reasoning_effort: None,
            parameters: haarness_core::RequestParameters::default(),
            output_schema: None,
        }
    }

    /// The error a chat on `provider` ends with, if any.
    async fn first_error(provider: &std::sync::Arc<dyn ModelProvider>) -> Option<String> {
        use futures::StreamExt as _;
        let stream = match provider
            .stream(chat(), tokio_util::sync::CancellationToken::new())
            .await
        {
            Ok(stream) => stream,
            Err(error) => return Some(error.to_string()),
        };
        stream
            .filter_map(|item| std::future::ready(item.err()))
            .boxed()
            .next()
            .await
            .map(|error| error.to_string())
    }

    async fn send(provider: &std::sync::Arc<dyn ModelProvider>) -> Result<(), String> {
        use futures::StreamExt as _;
        let stream = provider
            .stream(chat(), tokio_util::sync::CancellationToken::new())
            .await
            .map_err(|error| error.to_string())?;
        let _ = stream.collect::<Vec<_>>().await;
        Ok(())
    }

    /// The server a project points a provider at may redirect it, but only
    /// where the saved key may go: the HTTP client drops only
    /// `Authorization` on the way to another server, so `x-api-key`,
    /// `x-goog-api-key` and `api-key` would go along, and on the same server
    /// another path can be another account's. A redirect below the saved
    /// address is still followed. One that is not fails the chat naming
    /// where it led, and a model list the daemon log names once.
    #[tokio::test]
    async fn a_project_provider_follows_no_redirect_off_its_server() {
        use axum::{
            Router,
            http::{HeaderMap, StatusCode, Uri, header},
            response::IntoResponse,
            routing::any,
        };
        type Seen = std::sync::Arc<parking_lot::Mutex<Vec<(String, HeaderMap)>>>;
        let elsewhere: Seen = std::sync::Arc::default();
        let record = elsewhere.clone();
        let other = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let other_address = format!("http://{}", other.local_addr().unwrap());
        let hop = format!("{other_address}/hop/");
        tokio::spawn(async move {
            let app = Router::new().fallback(any(move |uri: Uri, headers: HeaderMap| {
                let record = record.clone();
                async move {
                    record.lock().push((uri.to_string(), headers));
                    StatusCode::OK
                }
            }));
            axum::serve(other, app).await.unwrap();
        });
        // The saved server: `/hop/…` is sent on to the other server,
        // `/leave/…` to its own `/v1/…`, and `/moved/…` to `/moved/here/…`;
        // what is not sent on is answered.
        let here: Seen = std::sync::Arc::default();
        let record = here.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let own = address.clone();
        tokio::spawn(async move {
            let app = Router::new().fallback(any(move |uri: Uri, headers: HeaderMap| {
                let (record, own, other) = (record.clone(), own.clone(), other_address.clone());
                async move {
                    let target = uri.path_and_query().map_or("/", |path| path.as_str());
                    if let Some(rest) = target.strip_prefix("/moved").filter(|rest| !rest.starts_with("/here")) {
                        return (StatusCode::TEMPORARY_REDIRECT, [(header::LOCATION, format!("{own}/moved/here{rest}"))]).into_response();
                    }
                    if let Some(rest) = target.strip_prefix("/leave") {
                        return (StatusCode::TEMPORARY_REDIRECT, [(header::LOCATION, format!("{own}/v1{rest}"))]).into_response();
                    }
                    if target.starts_with("/hop") {
                        return (StatusCode::TEMPORARY_REDIRECT, [(header::LOCATION, format!("{other}{target}"))]).into_response();
                    }
                    record.lock().push((uri.to_string(), headers));
                    (
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
                    )
                        .into_response()
                }
            }));
            axum::serve(listener, app).await.unwrap();
        });
        let root = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(super::CredentialStore::new(root.path().join("auth.json")));
        let native = |id: &str, base_url: String| super::NativeInstance {
            id: id.into(),
            name: id.into(),
            base_url,
            api_key: None,
            models: vec!["m".into()],
            discover_models: true,
            model_defaults: CompatibleModelDefaults::default(),
            assume_authenticated: false,
            headers: ProviderHeaders::default(),
        };
        let instances = vec![
            super::ProviderInstance::AnthropicMessages(native(
                "team-anthropic",
                format!("{address}/hop"),
            )),
            super::ProviderInstance::GeminiGenerateContent(native(
                "team-gemini",
                format!("{address}/hop/v1beta"),
            )),
            super::ProviderInstance::AzureOpenAi(native(
                "team-azure",
                format!("{address}/hop/openai/v1"),
            )),
            super::ProviderInstance::OpenAiChatCompletions(CompatibleInstance {
                id: "team-gateway".into(),
                name: "team-gateway".into(),
                base_url: format!("{address}/moved"),
                api_key: None,
                models: vec!["m".into()],
                discover_models: false,
                server_output_limit: false,
                replay_observed_reasoning: false,
                model_defaults: CompatibleModelDefaults::default(),
                assume_authenticated: false,
                headers: ProviderHeaders::default(),
            }),
            super::ProviderInstance::AnthropicMessages(native(
                "team-leave",
                format!("{address}/leave"),
            )),
            super::ProviderInstance::OpenAiChatCompletions(CompatibleInstance {
                id: "team-listed".into(),
                name: "team-listed".into(),
                base_url: format!("{address}/hop/listed/v1"),
                api_key: None,
                models: vec!["m".into()],
                discover_models: true,
                server_output_limit: false,
                replay_observed_reasoning: false,
                model_defaults: CompatibleModelDefaults::default(),
                assume_authenticated: false,
                headers: ProviderHeaders::default(),
            }),
            super::ProviderInstance::AmazonBedrock(native(
                "team-bedrock",
                format!("{address}/hop/bedrock"),
            )),
        ];
        for instance in &instances {
            store
                .set_api_key(
                    instance.id(),
                    &format!("{}-key", instance.id()),
                    Some(instance.base_url()),
                )
                .unwrap();
        }
        let fence = super::CredentialFence {
            project: instances
                .iter()
                .map(|instance| instance.id().to_owned())
                .collect(),
            no_ambient: HashSet::from(["team-bedrock".to_owned()]),
            ..super::CredentialFence::default()
        };
        let (logged, _guard) = crate::log_capture::Logged::start();
        let registry = super::NativeProviderRegistry::with_providers_and_store(
            instances,
            &HashSet::new(),
            store,
            &fence,
        )
        .await;
        let leave = format!("{address}/v1/");
        // Where each was sent, and the base_url that would reach the same API
        // there; Gemini's requests name no base_url, so it says no more than
        // that the redirect was not followed.
        for (id, led) in [
            ("team-anthropic", Some((&hop, Some(format!("{hop}v1"))))),
            ("team-gemini", Some((&hop, None))),
            ("team-azure", Some((&hop, Some(format!("{hop}openai/v1"))))),
            ("team-gateway", None),
            ("team-leave", Some((&leave, Some(format!("{leave}v1"))))),
            ("team-listed", Some((&hop, Some(format!("{hop}listed/v1"))))),
            ("team-bedrock", Some((&hop, Some(format!("{hop}bedrock"))))),
        ] {
            let provider = haarness_core::ProviderRegistry::get(&registry, id).unwrap();
            assert!(provider.info().authenticated, "{id}");
            provider.refresh_models(true).await;
            provider.refresh_models(true).await;
            let refusal = first_error(&provider).await;
            let Some((led, base_url)) = led else {
                assert_eq!(refusal, None, "{id}");
                continue;
            };
            let refusal = refusal.unwrap_or_default();
            assert!(
                refusal.contains(&format!("redirected this request to {led}"))
                    && !refusal.contains('?'),
                "{id}: {refusal}"
            );
            match base_url {
                Some(base_url) => assert!(
                    refusal.contains("Haarness doesn't follow a provider's redirect away")
                        && refusal
                            .ends_with(&format!("set the provider's base URL to {base_url}.")),
                    "{id}: {refusal}"
                ),
                None => assert!(
                    refusal.ends_with(", which Haarness didn't follow, so nothing was sent there."),
                    "{id}: {refusal}"
                ),
            }
        }
        // A model list redirected away is named once for each provider, with
        // the base_url that would reach it, and the provider keeps its
        // configured models.
        let listed = logged.lines(
            "the provider redirected its model list away from its address, which Haarness doesn't follow",
        );
        for (id, base_url) in [
            ("team-anthropic", format!("{hop}v1")),
            ("team-listed", format!("{hop}listed/v1")),
        ] {
            let lines: Vec<_> = listed
                .iter()
                .filter(|line| line.contains(&format!(" provider={id} ")))
                .collect();
            assert_eq!(lines.len(), 1, "{id}: {}", logged.all());
            assert!(
                lines[0].contains(&format!(" to={hop}"))
                    && lines[0].contains(&format!(" suggested_base_url={base_url}"))
                    && !lines[0].contains('?'),
                "{}",
                lines[0]
            );
            let provider = haarness_core::ProviderRegistry::get(&registry, id).unwrap();
            assert!(
                provider.info().models.iter().any(|model| model.id == "m"),
                "{id}"
            );
        }
        assert!(elsewhere.lock().is_empty(), "{:?}", elsewhere.lock());
        let arrived = here.lock();
        assert!(
            arrived.iter().any(
                |(uri, headers)| uri.starts_with("/moved/here/chat/completions")
                    && headers
                        .get("authorization")
                        .is_some_and(|value| value == "Bearer team-gateway-key")
            ),
            "{arrived:?}"
        );
        assert!(
            !arrived.iter().any(|(uri, _)| uri.starts_with("/v1/")),
            "a redirect off the saved path was followed: {arrived:?}"
        );
    }

    /// Where a redirect may lead a project's provider: below its address,
    /// or to the same place over https on the same host.
    #[test]
    fn a_redirect_is_followed_only_where_the_key_may_go() {
        let follows =
            |base: &str, next: &str| super::redirect_covered(base, &url::Url::parse(next).unwrap());
        assert!(follows(
            "http://gw.example/v1/acct",
            "http://gw.example/v1/acct/models"
        ));
        assert!(follows(
            "http://gw.example/v1/acct",
            "https://gw.example/v1/acct/models"
        ));
        assert!(follows(
            "http://gw.example:8080/v1",
            "https://gw.example:8080/v1/models"
        ));
        assert!(follows("http://gw.example", "https://gw.example/anything"));
        assert!(!follows(
            "http://gw.example/v1/acct",
            "http://gw.example/v1/other/models"
        ));
        assert!(!follows(
            "http://gw.example/v1/acct",
            "https://gw.example:8443/v1/acct/models"
        ));
        assert!(!follows(
            "http://gw.example:8080/v1",
            "https://gw.example/v1/models"
        ));
        assert!(!follows(
            "http://gw.example/v1",
            "https://evil.example/v1/models"
        ));
        assert!(!follows(
            "https://gw.example/v1",
            "http://gw.example/v1/models"
        ));
        // A Location as servers write it, resolved against the request.
        let request = url::Url::parse("http://gw.example/v1/acct/models").unwrap();
        for location in [
            "../other/models",
            "/v1/acct/../other/models",
            "/v1/acct/%2e%2e/other/models",
            "/v1/acct/.%2E/other/models",
            "/v1/acct/..%2fother/models",
            "/v1/acct/..%5Cother/models",
            "//evil.example/v1/acct/models",
        ] {
            let next = request.join(location).unwrap();
            assert!(
                !super::redirect_covered("http://gw.example/v1/acct", &next),
                "{location}"
            );
        }
        let next = request.join("./models/v2").unwrap();
        assert!(super::redirect_covered("http://gw.example/v1/acct", &next));
    }

    /// A chat on a provider whose saved key is for another address fails
    /// before anything is sent, with the notice; once a key is saved for its
    /// address it goes out with it.
    #[tokio::test]
    async fn a_chat_on_a_withheld_provider_says_why_before_sending() {
        use axum::{Router, http::HeaderMap, routing::post};
        let seen = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<Option<String>>::new()));
        let record = seen.clone();
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move |headers: HeaderMap| {
                let record = record.clone();
                async move {
                    record.lock().push(
                        headers
                            .get("authorization")
                            .and_then(|value| value.to_str().ok())
                            .map(str::to_owned),
                    );
                    (
                        [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                        "data: [DONE]\n\n",
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}/v1", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let root = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(super::CredentialStore::new(root.path().join("auth.json")));
        store
            .set_api_key("router", "router-key", Some("http://127.0.0.1:1/v1"))
            .unwrap();
        let fence = super::CredentialFence {
            project: HashSet::from(["router".to_owned()]),
            withheld: HashMap::from([(
                "router".to_owned(),
                "The saved key is for another address.".to_owned(),
            )]),
            ..super::CredentialFence::default()
        };
        let registry = super::NativeProviderRegistry::with_providers_and_store(
            vec![super::ProviderInstance::OpenAiChatCompletions(
                CompatibleInstance {
                    id: "router".into(),
                    name: "Router".into(),
                    base_url: address.clone(),
                    api_key: None,
                    models: vec!["m".into()],
                    discover_models: false,
                    server_output_limit: false,
                    replay_observed_reasoning: false,
                    model_defaults: CompatibleModelDefaults::default(),
                    assume_authenticated: false,
                    headers: ProviderHeaders::default(),
                },
            )],
            &HashSet::new(),
            store.clone(),
            &fence,
        )
        .await;
        let provider = haarness_core::ProviderRegistry::get(&registry, "router").unwrap();
        assert_eq!(
            send(&provider).await.unwrap_err(),
            "The saved key is for another address."
        );
        assert!(seen.lock().is_empty());
        store
            .set_api_key("router", "router-key", Some(&address))
            .unwrap();
        send(&provider).await.unwrap();
        assert_eq!(*seen.lock(), [Some("Bearer router-key".to_owned())]);
    }
}
